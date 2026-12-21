//! Shared harness for the fallback-route integration tests.
//!
//! The harness owns a server bound to an unused loopback port, a
//! length-delimited client that speaks the runtime's wire format, the recorder
//! a fallback writes to, and the bounded I/O helpers the scenarios share. It
//! lives here so `tests/fallback_route.rs` reads as the scenarios it proves.

use std::{
    future::Future,
    net::SocketAddr,
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use futures::{FutureExt, SinkExt, StreamExt};
use tokio::{net::TcpStream, sync::oneshot, time::timeout};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{Envelope, Packet, ResponseHandler, WireframeApp},
    correlation::CorrelatableFrame,
    response::Response,
    serializer::{BincodeSerializer, Serializer},
    server::{ServerError, WireframeServer},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{
    LoggerHandle,
    TestResult,
    unused_listener,
    wait_for_listener_release,
    wait_for_server_readiness,
};

/// Concrete application type served by the fallback harness.
pub(crate) type TestApp = WireframeApp<BincodeSerializer, (), Envelope>;

/// Client side of one connection, framed with the runtime's length prefix.
pub(crate) type Client = Framed<TcpStream, LengthDelimitedCodec>;

/// Identifier of a request that has no registered route.
pub(crate) const UNKNOWN_ID: u32 = 9_001;
/// Identifier of the registered control route.
pub(crate) const CONTROL_ID: u32 = 1;
/// Correlation identifier carried by the scenario requests.
pub(crate) const CORRELATION_ID: Option<u64> = Some(42);
/// Longest any single network step may wait before the test fails.
pub(crate) const NETWORK_WAIT: Duration = Duration::from_secs(2);
/// Window in which a silent fallback must produce no frame.
pub(crate) const SETTLE_WAIT: Duration = Duration::from_millis(200);

/// A request observed by a fallback handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SeenRequest {
    /// Original message identifier.
    pub(crate) id: u32,
    /// Original correlation identifier.
    pub(crate) correlation_id: Option<u64>,
    /// Original payload bytes.
    pub(crate) payload: Vec<u8>,
}

impl SeenRequest {
    /// Describe the request an envelope carries.
    fn from_envelope(request: &Envelope) -> Self {
        Self {
            id: request.id(),
            correlation_id: request.correlation_id(),
            payload: request.payload_bytes().to_vec(),
        }
    }
}

/// Shared record of the requests a fallback observed.
#[derive(Clone, Default)]
pub(crate) struct Recorder(Arc<Mutex<Vec<SeenRequest>>>);

impl Recorder {
    /// Append one observed request.
    pub(crate) fn record(&self, request: &Envelope) {
        if let Ok(mut seen) = self.0.lock() {
            seen.push(SeenRequest::from_envelope(request));
        }
    }

    /// Return every observed request in arrival order.
    pub(crate) fn seen(&self) -> TestResult<Vec<SeenRequest>> {
        self.0
            .lock()
            .map(|guard| guard.to_vec())
            .map_err(|_| "the fallback recorder was poisoned".into())
    }
}

/// A fallback that replies with `payload` and the request's own identity.
pub(crate) fn replying_fallback(payload: &'static [u8]) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        let reply = Envelope::new(request.id(), request.correlation_id(), payload.to_vec());
        Box::pin(async move { Response::Single(reply) })
    })
}

/// A route response handler that replies with `payload`.
pub(crate) fn replying_route(payload: &'static [u8]) -> ResponseHandler<Envelope> {
    Arc::new(move |request: &Envelope, _| {
        let reply = Envelope::new(request.id(), request.correlation_id(), payload.to_vec());
        Box::pin(async move { Response::Single(reply) })
    })
}

/// A bound server plus the handles needed to stop it.
pub(crate) struct RunningServer {
    /// Address the server is listening on.
    pub(crate) address: SocketAddr,
    /// Trigger that asks the server to stop accepting and drain.
    shutdown: Option<oneshot::Sender<()>>,
    /// Supervisor task, so a test can prove the server shut down cleanly.
    task: Option<ServerTaskGuard<Result<(), ServerError>>>,
}

/// Serve `factory` on an unused loopback port until the test stops it.
pub(crate) async fn serve_with<F>(factory: F) -> TestResult<RunningServer>
where
    F: Fn() -> TestResult<TestApp> + Clone + Send + Sync + 'static,
{
    let server = WireframeServer::new(factory)
        .workers(1)
        .bind_existing_listener(unused_listener()?)?;
    let address = server
        .local_addr()
        .ok_or_else(|| "server did not report a bound address".to_owned())?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let (shutdown, shutdown_rx) = oneshot::channel();
    let task = ServerTaskGuard::new(tokio::spawn(async move {
        server
            .ready_signal(ready_tx)
            .run_with_shutdown(async {
                drop(shutdown_rx.await);
            })
            .await
    }));
    if let Err(error) = wait_for_server_readiness(ready_rx).await {
        let _cleanup = task.abort_and_join().await;
        return Err(error);
    }
    Ok(RunningServer {
        address,
        shutdown: Some(shutdown),
        task: Some(task),
    })
}

impl RunningServer {
    /// Stop the server gracefully and prove it exited without error.
    ///
    /// The bounded join aborts and awaits the task when it expires, so a
    /// failed stop never leaves the serve loop running.
    pub(crate) async fn stop(&mut self) -> TestResult {
        let mut signal_error = None;
        if let Some(shutdown) = self.shutdown.take()
            && shutdown.send(()).is_err()
        {
            signal_error = Some("the server shutdown receiver was dropped");
        }
        if let Some(task) = self.task.take() {
            match task.join_within(NETWORK_WAIT).await {
                JoinOutcome::Finished(result) => result?,
                JoinOutcome::Failed(error) => {
                    return Err(format!("the server task failed: {error}").into());
                }
                JoinOutcome::TimedOut => {
                    return Err(format!("the server did not stop within {NETWORK_WAIT:?}").into());
                }
            }
        }
        if let Some(error) = signal_error {
            return Err(error.into());
        }
        Ok(())
    }

    /// Abort and await the server if the body did not already stop it.
    async fn abort(&mut self) {
        let _ = self.shutdown.take();
        if let Some(task) = self.task.take() {
            let _cleanup = task.abort_and_join().await;
        }
    }

    /// Run the scenario under the server guard, then stop and await the server.
    ///
    /// A body error or panic aborts and awaits the server before propagating;
    /// a successful body stops the server gracefully and waits for its listener
    /// to be released.
    pub(crate) async fn run<R>(
        mut self,
        body: impl AsyncFnOnce(&mut Self) -> TestResult<R>,
    ) -> TestResult<R> {
        let address = self.address;
        let result = AssertUnwindSafe(async { body(&mut self).await })
            .catch_unwind()
            .await;
        match result {
            Ok(Ok(value)) => {
                self.stop().await?;
                wait_for_listener_release(address).await?;
                Ok(value)
            }
            Ok(Err(error)) => {
                self.abort().await;
                Err(error)
            }
            Err(payload) => {
                self.abort().await;
                resume_unwind(payload)
            }
        }
    }
}

/// Wait for `step` to finish, bounding it by [`NETWORK_WAIT`].
pub(crate) async fn bounded<T>(step: &str, future: impl Future<Output = T>) -> TestResult<T> {
    timeout(NETWORK_WAIT, future)
        .await
        .map_err(|_| format!("{step} did not complete within {NETWORK_WAIT:?}").into())
}

/// Connect a length-delimited client to `address`.
pub(crate) async fn connect(address: SocketAddr) -> TestResult<Client> {
    let stream = bounded("connecting to the server", TcpStream::connect(address)).await??;
    Ok(Framed::new(stream, LengthDelimitedCodec::new()))
}

/// Send one request envelope.
pub(crate) async fn send_request(
    client: &mut Client,
    id: u32,
    correlation_id: Option<u64>,
    payload: &[u8],
) -> TestResult {
    let envelope = Envelope::new(id, correlation_id, payload.to_vec());
    let encoded = BincodeSerializer.serialize(&envelope)?;
    bounded("sending a request frame", client.send(Bytes::from(encoded))).await??;
    Ok(())
}

/// Read one reply frame and return its decoded envelope.
pub(crate) async fn read_envelope(client: &mut Client) -> TestResult<Envelope> {
    let Some(frame) = bounded("waiting for a reply frame", client.next()).await? else {
        return Err("the reply frame is missing".into());
    };
    let (envelope, _): (Envelope, usize) = BincodeSerializer.deserialize(&frame?)?;
    Ok(envelope)
}

/// Report whether a reply frame arrives within `wait`, failing on EOF.
///
/// A closed connection is not silence: no later frame can arrive, so treating
/// it as a quiet window would let a dropped connection pass a silence
/// assertion.
pub(crate) async fn reply_within(client: &mut Client, wait: Duration) -> TestResult<bool> {
    match timeout(wait, client.next()).await {
        Ok(Some(frame)) => {
            frame?;
            Ok(true)
        }
        Ok(None) => Err("the connection closed while waiting for a frame".into()),
        Err(_) => Ok(false),
    }
}

/// Close the client's sending half.
pub(crate) async fn close_client(client: &mut Client) -> TestResult {
    bounded(
        "closing the client's sending half",
        SinkExt::<Bytes>::close(client),
    )
    .await??;
    Ok(())
}

/// Assert a reply frame carried the expected identity and payload.
pub(crate) fn assert_reply(reply: &Envelope, id: u32, correlation_id: Option<u64>, payload: &[u8]) {
    assert_eq!(reply.id(), id, "the reply identifier");
    assert_eq!(
        reply.correlation_id(),
        correlation_id,
        "the reply correlation"
    );
    assert_eq!(reply.payload_bytes(), payload, "the reply payload");
}

/// Assert a window closed with no reply frame.
pub(crate) fn assert_silent(has_reply: bool, expectation: &str) {
    assert!(!has_reply, "{expectation}");
}

/// Assert the fallback observed exactly `expected`.
pub(crate) fn assert_seen(seen: &[SeenRequest], expected: &[SeenRequest], expectation: &str) {
    assert_eq!(seen, expected, "{expectation}");
}

/// Return whether `record` is the no-handler warning for an identifier.
fn is_unknown_warning(record: &logtest::Record, message_id: u32, correlation_id: u64) -> bool {
    record.level() == log::Level::Warn
        && record.args().contains("no handler for message id")
        && record.args().contains(&format!("message_id={message_id}"))
        && record
            .args()
            .contains(&format!("correlation_id=Some({correlation_id})"))
}

/// Assert a warning naming the dropped identifier and its correlation.
pub(crate) fn assert_unknown_warning(log: &mut LoggerHandle) -> TestResult {
    while let Some(record) = log.pop() {
        if is_unknown_warning(&record, UNKNOWN_ID, 42) {
            return Ok(());
        }
    }
    Err("the unknown identifier should be logged with its identity".into())
}

/// Return whether `record` is the fallback-dispatch diagnostic.
fn is_fallback_dispatch(
    record: &logtest::Record,
    message_id: u32,
    correlation_id: Option<u64>,
) -> bool {
    record.level() == log::Level::Debug
        && record.args().contains("dispatching to fallback handler")
        && record.args().contains(&format!("message_id={message_id}"))
        && record
            .args()
            .contains(&format!("correlation_id={correlation_id:?}"))
}

/// Assert the fallback dispatch was logged with the original identity.
pub(crate) fn assert_fallback_dispatch(
    log: &mut LoggerHandle,
    message_id: u32,
    correlation_id: Option<u64>,
) -> TestResult {
    while let Some(record) = log.pop() {
        if is_fallback_dispatch(&record, message_id, correlation_id) {
            return Ok(());
        }
    }
    Err(format!("the fallback dispatch for message {message_id} should be logged").into())
}
