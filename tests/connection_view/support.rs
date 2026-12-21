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
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{FutureExt, StreamExt};
use tokio::{sync::oneshot, time::timeout};
use wireframe::{
    app::{ConnectionView, Envelope, Handler, ResponseHandler, StreamingHandler, WireframeApp},
    middleware::{HandlerService, Service, ServiceRequest, ServiceResponse, Transform},
    request::{RequestBodyStream, RequestParts},
    response::Response,
    serializer::BincodeSerializer,
    server::{ServerError, WireframeServer},
    session::{ConnectionId, SessionRegistry},
    test_helpers::{JoinOutcome, ServerTaskGuard},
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
    /// Whether the login route read this connection's own identity.
    route_identity_matches: AtomicBool,
    /// Whether the counting middleware read this connection's own identity.
    middleware_identity_matches: AtomicBool,
    /// Reporting handlers that ran before the current report, in call order.
    reports: AtomicU32,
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
            "name={};id={};peer={};requests={};route_id_ok={};mw_id_ok={};reports={}",
            self.name().unwrap_or_default(),
            connection.connection_id().map_or(0, |id| id.as_u64()),
            connection
                .peer_addr()
                .map_or_else(String::new, |peer| peer.to_string()),
            self.requests(),
            u8::from(self.route_identity_matches.load(Ordering::SeqCst)),
            u8::from(self.middleware_identity_matches.load(Ordering::SeqCst)),
            self.reports.load(Ordering::SeqCst),
        )
    }

    /// Record that `connection` reports this session's own identity.
    fn record_middleware_identity(&self, connection: &ConnectionView<'_>) {
        self.middleware_identity_matches.store(
            connection.connection_id() == self.connection_id && connection.peer_addr() == self.peer,
            Ordering::SeqCst,
        );
    }

    /// Record that a reporting handler answered and let later ones see it.
    fn record_report(&self) { self.reports.fetch_add(1, Ordering::SeqCst); }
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
            session.route_identity_matches.store(
                connection.connection_id() == session.connection_id
                    && connection.peer_addr() == session.peer,
                Ordering::SeqCst,
            );
            let name = String::from_utf8_lossy(request.payload_bytes()).into_owned();
            *session.name.lock().unwrap_or_else(PoisonError::into_inner) = Some(name);
        })
    })
}

/// Reply with what the connection view lends, or a fixed diagnostic.
fn session_reply(connection: &ConnectionView<'_>) -> Response<Envelope, ()> {
    let state = connection.state::<Session>();
    let report = state.map_or_else(
        || String::from("no session"),
        |session| session.report(connection),
    );
    if let Some(session) = state {
        session.record_report();
    }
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
                session.record_report();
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
            session.record_middleware_identity(request.connection());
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
                    route_identity_matches: AtomicBool::new(false),
                    middleware_identity_matches: AtomicBool::new(false),
                    reports: AtomicU32::new(0),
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
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<ServerTaskGuard<Result<(), ServerError>>>,
}

/// Serve the session application on an unused loopback port.
#[rustfmt::skip]
pub(crate) async fn serve() -> TestResult<RunningServer> {
    let torn_down: TornDown = Arc::new(Mutex::new(Vec::new()));
    let registry = Arc::new(SessionRegistry::new());
    let app = build_app(&registry, &torn_down)?;
    let server = WireframeServer::from_app(app)
        .workers(2)
        .bind_existing_listener(unused_listener()?)?;
    let address = server.local_addr().ok_or("server did not report a bound address")?;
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
    Ok(RunningServer { address, torn_down, shutdown: Some(shutdown), task: Some(task) })
}

impl RunningServer {
    /// Stop accepting, drain, and wait for the supervisor to finish.
    #[rustfmt::skip]
    async fn stop(&mut self) -> TestResult {
        let mut signal_error = None;
        if let Some(shutdown) = self.shutdown.take()
            && shutdown.send(()).is_err()
        {
            signal_error = Some("the server shutdown receiver was dropped");
        }
        let Some(task) = self.task.take() else { return signal_error.map_or(Ok(()), |error| Err(error.into())); };
        match task.join_within(NETWORK_WAIT).await {
            JoinOutcome::Finished(result) => result?,
            JoinOutcome::Failed(error) => return Err(error.into()),
            JoinOutcome::TimedOut => return Err(format!("the server task finishing did not complete within {NETWORK_WAIT:?}").into()),
        }
        wait_for_listener_release(self.address).await?;
        signal_error.map_or(Ok(()), |error| Err(error.into()))
    }

    /// Abort the supervisor and await its termination.
    #[rustfmt::skip]
    pub(crate) async fn abort(&mut self) {
        let _ = self.shutdown.take();
        if let Some(task) = self.task.take() { let _cleanup = task.abort_and_join().await; }
    }

    /// Run `body` against the server, then stop and await it.
    ///
    /// A body error or panic aborts and awaits the server first, so an open
    /// client cannot stall teardown or leave the task running.
    ///
    /// # Errors
    ///
    /// Returns the body's error, or the server's failure after a clean body.
    ///
    /// # Panics
    ///
    /// Resumes the body's panic after the server has been stopped.
    #[rustfmt::skip]
    pub(crate) async fn run<R>(mut self, body: impl AsyncFnOnce(&mut Self) -> TestResult<R>) -> TestResult<R> {
        match AssertUnwindSafe(async { body(&mut self).await }).catch_unwind().await {
            Ok(Ok(value)) => { self.stop().await?; Ok(value) }
            Ok(Err(error)) => { self.abort().await; Err(error) }
            Err(payload) => { self.abort().await; resume_unwind(payload) }
        }
    }
}

/// Stop the server and return every session teardown received.
#[rustfmt::skip]
pub(crate) async fn finish(server: &mut RunningServer) -> TestResult<Vec<Session>> {
    server.stop().await?;
    let sessions = std::mem::take(&mut *server.torn_down.lock().unwrap_or_else(PoisonError::into_inner));
    Ok(sessions)
}

/// Wait for `step` to finish, bounding it by [`NETWORK_WAIT`].
pub(crate) async fn bounded<T>(step: &str, future: impl Future<Output = T>) -> TestResult<T> {
    timeout(NETWORK_WAIT, future)
        .await
        .map_err(|_| format!("{step} did not complete within {NETWORK_WAIT:?}").into())
}

/// Read one `key=value` field out of a session report.
#[rustfmt::skip]
pub(crate) fn field<'report>(report: &'report str, key: &str) -> Option<&'report str> {
    report.split(';').filter_map(|pair| pair.split_once('=')).find_map(|(name, value)| (name == key).then_some(value))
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
