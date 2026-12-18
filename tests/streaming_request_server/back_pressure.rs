//! Connection-level back-pressure from a slow streaming handler.
//!
//! The dispatch slot admits body chunks only while the bounded body channel
//! and the connection's byte budget allow it. When neither does, the
//! connection stops reading, so a peer that keeps sending eventually blocks in
//! `write` instead of the server buffering without limit. These tests observe
//! that behaviour through the socket, not by inspecting internal counters.

use std::{
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt;
use tokio::{
    sync::{Notify, oneshot},
    time::timeout,
};
use wireframe::{
    app::{BudgetBytes, MemoryBudgets, StreamingHandler},
    request::{RequestBodyStream, RequestParts},
    test_helpers,
    test_helpers::{JoinOutcome, ServerTaskGuard, retained_bytes},
};
use wireframe_testing::{TestError, TestResult};

use super::{
    exchange::with_guarded_exchange,
    support::{
        AppLimits,
        Client,
        LIVE_KEY,
        RunningServer,
        STREAM_ROUTE,
        assert_blocked,
        assert_count,
        assert_payload,
        bounded,
        close_client,
        connect,
        read_reply,
        send_envelope,
        serve_routes_within,
    },
};

/// Largest frame the stall scenario's codec accepts.
///
/// It has to carry the scenario's chunks, and the per-message cap derived from
/// it has to admit the whole body: otherwise a size breach, not back-pressure,
/// ends the message.
const PRESSURE_FRAME_BUDGET: usize = 4 * 1024 * 1024;
/// Per-message cap for the stall scenario, well above the whole body.
const PRESSURE_MESSAGE_BUDGET: usize = 64 * 1024 * 1024;
/// Bytes the connection may retain once the handler stops consuming.
///
/// This is the budget that binds: a stalled handler leaves at most these bytes
/// queued, and the connection then stops reading.
const PRESSURE_CONNECTION_BUDGET: usize = 64 * 1024;
/// Size of each bulk body chunk, well inside any supported frame limit.
const BULK_CHUNK: usize = 32 * 1024;
/// Width of the decimal sequence stamp at the start of every chunk.
const STAMP_BYTES: usize = 4;
/// Continuation frames a stalled handler must apply pressure against.
///
/// The body is far larger than the connection budget plus any plausible kernel
/// socket buffering, so a peer that is not blocked finishes writing it well
/// inside the observation window.
const BULK_FRAMES: u32 = 1024;
/// Chunks the handler should eventually see: first frame, bulk, and last.
const TOTAL_CHUNKS: usize = BULK_FRAMES as usize + 2;
/// How long a sender that should be blocked is given to prove otherwise.
///
/// The bound only has to exceed the time an unblocked peer would need to write
/// thirty-two megabytes over loopback, so a machine under load can still reach
/// the assertion; a blocked peer never reaches it at all.
const PRESSURE_WAIT: Duration = Duration::from_millis(500);
/// How long the release-to-reply exchange may take.
///
/// Draining the same thirty-two megabytes through a small queue is slower than
/// one network step, but it is still bounded, so a stuck connection fails the
/// test instead of hanging it.
const DRAIN_WAIT: Duration = Duration::from_secs(10);
/// Return the stall scenario's connection budgets.
///
/// The per-message cap stays generous so the message can complete, while the
/// connection and in-flight budgets are small enough that a stalled handler
/// leaves the reader with nowhere to put the next chunk.
fn pressure_budgets() -> TestResult<MemoryBudgets> {
    let message = budget_bytes(PRESSURE_MESSAGE_BUDGET)?;
    let connection = budget_bytes(PRESSURE_CONNECTION_BUDGET)?;
    Ok(MemoryBudgets::new(message, connection, connection))
}

/// Convert a byte count into a budget, rejecting a zero count.
fn budget_bytes(bytes: usize) -> TestResult<BudgetBytes> {
    NonZeroUsize::new(bytes)
        .map(BudgetBytes::new)
        .ok_or_else(|| format!("a budget of {bytes} bytes must be non-zero").into())
}

/// Stamp a chunk with the sequence number of the frame carrying it.
///
/// Every chunk has the same length and contents, so only an explicit stamp can
/// show whether the handler received them in the order the peer sent them.
fn stamped(mut chunk: Vec<u8>, sequence: u32) -> Vec<u8> {
    let stamp = format!("{sequence:04}");
    if let Some(field) = chunk.get_mut(..STAMP_BYTES) {
        field.copy_from_slice(stamp.as_bytes());
    }
    chunk
}

/// Read the sequence stamp a frame's chunk carries.
fn leading_sequence(chunk: &Bytes) -> Option<u32> {
    let field = std::str::from_utf8(chunk.get(..STAMP_BYTES)?).ok()?;
    field.parse().ok()
}

/// Flag a chunk that did not arrive at its expected position.
fn record_chunk(chunk: &Bytes, expected: &mut u32, disordered: &AtomicBool) {
    let sequence = leading_sequence(chunk).unwrap_or(u32::MAX);
    if sequence != *expected {
        disordered.store(true, Ordering::SeqCst);
    }
    *expected = sequence.saturating_add(1);
}

/// Handler that refuses to read until released, then counts every chunk.
///
/// `out_of_order` is set when a chunk arrives out of sequence, which is what a
/// body that entered discard mode looks like from the handler's side.
fn stalling_handler(
    chunks: Arc<AtomicUsize>,
    out_of_order: Arc<AtomicBool>,
    started: Arc<Notify>,
    release: Arc<Notify>,
) -> StreamingHandler {
    Arc::new(
        move |_parts: RequestParts, mut body: RequestBodyStream, _| {
            let counted = Arc::clone(&chunks);
            let disordered = Arc::clone(&out_of_order);
            let start_signal = Arc::clone(&started);
            let release_signal = Arc::clone(&release);
            Box::pin(async move {
                start_signal.notify_one();
                release_signal.notified().await;
                let mut expected = 0_u32;
                while let Some(chunk) = body.next().await {
                    let received = chunk.ok()?;
                    record_chunk(&received, &mut expected, &disordered);
                    counted.fetch_add(1, Ordering::SeqCst);
                }
                Some(Bytes::from_static(b"done"))
            })
        },
    )
}

/// Send the bulk body, report when the peer stops blocking, then read the reply.
///
/// The report is sent before the final frame, so a peer that is never stalled
/// signals while a stalled one cannot.
async fn send_bulk_body(
    mut client: Client,
    chunk: Vec<u8>,
    sent: oneshot::Sender<()>,
) -> TestResult<Vec<u8>> {
    for sequence in 1..=BULK_FRAMES {
        let frame = test_helpers::continuation_frame_payload(
            LIVE_KEY.into(),
            sequence.into(),
            &stamped(chunk.clone(), sequence),
            false,
        )?;
        send_envelope(&mut client, STREAM_ROUTE, &frame).await?;
    }
    // The observer may already have timed out and dropped its receiver, which
    // is exactly the saturated case this report marks, so the send's own
    // outcome cannot affect the test.
    let _report = sent.send(());
    let last = test_helpers::continuation_frame_payload(
        LIVE_KEY.into(),
        (BULK_FRAMES + 1).into(),
        &stamped(chunk, BULK_FRAMES + 1),
        true,
    )?;
    send_envelope(&mut client, STREAM_ROUTE, &last).await?;
    let reply = read_reply(&mut client).await?;
    close_client(&mut client).await?;
    Ok(reply)
}

/// Shared handles for the stalled streaming-handler scenarios.
struct StallProbe {
    chunks: Arc<AtomicUsize>,
    out_of_order: Arc<AtomicBool>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl StallProbe {
    fn new() -> Self {
        Self {
            chunks: Arc::new(AtomicUsize::new(0)),
            out_of_order: Arc::new(AtomicBool::new(false)),
            started: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        }
    }
}

/// Start a server whose streaming handler stalls until released.
async fn serve_stalled(probe: &StallProbe) -> TestResult<RunningServer> {
    serve_routes_within(
        AppLimits {
            frame_budget: PRESSURE_FRAME_BUDGET,
            budgets: Some(pressure_budgets()?),
            reassembly_timeout: None,
        },
        vec![(
            STREAM_ROUTE,
            stalling_handler(
                Arc::clone(&probe.chunks),
                Arc::clone(&probe.out_of_order),
                Arc::clone(&probe.started),
                Arc::clone(&probe.release),
            ),
        )],
    )
    .await
}

/// Observe a stalled connection, then release it and check the reply.
async fn run_stalled_exchange(server: &mut RunningServer, probe: &StallProbe) -> TestResult {
    let mut client = connect(server.address).await?;

    let chunk = vec![b'x'; BULK_CHUNK];
    let first = test_helpers::first_frame_payload(
        LIVE_KEY.into(),
        &stamped(chunk.clone(), 0),
        false,
        None,
    )?;
    send_envelope(&mut client, STREAM_ROUTE, &first).await?;
    bounded("the stalled handler starting", probe.started.notified()).await?;

    // Observe what the connection holds while the handler refuses to read.
    retained_bytes::arm(PRESSURE_CONNECTION_BUDGET);

    // The sender runs in its own task so the test never cancels a partially
    // written frame: it either finishes all thirty-two megabytes quickly,
    // proving there is no back-pressure, or stays blocked until release.
    let (sent_tx, sent_rx) = oneshot::channel();
    let exchange = ServerTaskGuard::new(tokio::spawn(send_bulk_body(client, chunk, sent_tx)));

    with_guarded_exchange(exchange, async move |task_slot| {
        // A sender that finished, or died because the connection aborted,
        // both mean the stalled handler did not hold the reader back.
        let outcome = timeout(PRESSURE_WAIT, sent_rx).await;
        assert_blocked(outcome.is_err(), &outcome);
        let peak = retained_bytes::peak();
        retained_bytes::disarm();

        // A single chunk is admitted into an empty account whatever its size,
        // so the bound is the aggregate budget plus the chunk waiting beside
        // it.
        let ceiling = PRESSURE_CONNECTION_BUDGET + BULK_CHUNK;
        if peak == 0 || peak > ceiling {
            return Err(format!(
                "a stalled connection must retain at most {ceiling} bytes, recorded {peak}"
            )
            .into());
        }

        probe.release.notify_one();
        let task = task_slot.take().ok_or("exchange task missing")?;
        let reply = match task.join_within(DRAIN_WAIT).await {
            JoinOutcome::Finished(result) => result?,
            JoinOutcome::Failed(error) => {
                return Err(format!("the streaming exchange failed: {error}").into());
            }
            JoinOutcome::TimedOut => {
                return Err(
                    format!("the streaming exchange did not finish within {DRAIN_WAIT:?}").into(),
                );
            }
        };

        assert_payload(
            &reply,
            b"done",
            "the handler should answer once its body drains",
        );
        assert_count(
            probe.chunks.load(Ordering::SeqCst),
            TOTAL_CHUNKS,
            "every chunk held back by the stall should reach the handler once it resumes",
        );
        if probe.out_of_order.load(Ordering::SeqCst) {
            return Err(
                "a chunk queued behind an admission must not be discarded or reordered"
                    .to_owned()
                    .into(),
            );
        }
        Ok(())
    })
    .await
}

/// A stalled handler stops the connection reading, so the peer blocks writing.
#[tokio::test]
async fn a_stalled_handler_stops_the_connection_reading_further_frames() -> TestResult {
    let probe = StallProbe::new();
    let server = serve_stalled(&probe).await?;
    server
        .run(async move |running| run_stalled_exchange(running, &probe).await)
        .await
}

/// Stop a stalled server and confirm its connection task ends without replying.
async fn run_shutdown_stalled_exchange(
    server: &mut RunningServer,
    probe: &StallProbe,
) -> TestResult {
    let mut client = connect(server.address).await?;

    let chunk = vec![b'x'; BULK_CHUNK];
    let first = test_helpers::first_frame_payload(
        LIVE_KEY.into(),
        &stamped(chunk.clone(), 0),
        false,
        None,
    )?;
    send_envelope(&mut client, STREAM_ROUTE, &first).await?;
    bounded("the stalled handler starting", probe.started.notified()).await?;

    let (sent_tx, sent_rx) = oneshot::channel();
    let exchange = ServerTaskGuard::new(tokio::spawn(send_bulk_body(client, chunk, sent_tx)));

    with_guarded_exchange(exchange, async move |task_slot| {
        // A blocked peer proves the connection is stalled on an admission, so
        // the test cannot pass by shutting down a merely idle connection.
        let blocked = timeout(PRESSURE_WAIT, sent_rx).await.is_err();
        assert_blocked(blocked, &blocked);

        // The handler never reads and the peer never stops writing, so only
        // the shutdown signal can end this connection. The stop is bounded:
        // a connection that retries its admission forever fails here.
        server.stop().await?;
        let task = task_slot.take().ok_or("exchange task missing")?;
        let outcome = task
            .abort_and_join()
            .await
            .map_err(|error| TestError::Msg(format!("exchange task failed: {error}")))?;
        // A stopped server stops the exchange, so an I/O error is expected;
        // an aborted task yields `None`.
        if let Some(Ok(_)) = outcome {
            return Err("the exchange completed despite the server shutdown".into());
        }
        Ok(())
    })
    .await
}

/// A server shutdown ends a connection stalled on a chunk admission.
///
/// The loop cannot read while a chunk waits for budget, so the cancelled
/// server token is the one event that can still end the connection. Without
/// that check the admission is retried forever: the connection outlives the
/// server's drain, and [`finish_server`]'s bounded join is what fails.
#[tokio::test]
async fn a_server_shutdown_ends_a_connection_stalled_on_a_chunk_admission() -> TestResult {
    let probe = StallProbe::new();
    let server = serve_stalled(&probe).await?;
    server
        .run(async move |running| run_shutdown_stalled_exchange(running, &probe).await)
        .await
}
