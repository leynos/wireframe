//! Cancellation evidence for the shared client payload backing store.
//!
//! A fragmented client send keeps one decoded payload allocation alive and
//! spreads batch-local `Bytes` views across it. Cancelling the send while a
//! fragment write is pending must drop those views and release the backing
//! store rather than retaining it on the connection.
//!
//! This is the only test in its own binary so the instrumentation allocator's
//! process-global counters see no other test's traffic.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::Notify,
};
use wireframe::{app::Envelope, client::WireframeClient, fragment::FragmentationConfig};
use wireframe_testing::{
    TestResult,
    benchmark_alloc_support::{INSTRUMENTED_SYSTEM, StatsAlloc, System},
};

/// Process allocator for this binary, so the counters observe the payload
/// buffers the client allocates. `stats_alloc` supplies the safe wrapper, so
/// this target declares no `unsafe` code of its own.
#[global_allocator]
static GLOBAL_ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

/// Payload large enough that its two copies, the decoded shared payload and
/// the original serialized frame, dominate every other buffer in the window.
const PAYLOAD_LEN: usize = 128 * 1024;

/// Live bytes that must be held while the send is parked: one and a half
/// payloads, above the larger of the two allocations.
const LIVE_FLOOR: usize = PAYLOAD_LEN + 64 * 1024;

/// Live bytes that may remain after cancellation: half a payload, far above a
/// single encoded fragment and a retained backing store.
const RETAINED_ALLOWANCE: usize = 64 * 1024;

/// Maximum frame length required by the fragmentation config.
const FRAME_BUDGET: usize = 1024;

/// Maximum logical message size for the test payload.
const MESSAGE_LIMIT: usize = 16 * 1024 * 1024;

/// Stream that accepts one complete write and parks on the next.
///
/// The first fragment is flushed so the send is genuinely mid-batch when the
/// second write parks. The notify fires on the parking attempt so the test can
/// cancel the pending send.
struct ParkingWriteStream {
    /// Complete and failed write attempts observed so far.
    attempts: Arc<AtomicUsize>,
    /// Woken when the stream first parks on a write.
    parked: Arc<Notify>,
}

impl ParkingWriteStream {
    /// Build a stream that parks on its second write attempt.
    fn new(attempts: Arc<AtomicUsize>, parked: Arc<Notify>) -> Self { Self { attempts, parked } }
}

impl AsyncRead for ParkingWriteStream {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Pending
    }
}

impl AsyncWrite for ParkingWriteStream {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst);
        if attempt == 0 {
            return Poll::Ready(Ok(buf.len()));
        }
        self.parked.notify_one();
        Poll::Pending
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Build fragmentation settings that split the test payload into fragments.
fn fragmenting_config() -> TestResult<FragmentationConfig> {
    let message_limit =
        std::num::NonZeroUsize::new(MESSAGE_LIMIT).ok_or("message limit must be non-zero")?;
    let config =
        FragmentationConfig::for_frame_budget(FRAME_BUDGET, message_limit, Duration::from_secs(5))
            .ok_or("frame budget must exceed fragment overhead")?;
    Ok(config)
}

/// Cancelling a pending fragmented send releases the shared payload backing
/// store.
#[tokio::test]
async fn shared_packet_cancelled_fragmented_send_releases_backing_store() -> TestResult {
    let attempts = Arc::new(AtomicUsize::new(0));
    let parked = Arc::new(Notify::new());
    let mut client = WireframeClient::builder()
        .fragmentation(Some(fragmenting_config()?))
        .for_stream::<ParkingWriteStream>()
        .connect_with(ParkingWriteStream::new(
            Arc::clone(&attempts),
            Arc::clone(&parked),
        ))
        .await?;
    // Keep the request envelope alive across the measurement: its own payload
    // vector must not be freed during the cancellation window.
    let envelope = Envelope::new(7, Some(3), vec![0xa5_u8; PAYLOAD_LEN]);
    let baseline = INSTRUMENTED_SYSTEM.stats();
    let mut send = Box::pin(client.send(&envelope));
    tokio::select! {
        result = &mut send => {
            return Err(format!(
                "the fragmented send must park on the second write, completed with {result:?}"
            )
            .into());
        }
        () = parked.notified() => {}
    }

    let observed_attempts = attempts.load(Ordering::SeqCst);
    if observed_attempts < 2 {
        return Err(format!(
            "expected one accepted write and at least one parked write attempt, got \
             {observed_attempts}"
        )
        .into());
    }

    // Both the serialized frame and the decoded payload allocation must be
    // live while the send is parked. Requiring one and a half payloads leaves
    // margin above the larger of the two allocations, while a release check
    // below rejects freeing only one of them.
    let held = INSTRUMENTED_SYSTEM.stats();
    let baseline_live = live_bytes(baseline.bytes_allocated, baseline.bytes_deallocated);
    let live_while_parked =
        live_bytes(held.bytes_allocated, held.bytes_deallocated).saturating_sub(baseline_live);
    if live_while_parked < LIVE_FLOOR {
        return Err(format!(
            "the parked send must hold both the serialized frame and the decoded payload backing \
             store: live {live_while_parked} bytes, expected at least {LIVE_FLOOR}"
        )
        .into());
    }

    drop(send);
    let after = INSTRUMENTED_SYSTEM.stats();
    let freed = after
        .bytes_deallocated
        .saturating_sub(held.bytes_deallocated);
    if freed < LIVE_FLOOR {
        return Err(format!(
            "cancellation must release both the decoded payload backing store and the serialized \
             frame: freed {freed} bytes, expected at least {LIVE_FLOOR}"
        )
        .into());
    }
    // The client's framed write buffer retains at most one encoded fragment,
    // about a frame budget, and test plumbing holds a handful of control
    // blocks. The allowance is far above that and far below a retained backing
    // store.
    let retained =
        live_bytes(after.bytes_allocated, after.bytes_deallocated).saturating_sub(baseline_live);
    if retained >= RETAINED_ALLOWANCE {
        return Err(format!(
            "cancellation must not retain the payload on the connection: live {retained} bytes, \
             allowed fewer than {RETAINED_ALLOWANCE}"
        )
        .into());
    }
    drop(client);
    Ok(())
}

/// Net live bytes recorded by the instrumentation allocator.
const fn live_bytes(allocated: usize, deallocated: usize) -> usize {
    allocated.saturating_sub(deallocated)
}
