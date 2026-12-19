//! End-to-end coverage for the concurrent-assembly cap on the server path.
//!
//! The state-level tests prove the cap itself. These cases prove the wiring:
//! a cap configured on `WireframeApp` reaches the connection's assembly state,
//! the documented default applies when no override is configured, and a
//! rejected key never dispatches while the admitted keys still complete.

#![forbid(unsafe_code)]

use std::{error::Error, io, num::NonZeroUsize, sync::Arc, time::Duration};

use futures::SinkExt;
use tokio::{io::DuplexStream, sync::mpsc};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{Envelope, Handler, WireframeApp},
    message_assembler::{FrameSequence, MessageKey},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{self, JoinOutcome, ServerTaskGuard, TestAssembler},
};

const ROUTE_ID: u32 = 91;
const CORRELATION_ID: Option<u64> = Some(23);
const BUFFER_CAPACITY: usize = 512;
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(2);
const QUIET_TIMEOUT: Duration = Duration::from_millis(200);
/// Upper bound for the connection to finish after the client is closed.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(2);
/// The cap documented for the server path in the users' guide.
const DOCUMENTED_DEFAULT_CAP: u64 = 64;

type TestResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

/// One in-memory connection plus the payloads its handler dispatched.
struct Harness {
    client: Option<Framed<DuplexStream, LengthDelimitedCodec>>,
    received: mpsc::UnboundedReceiver<Vec<u8>>,
    server: Option<ServerTaskGuard<io::Result<()>>>,
}

impl Harness {
    /// Run the test body, then join the server within [`SETTLE_TIMEOUT`].
    ///
    /// The body closes the client before returning so the connection sees
    /// end-of-input. A body error or panic aborts and awaits the server, and an
    /// expired join has already aborted and awaited it.
    async fn run(mut self, body: impl AsyncFnOnce(&mut Self) -> TestResult) -> TestResult {
        let server = self.server.take().ok_or("server guard missing")?;
        let ((), outcome) = server
            .run_and_join_within(SETTLE_TIMEOUT, async move {
                body(&mut self).await?;
                drop(self.client.take());
                Ok::<_, Box<dyn Error + Send + Sync>>(())
            })
            .await?;
        match outcome {
            JoinOutcome::Finished(result) => result?,
            JoinOutcome::Failed(error) => {
                return Err(format!("server task failed: {error}").into());
            }
            JoinOutcome::TimedOut => {
                return Err("server did not finish within the settle bound".into());
            }
        }
        Ok(())
    }
}

/// Build the application, optionally cap it, and attach a duplex client.
async fn start(cap: Option<NonZeroUsize>) -> TestResult<Harness> {
    let (tx, received) = mpsc::unbounded_channel();
    let handler: Handler<Envelope> = Arc::new(move |envelope: &Envelope, _| {
        let sender = tx.clone();
        let payload = envelope.payload_bytes().to_vec();
        Box::pin(async move {
            let _sent = sender.send(payload);
        })
    });

    let mut app: WireframeApp = WireframeApp::new()?
        .buffer_capacity(BUFFER_CAPACITY)
        .with_message_assembler(TestAssembler)
        .route(ROUTE_ID, handler)?;
    if let Some(limit) = cap {
        app = app.max_concurrent_assemblies(limit);
    }

    let codec = app.length_codec();
    let (client_stream, server_stream) = tokio::io::duplex(64 * 1024);
    let client = Framed::new(client_stream, codec);
    let prepared = app.prepare().await?;
    let server = ServerTaskGuard::new(tokio::spawn(async move {
        prepared.handle_connection_result(server_stream).await
    }));
    Ok(Harness {
        client: Some(client),
        received,
        server: Some(server),
    })
}

/// Serialize and send one assembly payload.
async fn send_assembly(harness: &mut Harness, payload: Vec<u8>) -> io::Result<()> {
    let envelope = Envelope::new(ROUTE_ID, CORRELATION_ID, payload);
    let frame = BincodeSerializer
        .serialize(&envelope)
        .map_err(io::Error::other)?;
    harness
        .client
        .as_mut()
        .ok_or_else(|| io::Error::other("client already closed"))?
        .send(bytes::Bytes::from(frame))
        .await?;
    Ok(())
}

/// One assembly frame to send for a message key.
enum Frame<'a> {
    /// A non-final first frame.
    First { key: u64, body: &'a [u8] },
    /// A final continuation.
    Final { key: u64, body: &'a [u8] },
}

/// Build and send one assembly frame.
async fn send_frame(harness: &mut Harness, frame: Frame<'_>) -> io::Result<()> {
    let key = match frame {
        Frame::First { key, .. } | Frame::Final { key, .. } => key,
    };
    let payload = match frame {
        Frame::First { body, .. } => {
            test_helpers::first_frame_payload(MessageKey::from(key), body, false, None)
        }
        Frame::Final { body, .. } => test_helpers::continuation_frame_payload(
            MessageKey::from(key),
            FrameSequence::from(1),
            body,
            true,
        ),
    }
    .map_err(io::Error::other)?;
    send_assembly(harness, payload).await
}

/// Collect up to `count` dispatched payloads, stopping at the first quiet gap.
async fn receive(harness: &mut Harness, count: usize) -> Vec<Vec<u8>> {
    let mut payloads = Vec::new();
    for _ in 0..count {
        match tokio::time::timeout(RECEIVE_TIMEOUT, harness.received.recv()).await {
            Ok(Some(payload)) => payloads.push(payload),
            _ => break,
        }
    }
    payloads
}

/// Assert that no further payload arrives within the quiet window.
async fn assert_quiet(harness: &mut Harness) -> TestResult {
    if tokio::time::timeout(QUIET_TIMEOUT, harness.received.recv())
        .await
        .is_ok()
    {
        return Err("an over-cap message was dispatched".into());
    }
    Ok(())
}

#[tokio::test]
async fn configured_cap_limits_assemblies_on_the_connection_path() -> TestResult {
    let cap = NonZeroUsize::new(2).ok_or("cap must be non-zero")?;
    let harness = start(Some(cap)).await?;
    harness
        .run(async move |running| {
            for (key, body) in [(1_u64, b"a".as_slice()), (2, b"bb"), (3, b"ccc")] {
                send_frame(running, Frame::First { key, body }).await?;
            }
            for key in 1_u64..=3 {
                send_frame(running, Frame::Final { key, body: b"" }).await?;
            }

            let mut dispatched = receive(running, 3).await;
            dispatched.sort();
            let expected = vec![b"a".to_vec(), b"bb".to_vec()];
            if dispatched != expected {
                return Err(format!(
                    "only the two admitted keys may complete, got {dispatched:?}; an uncapped or \
                     ignored override would dispatch ccc"
                )
                .into());
            }
            assert_quiet(running).await?;
            Ok(())
        })
        .await
}

#[tokio::test]
async fn documented_default_cap_limits_assemblies_on_the_connection_path() -> TestResult {
    let harness = start(None).await?;
    harness
        .run(async move |running| {
            for key in 1..=DOCUMENTED_DEFAULT_CAP {
                let body =
                    [u8::try_from(key).map_err(|_| io::Error::other("test key fits in u8"))?];
                send_frame(running, Frame::First { key, body: &body }).await?;
            }
            let over_cap = DOCUMENTED_DEFAULT_CAP + 1;
            let body =
                [u8::try_from(over_cap).map_err(|_| io::Error::other("test key fits in u8"))?];
            send_frame(
                running,
                Frame::First {
                    key: over_cap,
                    body: &body,
                },
            )
            .await?;
            for key in 1..=over_cap {
                send_frame(running, Frame::Final { key, body: b"" }).await?;
            }

            let capacity = usize::try_from(DOCUMENTED_DEFAULT_CAP)
                .map_err(|_| io::Error::other("default cap fits in usize"))?;
            let mut dispatched = receive(running, capacity + 1).await;
            dispatched.sort();
            let mut expected = Vec::new();
            for key in 1..=DOCUMENTED_DEFAULT_CAP {
                expected.push(vec![
                    u8::try_from(key).map_err(|_| io::Error::other("test key fits in u8"))?,
                ]);
            }
            if dispatched != expected {
                return Err(format!(
                    "the server path must apply the documented default cap; got {dispatched:?}"
                )
                .into());
            }
            assert_quiet(running).await?;
            Ok(())
        })
        .await
}
