//! Cancellation evidence for the shared client payload backing store.
//!
//! A fragmented client send keeps one decoded payload allocation alive and
//! spreads batch-local `Bytes` views across it. Cancelling the send while a
//! fragment write is pending must drop those views and release the backing
//! store rather than retaining it on the connection.

use std::{
    cell::RefCell,
    io,
    num::NonZeroUsize,
    pin::Pin,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::Notify,
};
use wireframe::{app::Envelope, client::WireframeClient, fragment::FragmentationConfig};

use crate::{client::payload_observer::observe_fragmented_payload, testkit::TestResult};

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
    /// Write attempts observed so far.
    attempts: Arc<AtomicUsize>,
    /// Woken when the stream first parks on a write.
    parked: Arc<Notify>,
}

impl ParkingWriteStream {
    /// Build a stream that parks on its second write attempt.
    const fn new(attempts: Arc<AtomicUsize>, parked: Arc<Notify>) -> Self {
        Self { attempts, parked }
    }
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
    let message_limit = NonZeroUsize::new(MESSAGE_LIMIT).ok_or("message limit must be non-zero")?;
    let config =
        FragmentationConfig::for_frame_budget(FRAME_BUDGET, message_limit, Duration::from_secs(5))
            .ok_or("frame budget must exceed fragment overhead")?;
    Ok(config)
}

/// Cancelling a pending fragmented send releases the shared payload backing
/// store.
///
/// While the send is parked on its second fragment write, the observer's clone
/// of the decoded payload must still be shared with the pending fragment views.
/// Dropping the send future must leave that clone as the only handle, which
/// proves no view escaped into connection state.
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
    let cap = fragmenting_config()?.fragment_payload_cap.get();
    let payload = vec![0xa5_u8; cap.saturating_mul(2).saturating_add(1)];
    let envelope = Envelope::new(7, Some(3), payload);
    let captured: Rc<RefCell<Option<Bytes>>> = Rc::new(RefCell::new(None));
    let store = Rc::clone(&captured);
    let _observer = observe_fragmented_payload(move |observed| {
        *store.borrow_mut() = Some(observed.clone());
    });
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

    // Move the captured handle out so the witness is the only test-side
    // reference; a second clone in `captured` would keep it non-unique.
    let witness = captured
        .borrow_mut()
        .take()
        .ok_or("the fragmented send must decode and observe its shared payload")?;
    if witness.is_unique() {
        return Err(
            "the parked send must still hold fragment views over the shared payload".into(),
        );
    }

    drop(send);
    if !witness.is_unique() {
        return Err(
            "cancellation must drop every shared view and leave the backing store unreferenced"
                .into(),
        );
    }
    drop(client);
    Ok(())
}
