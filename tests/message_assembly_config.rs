//! End-to-end coverage for assembly limits set independently of transport
//! fragmentation (issue #1019).
//!
//! The state-level tests prove how an explicit size cap and expiry are
//! resolved. These cases prove the wiring on a live connection with
//! fragmentation disabled: a configured cap admits a message spanning more
//! than sixteen wire frames, and a configured expiry evicts a stalled partial
//! message and reports it through the expiry counter.

#![forbid(unsafe_code)]
#![recursion_limit = "256"]

// The connection pipeline's future nests deeply enough that the pinned nightly
// used for the dylint gate overflows the default query-depth limit while
// computing the layout of the async test bodies.

use std::{error::Error, io, num::NonZeroUsize, sync::Arc, time::Duration};

use futures::SinkExt;
use tokio::{io::DuplexStream, sync::mpsc};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{Envelope, Handler, MessageAssemblyConfig, WireframeApp},
    message_assembler::{FrameSequence, MessageKey},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{self, ServerTaskGuard, TestAssembler},
};

const ROUTE_ID: u32 = 92;
const CORRELATION_ID: Option<u64> = Some(29);
/// Codec frame length. Sixteen of these is the derived assembly cap.
const FRAME_LENGTH: usize = 128;
/// Body bytes per assembly frame, leaving room for the envelope and header.
const BODY_PER_FRAME: usize = 64;
/// Frames in the large message: its body exceeds sixteen codec frames.
const LARGE_MESSAGE_FRAMES: usize = 40;
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(5);
const QUIET_TIMEOUT: Duration = Duration::from_millis(200);
const KEY: MessageKey = MessageKey(1);

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

/// One in-memory connection plus the payloads its handler dispatched.
struct Connection {
    client: Framed<DuplexStream, LengthDelimitedCodec>,
    received: mpsc::UnboundedReceiver<Vec<u8>>,
}

/// The live connection and the guarded server task serving it.
///
/// The guard is kept out of [`Connection`] so each test can hand it to
/// [`ServerTaskGuard::run_and_abort`], which aborts and awaits the task on
/// every path — including the early `return Err` of a failed assertion.
struct Started {
    server: ServerTaskGuard<io::Result<()>>,
    connection: Connection,
}

/// Build an application with fragmentation disabled and attach a client.
///
/// `configure` applies the settings under test, so a control case can run the
/// identical connection without them.
async fn start(configure: impl FnOnce(WireframeApp) -> WireframeApp) -> TestResult<Started> {
    let (tx, received) = mpsc::unbounded_channel();
    let handler: Handler<Envelope> = Arc::new(move |envelope: &Envelope, _| {
        let sender = tx.clone();
        let payload = envelope.payload_bytes().to_vec();
        Box::pin(async move {
            let _sent = sender.send(payload);
        })
    });

    let baseline: WireframeApp = WireframeApp::new()?
        .buffer_capacity(FRAME_LENGTH)
        .fragmentation(None)
        .with_message_assembler(TestAssembler)
        .route(ROUTE_ID, handler)?;
    let app = configure(baseline);

    let codec = app.length_codec();
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let client = Framed::new(client_stream, codec);
    let prepared = app.prepare().await?;
    let server = ServerTaskGuard::new(tokio::spawn(async move {
        prepared.handle_connection_result(server_stream).await
    }));
    Ok(Started {
        server,
        connection: Connection { client, received },
    })
}

/// Serialize and send one assembly payload as a single codec frame.
async fn send_assembly(harness: &mut Connection, payload: Vec<u8>) -> TestResult {
    let envelope = Envelope::new(ROUTE_ID, CORRELATION_ID, payload);
    let frame = BincodeSerializer.serialize(&envelope)?;
    if frame.len() > FRAME_LENGTH {
        return Err(format!(
            "assembly frame of {} bytes exceeds the {FRAME_LENGTH}-byte codec frame",
            frame.len()
        )
        .into());
    }
    harness.client.send(bytes::Bytes::from(frame)).await?;
    Ok(())
}

/// Send the non-final first frame of the message.
async fn send_first(harness: &mut Connection, body: &[u8]) -> TestResult {
    let payload = test_helpers::first_frame_payload(KEY, body, false, None)?;
    send_assembly(harness, payload).await
}

/// Send continuation `sequence` of the message.
async fn send_continuation(
    harness: &mut Connection,
    sequence: u32,
    body: &[u8],
    is_last: bool,
) -> TestResult {
    let payload = test_helpers::continuation_frame_payload(
        KEY,
        FrameSequence::from(sequence),
        body,
        is_last,
    )?;
    send_assembly(harness, payload).await
}

/// Send a message of [`LARGE_MESSAGE_FRAMES`] frames, returning its body.
async fn send_large_message(harness: &mut Connection) -> TestResult<Vec<u8>> {
    let mut expected = Vec::with_capacity(LARGE_MESSAGE_FRAMES * BODY_PER_FRAME);
    for index in 0..LARGE_MESSAGE_FRAMES {
        let fill = u8::try_from(index)?;
        let body = [fill; BODY_PER_FRAME];
        expected.extend_from_slice(&body);
        if index == 0 {
            send_first(harness, &body).await?;
        } else {
            let is_last = index + 1 == LARGE_MESSAGE_FRAMES;
            send_continuation(harness, u32::try_from(index)?, &body, is_last).await?;
        }
    }
    Ok(expected)
}

/// Wait for the next dispatched payload, or `None` after `wait` of silence.
async fn receive_within(harness: &mut Connection, wait: Duration) -> Option<Vec<u8>> {
    tokio::time::timeout(wait, harness.received.recv())
        .await
        .ok()
        .flatten()
}

#[tokio::test]
async fn configured_cap_assembles_a_message_spanning_more_than_sixteen_frames() -> TestResult {
    let cap = NonZeroUsize::new(2 * LARGE_MESSAGE_FRAMES * BODY_PER_FRAME)
        .ok_or("cap must be non-zero")?;
    let Started {
        server,
        mut connection,
    } = start(|app| app.message_assembly(MessageAssemblyConfig::new().with_max_message_size(cap)))
        .await?;

    // The connection's own result is not asserted. A handler that returns
    // nothing echoes the request, and with fragmentation disabled that echo
    // cannot fit one codec frame; outbound framing is outside this setting.
    let ((), _server_result) = server
        .run_and_abort(assert_cap_admits_the_large_message(&mut connection))
        .await?;
    Ok(())
}

/// Drive the over-cap-sized message and check it is dispatched intact.
async fn assert_cap_admits_the_large_message(connection: &mut Connection) -> TestResult {
    let expected = send_large_message(connection).await?;
    if expected.len() <= 16 * FRAME_LENGTH {
        return Err("the message must exceed sixteen codec frames to prove the cap".into());
    }

    let dispatched = receive_within(connection, RECEIVE_TIMEOUT)
        .await
        .ok_or("the assembled message was never dispatched")?;
    if dispatched != expected {
        return Err(format!(
            "assembled {} bytes, expected the {}-byte message intact",
            dispatched.len(),
            expected.len()
        )
        .into());
    }
    Ok(())
}

/// Control for the test above: without the setting, the frame-derived cap of
/// sixteen codec frames rejects the same message.
#[tokio::test]
async fn derived_cap_rejects_a_message_spanning_more_than_sixteen_frames() -> TestResult {
    let Started {
        server,
        mut connection,
    } = start(|app| app).await?;

    // The connection is still parked on its closed peer, so stopping and
    // observing it is what keeps the control's exit path clean.
    let ((), _server_result) = server
        .run_and_abort(assert_derived_cap_rejects_the_large_message(
            &mut connection,
        ))
        .await?;
    Ok(())
}

/// Send the large message and check the derived cap rejects it.
async fn assert_derived_cap_rejects_the_large_message(connection: &mut Connection) -> TestResult {
    // The connection may close once it has rejected enough frames, so a send
    // failure after the cap is crossed is part of the expected outcome.
    let _sent = send_large_message(connection).await;

    if let Some(dispatched) = receive_within(connection, QUIET_TIMEOUT).await {
        return Err(format!(
            "a {}-byte message was dispatched past the derived cap",
            dispatched.len()
        )
        .into());
    }
    Ok(())
}

#[cfg(feature = "metrics")]
mod expiry {
    //! A stalled partial message is evicted at the configured expiry and the
    //! eviction is observable through the expiry counter.

    use std::time::Instant;

    use metrics::with_local_recorder;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
    use tokio::runtime::Builder;
    use wireframe::metrics::MESSAGE_ASSEMBLIES_EXPIRED;

    use super::*;

    /// Expiry under test: far from the thirty-second default.
    const EXPIRY: Duration = Duration::from_millis(200);
    /// Idle wake-up interval, deliberately far longer than the expiry.
    ///
    /// A short interval would purge the partial on an idle wake-up, so the
    /// test could not tell whether the configured expiry or the interval drove
    /// the eviction. With a long interval, only a wait bounded by the assembly
    /// deadline can observe the eviction inside the test's budget.
    const READ_TIMEOUT_MS: u64 = 30_000;
    /// Reading point that must still show no eviction.
    const BEFORE_DEADLINE: Duration = Duration::from_millis(100);
    /// How long to watch for an eviction before concluding none will come.
    const EVICTION_WAIT: Duration = Duration::from_secs(1);
    const POLL_INTERVAL: Duration = Duration::from_millis(5);

    /// Buffered expiries recorded since the previous reading.
    ///
    /// A snapshot drains the recorder's counters, so callers add readings up.
    fn drain_buffered_expiries(snapshotter: &Snapshotter) -> u64 {
        snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|(key, ..)| {
                key.key().name() == MESSAGE_ASSEMBLIES_EXPIRED
                    && key
                        .key()
                        .labels()
                        .any(|label| label.key() == "kind" && label.value() == "buffered")
            })
            .map(|(.., value)| match value {
                DebugValue::Counter(count) => count,
                _ => 0,
            })
            .sum()
    }

    /// Count buffered expiries until one is seen or `wait` elapses.
    async fn await_expiry(snapshotter: &Snapshotter, wait: Duration) -> u64 {
        let deadline = Instant::now() + wait;
        let mut expired = 0;
        while expired == 0 && Instant::now() < deadline {
            tokio::time::sleep(POLL_INTERVAL).await;
            expired += drain_buffered_expiries(snapshotter);
        }
        expired
    }

    /// Run `scenario` on a current-thread runtime under a local recorder, so
    /// the connection task's metrics land in this test's recorder only.
    fn run_observed<Fut>(scenario: impl FnOnce(Snapshotter) -> Fut) -> TestResult
    where
        Fut: Future<Output = TestResult>,
    {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let runtime = Builder::new_current_thread().enable_all().build()?;
        with_local_recorder(&recorder, || runtime.block_on(scenario(snapshotter)))
    }

    #[test]
    fn configured_expiry_evicts_a_stalled_partial_message() -> TestResult {
        run_observed(|snapshotter| async move {
            let Started {
                server,
                mut connection,
            } = start(|app| {
                app.read_timeout_ms(READ_TIMEOUT_MS)
                    .message_assembly(MessageAssemblyConfig::new().with_expiry(EXPIRY))
            })
            .await?;

            let ((), _server_result) = server
                .run_and_abort(async {
                    assert_evicted_in_its_window(&mut connection, &snapshotter).await
                })
                .await?;
            Ok(())
        })
    }

    /// Check the stalled partial is evicted inside its configured window.
    async fn assert_evicted_in_its_window(
        connection: &mut Connection,
        snapshotter: &Snapshotter,
    ) -> TestResult {
        let sent_at = Instant::now();
        send_first(connection, b"stalled").await?;
        // Nothing may be evicted before the configured deadline, even though
        // the idle interval is far longer than the expiry.
        tokio::time::sleep(BEFORE_DEADLINE).await;
        let early = drain_buffered_expiries(snapshotter);
        if early != 0 {
            return Err(format!(
                "the partial was evicted {early} time(s) before its {EXPIRY:?} expiry"
            )
            .into());
        }
        let expired = await_expiry(snapshotter, EVICTION_WAIT).await;
        let observed_after = sent_at.elapsed();

        if expired != 1 {
            return Err(format!(
                "expected one buffered expiry within {EVICTION_WAIT:?}, saw {expired}"
            )
            .into());
        }
        if observed_after < EXPIRY {
            return Err(format!(
                "the partial was evicted after {observed_after:?}, before its {EXPIRY:?} expiry"
            )
            .into());
        }
        if observed_after >= Duration::from_millis(READ_TIMEOUT_MS) {
            return Err(format!(
                "the idle read timeout, not the {EXPIRY:?} assembly expiry, ended the wait after \
                 {observed_after:?}"
            )
            .into());
        }

        // The evicted assembly is gone, so its final frame completes nothing.
        send_continuation(connection, 1, b"late", true).await?;
        if receive_within(connection, QUIET_TIMEOUT).await.is_some() {
            return Err("a frame for an expired assembly was dispatched".into());
        }
        Ok(())
    }

    /// Control: with the thirty-second default, the same stall outlives the
    /// configured expiry above and the message still completes.
    #[test]
    fn default_expiry_keeps_the_same_stalled_partial_message() -> TestResult {
        run_observed(|snapshotter| async move {
            let Started {
                server,
                mut connection,
            } = start(|app| app.read_timeout_ms(READ_TIMEOUT_MS)).await?;

            let ((), _server_result) = server
                .run_and_abort(async {
                    assert_survives_the_default(&mut connection, &snapshotter).await
                })
                .await?;
            Ok(())
        })
    }

    /// Check the default expiry leaves the stalled partial intact.
    async fn assert_survives_the_default(
        connection: &mut Connection,
        snapshotter: &Snapshotter,
    ) -> TestResult {
        send_first(connection, b"stalled").await?;
        let expired = await_expiry(snapshotter, EXPIRY * 3).await;
        if expired != 0 {
            return Err(format!("the default expiry evicted {expired} assemblies").into());
        }

        send_continuation(connection, 1, b"late", true).await?;
        let dispatched = receive_within(connection, RECEIVE_TIMEOUT)
            .await
            .ok_or("the surviving assembly never completed")?;
        if dispatched != b"stalledlate" {
            return Err(format!("unexpected assembled body {dispatched:?}").into());
        }
        Ok(())
    }
}
