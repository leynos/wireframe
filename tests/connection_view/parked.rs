//! The parked dispatch path carries the connection's own view.
//!
//! A connection admits one streaming body at a time. A message that completes
//! while that slot is busy is parked and dispatched once the slot frees. Two
//! parked consumers read the connection view: the parked streaming handler and
//! the parked buffered route's middleware. This test holds the first body open,
//! parks one request of each kind behind it, and asserts that both replies name
//! the connection they arrived on. `stream_parked_view_tests.rs` pins the same
//! two consumers deterministically, without relying on the park ordering. The
//! parked streaming reply also carries a response context, but
//! `forward_service_response` consumes no view from it, so a detached value
//! there is not observable.

use std::{
    net::SocketAddr,
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::{FutureExt, StreamExt};
use tokio::{
    sync::{Notify, oneshot},
    time::timeout,
};
use wireframe::{
    app::{ConnectionView, Envelope, ResponseHandler, StreamingHandler, WireframeApp},
    request::{RequestBodyStream, RequestParts},
    response::Response,
    serializer::BincodeSerializer,
    server::{ServerError, WireframeServer},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{
    TestResult,
    unused_listener,
    wait_for_listener_release,
    wait_for_server_readiness,
};

use super::{client::Client, support::field as field_value};

/// Streaming route used by the parked test.
const PARK_ROUTE: u32 = 1;
/// Buffered route used by the parked test.
const PING_ROUTE: u32 = 2;
/// Longest any single step may wait before the test fails.
const STEP_WAIT: Duration = Duration::from_secs(5);
/// Time the first handler stays open, so later messages are parked behind it.
const PARK_WINDOW: Duration = Duration::from_millis(300);

/// Which dispatch surface produced a report.
#[derive(Clone, Copy)]
enum Surface {
    /// The first streaming invocation.
    First,
    /// A later streaming invocation, by call index.
    ParkedStream(u32),
    /// The parked buffered route.
    Parked,
}

impl Surface {
    /// Return whether `tag` names this surface.
    fn matches(self, tag: &str) -> bool {
        match self {
            Self::First => tag == "stream-0",
            Self::ParkedStream(call) => tag == format!("stream-{call}"),
            Self::Parked => tag == "ping",
        }
    }
}

/// Report field a test reads.
#[derive(Clone, Copy)]
enum Field {
    /// Connection identifier.
    Id,
    /// Peer address.
    Peer,
    /// Setup token.
    Token,
    /// Dispatch surface.
    Tag,
}

impl Field {
    /// Key the field is written under.
    const fn key(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Peer => "peer",
            Self::Token => "token",
            Self::Tag => "tag",
        }
    }
}

/// What one reply must report.
struct Expectation<'a> {
    /// Surface the reply came from.
    surface: Surface,
    /// Connection identifier the reply must name.
    id: &'a str,
    /// Peer address the reply must name.
    peer: SocketAddr,
}

/// Value setup created for the connection under test.
struct Session {
    /// Token distinguishing this connection's setup value from any other.
    token: u64,
}

/// Gate that holds the first streaming handler open.
#[derive(Default)]
struct Gate {
    /// Streaming handler invocations so far.
    calls: AtomicU32,
    /// Signalled when the first handler is running.
    started: Notify,
    /// Releases the first handler once later messages are parked.
    release: Notify,
}

/// Describe the connection `connection` names, or `None` without its state.
fn describe(connection: &ConnectionView<'_>, surface: Surface) -> Option<String> {
    let session = connection.state::<Session>()?;
    let tag = match surface {
        Surface::First => "stream-0".to_owned(),
        Surface::ParkedStream(call) => format!("stream-{call}"),
        Surface::Parked => "ping".to_owned(),
    };
    Some(format!(
        "tag={tag};id={};peer={};token={}",
        connection.connection_id().map_or(0, |id| id.as_u64()),
        connection
            .peer_addr()
            .map_or_else(String::new, |peer| peer.to_string()),
        session.token,
    ))
}

/// Streaming handler that holds its first call until `gate.release`.
fn parked_stream_handler(gate: Arc<Gate>) -> StreamingHandler {
    Arc::new(
        move |_parts: RequestParts, mut body: RequestBodyStream, connection| {
            let held = Arc::clone(&gate);
            Box::pin(async move {
                let call = held.calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    held.started.notify_one();
                    held.release.notified().await;
                }
                while let Some(chunk) = body.next().await {
                    let _ = chunk.ok()?;
                }
                let surface = if call == 0 {
                    Surface::First
                } else {
                    Surface::ParkedStream(call)
                };
                Some(Bytes::from(describe(&connection, surface)?))
            })
        },
    )
}

/// Buffered handler whose reply reports the connection it ran for.
fn ping_handler() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope, connection| {
        Box::pin(async move {
            let body =
                describe(&connection, Surface::Parked).unwrap_or_else(|| "no session".to_owned());
            Response::Single(Envelope::new(PING_ROUTE, None, body.into_bytes()))
        })
    })
}

/// A bound server plus the handles needed to stop it.
struct ParkedServer {
    /// Address the server is listening on.
    address: SocketAddr,
    /// Trigger that asks the server to drain and stop.
    shutdown: Option<oneshot::Sender<()>>,
    /// Supervisor task, so the test proves the server shut down cleanly.
    task: Option<ServerTaskGuard<Result<(), ServerError>>>,
}

/// Build and spawn the parked-test application.
async fn serve(gate: Arc<Gate>) -> TestResult<ParkedServer> {
    let tokens = Arc::new(AtomicU64::new(0));
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .streaming_route(PARK_ROUTE, parked_stream_handler(gate))?
        .route_response(PING_ROUTE, ping_handler())?
        .on_connection_setup(move |_connection: ConnectionView<'static>| {
            let token = tokens.fetch_add(1, Ordering::SeqCst) + 1;
            async move { Session { token } }
        })?;
    let server = WireframeServer::from_app(app)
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
    Ok(ParkedServer {
        address,
        shutdown: Some(shutdown),
        task: Some(task),
    })
}

impl ParkedServer {
    /// Stop the server and wait for it to finish.
    async fn stop(&mut self) -> TestResult {
        let mut signal_error = None;
        if let Some(shutdown) = self.shutdown.take()
            && shutdown.send(()).is_err()
        {
            signal_error = Some("the server shutdown receiver was dropped");
        }
        let Some(task) = self.task.take() else {
            return signal_error.map_or(Ok(()), |error| Err(error.into()));
        };
        match task.join_within(STEP_WAIT).await {
            JoinOutcome::Finished(result) => {
                result?;
            }
            JoinOutcome::Failed(error) => return Err(error.into()),
            JoinOutcome::TimedOut => return Err("the server did not shut down".into()),
        }
        wait_for_listener_release(self.address).await?;
        signal_error.map_or(Ok(()), |error| Err(error.into()))
    }

    /// Abort the supervisor and await its termination.
    async fn abort(&mut self) {
        let _ = self.shutdown.take();
        if let Some(task) = self.task.take() {
            let _cleanup = task.abort_and_join().await;
        }
    }

    /// Run `body`, then stop and await the server.
    async fn run<R>(mut self, body: impl AsyncFnOnce(&mut Self) -> TestResult<R>) -> TestResult<R> {
        match AssertUnwindSafe(async { body(&mut self).await })
            .catch_unwind()
            .await
        {
            Ok(Ok(value)) => {
                self.stop().await?;
                Ok(value)
            }
            Ok(Err(error)) => {
                self.abort().await;
                Err(error)
            }
            Err(payload) => {
                self.abort().await;
                resume_unwind(payload);
            }
        }
    }
}

/// Read one reply payload, bounding the wait.
async fn reply(client: &mut Client) -> TestResult<String> {
    timeout(STEP_WAIT, client.reply())
        .await
        .map_err(|_| "a reply did not arrive".to_owned())?
}

/// Require `report` to carry `field`.
fn require(report: &str, field: Field) -> TestResult<&str> {
    field_value(report, field.key())
        .ok_or_else(|| format!("the reply {report:?} carries no {}", field.key()).into())
}

/// Require `report` to name the connection, its peer, its setup value, and surface.
fn check_report(report: &str, expect: &Expectation<'_>) -> TestResult {
    let id = require(report, Field::Id)?;
    if id != expect.id {
        return Err(format!("the reply named connection {id}, expected {}", expect.id).into());
    }
    let peer = require(report, Field::Peer)?;
    let expected_peer = expect.peer.to_string();
    if peer != expected_peer {
        return Err(format!("the reply named peer {peer}, expected {expected_peer}").into());
    }
    let token = require(report, Field::Token)?;
    if token != "1" {
        return Err(format!("the reply named setup token {token}, expected 1").into());
    }
    let tag = require(report, Field::Tag)?;
    if !expect.surface.matches(tag) {
        return Err(format!("the reply ran {tag}, which is not its surface").into());
    }
    Ok(())
}

/// A message parked behind a live body still reads its own connection.
#[tokio::test]
async fn a_parked_message_reads_its_own_connection() -> TestResult {
    let gate = Arc::new(Gate::default());
    let server = serve(Arc::clone(&gate)).await?;
    server
        .run(async move |running| {
            let mut client = Client::connect(running.address).await?;
            park_behind_open_stream(&mut client, &gate).await?;
            let replies = read_parked_replies(&mut client).await?;
            check_parked_replies(&replies, client.local_addr)
        })
        .await
}

/// Hold the first stream open, park two later requests, then release it.
async fn park_behind_open_stream(client: &mut Client, gate: &Gate) -> TestResult<()> {
    client.send(PARK_ROUTE, b"first").await?;
    timeout(STEP_WAIT, gate.started.notified())
        .await
        .map_err(|_| "the first handler did not start".to_owned())?;
    // Both later messages complete while the first handler holds the slot, so
    // the server parks them: one streaming request and one buffered request.
    client.send(PARK_ROUTE, b"second").await?;
    client.send(PING_ROUTE, b"").await?;
    tokio::time::sleep(PARK_WINDOW).await;
    gate.release.notify_one();
    Ok(())
}

/// Read the first and both parked replies in dispatch order.
async fn read_parked_replies(client: &mut Client) -> TestResult<(String, String, String)> {
    let first = reply(client).await?;
    let parked_stream = reply(client).await?;
    let parked_ping = reply(client).await?;
    Ok((first, parked_stream, parked_ping))
}

/// Assert all three replies name the same connection, peer, setup, surface.
fn check_parked_replies(replies: &(String, String, String), peer: SocketAddr) -> TestResult<()> {
    let (first, parked_stream, parked_ping) = replies;
    let first_id = require(first, Field::Id)?;
    if first_id == "0" {
        return Err("the view reported no connection identifier".into());
    }
    for (surface, report) in [
        (Surface::First, first),
        (Surface::ParkedStream(1), parked_stream),
        (Surface::Parked, parked_ping),
    ] {
        check_report(
            report,
            &Expectation {
                surface,
                id: first_id,
                peer,
            },
        )?;
    }
    Ok(())
}
