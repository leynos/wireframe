//! Shared harness for the connection-view integration tests.
//!
//! The harness owns the session-oriented application under test, a server
//! running it until a test stops it, and a length-delimited client. The
//! application models the smallest useful session protocol: a `login` request
//! records a name on the connection, and every later request reports what the
//! connection knows about itself.

use std::{
    convert::Infallible,
    future::Future,
    net::SocketAddr,
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use tokio::{net::TcpStream, sync::oneshot, task::JoinHandle, time::timeout};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{ConnectionView, Envelope, Handler, ResponseHandler, StreamingHandler, WireframeApp},
    middleware::{HandlerService, Service, ServiceRequest, ServiceResponse, Transform},
    request::{RequestBodyStream, RequestParts},
    response::Response,
    serializer::{BincodeSerializer, Serializer},
    server::{ServerError, WireframeServer},
    session::{ConnectionId, SessionRegistry},
};
use wireframe_testing::{
    TestResult,
    unused_listener,
    wait_for_listener_release,
    wait_for_server_readiness,
};

/// Buffered route, registered with `route`, that records a name.
pub(crate) const LOGIN_ROUTE: u32 = 1;
/// Buffered route, registered with `route_response`, that reports the session.
pub(crate) const WHOAMI_ROUTE: u32 = 2;
/// Streaming route that reports the session and the body it received.
pub(crate) const UPLOAD_ROUTE: u32 = 3;
/// Longest any single network step may wait before the test fails.
const NETWORK_WAIT: Duration = Duration::from_secs(5);

/// Frame type of the default codec, which keys the session registry.
type Frame = Bytes;

/// Per-connection state built by setup and lent to every handler.
///
/// Deliberately not `Clone`: a value that reaches teardown is the one setup
/// built, not a copy a handler could still be holding.
pub(crate) struct Session {
    /// Identifier setup observed for its own connection.
    pub(crate) connection_id: Option<ConnectionId>,
    /// Peer address setup observed for its own connection.
    pub(crate) peer: Option<SocketAddr>,
    /// Whether setup found its own push handle in the registry.
    pub(crate) was_published_at_setup: bool,
    /// Name recorded by the login route.
    name: Mutex<Option<String>>,
    /// Requests the middleware counted on this connection.
    requests: AtomicU32,
}

impl Session {
    /// Return the name the login route recorded, if any.
    pub(crate) fn name(&self) -> Option<String> {
        self.name
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Return how many buffered requests the middleware counted.
    pub(crate) fn requests(&self) -> u32 { self.requests.load(Ordering::SeqCst) }

    /// Describe the session as the reply payload the routes send.
    ///
    /// The fields are what a handler read through its [`ConnectionView`], not
    /// what setup stored, so the reply proves the view's own identity
    /// accessors and not just the lent state.
    fn report(&self, connection: &ConnectionView<'_>) -> String {
        format!(
            "name={};id={};peer={};requests={}",
            self.name().unwrap_or_default(),
            connection.connection_id().map_or(0, |id| id.as_u64()),
            connection
                .peer_addr()
                .map_or_else(String::new, |peer| peer.to_string()),
            self.requests(),
        )
    }
}

/// Sessions handed to teardown, in the order connections ended.
pub(crate) type TornDown = Arc<Mutex<Vec<Session>>>;

/// Concrete application type served by the harness.
type SessionApp = WireframeApp<BincodeSerializer, Session, Envelope>;

/// Record the request payload as the connection's name.
fn login_handler() -> Handler<Envelope> {
    Arc::new(|request: &Envelope, connection| {
        Box::pin(async move {
            // Yield first: the borrow of the view and its state must survive
            // an await, which a `'static` handler future could not express.
            tokio::task::yield_now().await;
            let Some(session) = connection.state::<Session>() else {
                return;
            };
            let name = String::from_utf8_lossy(request.payload_bytes()).into_owned();
            *session.name.lock().unwrap_or_else(PoisonError::into_inner) = Some(name);
        })
    })
}

/// Reply with what the connection view lends, or a fixed diagnostic.
fn session_reply(connection: &ConnectionView<'_>) -> Response<Envelope, ()> {
    let report = connection.state::<Session>().map_or_else(
        || String::from("no session"),
        |session| session.report(connection),
    );
    Response::Single(Envelope::new(WHOAMI_ROUTE, None, report.into_bytes()))
}

/// Reply with the session the connection view lends.
fn whoami_handler() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope, connection| Box::pin(async move { session_reply(&connection) }))
}

/// Reply with the session for an identifier no route registered.
///
/// The fallback receives the same view as a routed handler, so a connection
/// that falls back must still read its own state.
fn fallback_handler() -> ResponseHandler<Envelope> {
    Arc::new(|_request: &Envelope, connection| Box::pin(async move { session_reply(&connection) }))
}

/// Reply with the session and the number of body bytes received.
fn upload_handler() -> StreamingHandler {
    Arc::new(
        |_parts: RequestParts, mut body: RequestBodyStream, connection| {
            Box::pin(async move {
                let mut received = 0_usize;
                while let Some(chunk) = body.next().await {
                    received += chunk.ok()?.len();
                }
                let session = connection.state::<Session>()?;
                let report = format!("{};body={received}", session.report(&connection));
                Some(Bytes::from(report))
            })
        },
    )
}

/// Middleware that counts each buffered request on its own connection.
struct CountRequests;

/// Service that counts a request before delegating.
struct CountingService<S> {
    /// Next service in the chain.
    inner: S,
}

#[async_trait]
impl<S> Service for CountingService<S>
where
    S: Service<Error = Infallible> + Send + Sync + 'static,
{
    type Error = Infallible;

    /// Count the request against the session its connection lends.
    async fn call(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        if let Some(session) = request.connection().state::<Session>() {
            session.requests.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.call(request).await
    }
}

#[async_trait]
impl Transform<HandlerService<Envelope>> for CountRequests {
    type Output = HandlerService<Envelope>;

    /// Wrap the route so each request is counted on its connection.
    async fn transform(&self, service: HandlerService<Envelope>) -> Self::Output {
        let id = service.id();
        HandlerService::from_service(id, CountingService { inner: service })
    }
}

/// Build the session application, reporting torn-down sessions to `torn_down`.
fn build_app(
    registry: &Arc<SessionRegistry<Frame>>,
    torn_down: &TornDown,
) -> wireframe::app::Result<SessionApp> {
    let setup_registry = Arc::clone(registry);
    let sink = Arc::clone(torn_down);
    WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .with_session_registry(Arc::clone(registry))
        .route(LOGIN_ROUTE, login_handler())?
        .route_response(WHOAMI_ROUTE, whoami_handler())?
        .streaming_route(UPLOAD_ROUTE, upload_handler())?
        .fallback(fallback_handler())
        .wrap(CountRequests)?
        .on_connection_setup(move |connection: ConnectionView<'static>| {
            let published = Arc::clone(&setup_registry);
            async move {
                let connection_id = connection.connection_id();
                Session {
                    connection_id,
                    peer: connection.peer_addr(),
                    was_published_at_setup: connection_id
                        .is_some_and(|id| published.get(&id).is_some()),
                    name: Mutex::new(None),
                    requests: AtomicU32::new(0),
                }
            }
        })?
        .on_connection_teardown(move |session: Session| {
            let received = Arc::clone(&sink);
            async move {
                received
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(session);
            }
        })
}

/// A bound server plus the handles needed to stop it and inspect teardown.
pub(crate) struct RunningServer {
    /// Address the server is listening on.
    pub(crate) address: SocketAddr,
    /// Sessions teardown has received so far.
    pub(crate) torn_down: TornDown,
    /// Trigger that asks the server to stop accepting and drain.
    shutdown: oneshot::Sender<()>,
    /// Supervisor task, so a test can prove the server shut down cleanly.
    task: JoinHandle<Result<(), ServerError>>,
}

/// Serve the session application on an unused loopback port.
pub(crate) async fn serve() -> TestResult<RunningServer> {
    let torn_down: TornDown = Arc::new(Mutex::new(Vec::new()));
    let registry = Arc::new(SessionRegistry::new());
    let app = build_app(&registry, &torn_down)?;
    let server = WireframeServer::from_app(app)
        .workers(2)
        .bind_existing_listener(unused_listener()?)?;
    let address = server
        .local_addr()
        .ok_or_else(|| "server did not report a bound address".to_owned())?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let (shutdown, shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        server
            .ready_signal(ready_tx)
            .run_with_shutdown(async {
                drop(shutdown_rx.await);
            })
            .await
    });
    wait_for_server_readiness(ready_rx).await?;
    Ok(RunningServer {
        address,
        torn_down,
        shutdown,
        task,
    })
}

/// Stop the server and return every session teardown received.
pub(crate) async fn finish(server: RunningServer) -> TestResult<Vec<Session>> {
    let RunningServer {
        address,
        torn_down,
        shutdown,
        task,
    } = server;
    shutdown
        .send(())
        .map_err(|()| "the server shutdown receiver was dropped")?;
    bounded("the server task finishing", task).await???;
    wait_for_listener_release(address).await?;
    let sessions = std::mem::take(&mut *torn_down.lock().unwrap_or_else(PoisonError::into_inner));
    Ok(sessions)
}

/// Wait for `step` to finish, bounding it by [`NETWORK_WAIT`].
async fn bounded<T>(step: &str, future: impl Future<Output = T>) -> TestResult<T> {
    timeout(NETWORK_WAIT, future)
        .await
        .map_err(|_| format!("{step} did not complete within {NETWORK_WAIT:?}").into())
}

/// Client side of one connection, framed with the runtime's length prefix.
pub(crate) struct Client {
    /// Framed socket the requests travel over.
    framed: Framed<TcpStream, LengthDelimitedCodec>,
    /// Local address of the socket, which the server sees as the peer.
    pub(crate) local_addr: SocketAddr,
}

impl Client {
    /// Connect a length-delimited client to `address`.
    pub(crate) async fn connect(address: SocketAddr) -> TestResult<Self> {
        let stream = bounded("connecting to the server", TcpStream::connect(address)).await??;
        let local_addr = stream.local_addr()?;
        Ok(Self {
            framed: Framed::new(stream, LengthDelimitedCodec::new()),
            local_addr,
        })
    }

    /// Send `payload` to `route` and return the reply payload as text.
    pub(crate) async fn request(&mut self, route: u32, payload: &[u8]) -> TestResult<String> {
        let envelope = Envelope::new(route, Some(1), payload.to_vec());
        let encoded = BincodeSerializer.serialize(&envelope)?;
        bounded(
            "sending a request frame",
            self.framed.send(Bytes::from(encoded)),
        )
        .await??;
        let Some(frame) = bounded("waiting for the reply frame", self.framed.next()).await? else {
            return Err("the reply frame is missing".into());
        };
        let (reply, _): (Envelope, usize) = BincodeSerializer.deserialize(&frame?)?;
        Ok(String::from_utf8(reply.payload_bytes().to_vec())?)
    }

    /// Close the connection and wait for the server to finish with it.
    pub(crate) async fn close(mut self) -> TestResult {
        bounded(
            "closing the client's sending half",
            SinkExt::<Bytes>::close(&mut self.framed),
        )
        .await??;
        // The server closes its half once teardown is underway, so reading to
        // the end is what orders this call before the caller's assertions.
        // A frame error ends the stream too, so it is propagated: a
        // truncated frame after a valid reply must fail the test.
        while let Some(frame) = bounded("draining the connection", self.framed.next()).await? {
            frame?;
        }
        Ok(())
    }
}

/// Read one `key=value` field out of a session report.
pub(crate) fn field<'report>(report: &'report str, key: &str) -> Option<&'report str> {
    report
        .split(';')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(name, value)| (name == key).then_some(value))
}

/// Wait until teardown has received `count` sessions.
///
/// Teardown runs after the transport is released, so a client that has seen
/// the connection close may still be ahead of the callback.
pub(crate) async fn wait_for_teardowns(torn_down: &TornDown, count: usize) -> TestResult {
    bounded("teardown receiving every session", async {
        loop {
            if torn_down
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len()
                >= count
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
}
