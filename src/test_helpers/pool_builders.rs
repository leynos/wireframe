//! Builders for pooled clients used by unit and behavioural tests.
//!
//! Kept apart from [`super::pool_client`] so the pooled fixture server and the
//! pooled client recipes each stay within the module size limit.

#[cfg(feature = "testkit")]
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use futures::FutureExt;
use tokio::sync::mpsc;

#[cfg(feature = "testkit")]
use super::pool_client::PoolServerBehavior;
use super::pool_client::{ClientHello, PoolTestServer, ServerAck, TestClientPool};
use crate::{
    client::{
        ClientError,
        ClientHookError,
        ClientPoolConfig,
        WireframeClient,
        WireframeClientBuilder,
    },
    serializer::BincodeSerializer,
};

/// Decode the fixture's handshake response and return any buffered bytes.
async fn read_server_ack(stream: &mut tokio::net::TcpStream) -> std::io::Result<Vec<u8>> {
    let (ack, leftover) = crate::preamble::read_preamble::<_, ServerAck>(stream)
        .await
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    if ack.accepted {
        Ok(leftover)
    } else {
        Err(std::io::Error::other("server rejected preamble"))
    }
}

/// Connection state recorded by the lifecycle fixture: the generation number
/// assigned to a physical connection when it is established.
pub type LifecycleGeneration = usize;

/// Pool type whose lifecycle hooks record connection generations.
pub type LifecycleTestClientPool =
    crate::client::WireframeClientPool<BincodeSerializer, ClientHello, LifecycleGeneration>;

/// Observable effects of the hooks configured by [`build_lifecycle_pool`].
pub struct LifecycleCounters {
    /// How many setup callbacks have run.
    pub setup_count: Arc<AtomicUsize>,
    /// Generations reported by teardown callbacks, in completion order.
    pub teardown_generations: mpsc::UnboundedReceiver<LifecycleGeneration>,
    /// How many error-hook invocations have run.
    pub error_count: Arc<AtomicUsize>,
}

/// Build the shared preamble handshake for pooled test fixtures.
///
/// The counter records how many connections completed the handshake, which
/// lets callers distinguish a warm socket reuse from a fresh connection.
fn pooled_client_builder(
    preamble_callback_count: Arc<AtomicUsize>,
) -> WireframeClientBuilder<BincodeSerializer, ClientHello, ()> {
    WireframeClient::builder()
        .with_preamble(ClientHello { version: 1 })
        .on_preamble_success(move |_preamble, stream| {
            let callback_count = preamble_callback_count.clone();
            async move {
                callback_count.fetch_add(1, Ordering::SeqCst);
                read_server_ack(stream).await
            }
            .boxed()
        })
}

/// Build a pooled client configured for the shared test protocol.
pub fn build_pooled_client(
    addr: SocketAddr,
    config: ClientPoolConfig,
    preamble_callback_count: Arc<AtomicUsize>,
) -> impl std::future::Future<Output = Result<TestClientPool, ClientError>> {
    pooled_client_builder(preamble_callback_count).connect_pool(addr, config)
}

/// Build a pooled client with a preamble counter for tracking warm reuse.
///
/// If pool construction fails, the fixture server is shut down and awaited
/// before the builder's error is returned.
///
/// # Errors
///
/// Returns an error if the server cannot be started or the pool connection fails.
pub async fn build_preamble_pool(
    config: ClientPoolConfig,
) -> Result<(PoolTestServer, TestClientPool, Arc<AtomicUsize>), ClientError> {
    let server = PoolTestServer::start().await?;
    build_preamble_pool_with(server, |addr, count| {
        build_pooled_client(addr, config, count)
    })
    .await
}

/// Build a pooled client against a started server, cleaning up on failure.
///
/// This is the shared implementation behind [`build_preamble_pool`]; the
/// builder closure is injectable so tests can exercise the failure path that
/// lazily constructing a pool does not naturally reach.
async fn build_preamble_pool_with<F, Fut>(
    mut server: PoolTestServer,
    build: F,
) -> Result<(PoolTestServer, TestClientPool, Arc<AtomicUsize>), ClientError>
where
    F: FnOnce(SocketAddr, Arc<AtomicUsize>) -> Fut,
    Fut: std::future::Future<Output = Result<TestClientPool, ClientError>>,
{
    let preamble_callback_count = Arc::new(AtomicUsize::new(0));
    match build(server.addr, Arc::clone(&preamble_callback_count)).await {
        Ok(pool) => Ok((server, pool, preamble_callback_count)),
        Err(error) => {
            let _cleanup = server.shutdown().await;
            Err(error)
        }
    }
}

/// Build a pooled client whose lifecycle hooks record connection generations.
///
/// Setup assigns each new physical connection the next generation number and
/// stores it as that connection's state. Teardown reports the generation it
/// was given, so a caller can tell which physical connection was closed. The
/// error hook counts invocations separately.
///
/// # Errors
///
/// Returns an error if the pool cannot be constructed. Connections open
/// lazily, so handshake failures surface on the first lease operation.
pub async fn build_lifecycle_pool(
    addr: SocketAddr,
    config: ClientPoolConfig,
) -> Result<(LifecycleTestClientPool, LifecycleCounters), ClientError> {
    let setup_count = Arc::new(AtomicUsize::new(0));
    let error_count = Arc::new(AtomicUsize::new(0));
    let (teardown_sender, teardown_generations) = mpsc::unbounded_channel();

    // This fixture only needs the handshake to complete; it does not inspect
    // how many preamble callbacks ran.
    let preamble_callback_count = Arc::new(AtomicUsize::new(0));
    let setup_counter = Arc::clone(&setup_count);
    let error_counter = Arc::clone(&error_count);

    let pool = pooled_client_builder(preamble_callback_count)
        .on_connection_setup(move || {
            let counter = Arc::clone(&setup_counter);
            async move {
                // `fetch_add` returns the previous count, so numbering starts
                // at generation 1.
                counter.fetch_add(1, Ordering::SeqCst) + 1
            }
        })
        .on_connection_teardown(move |generation| {
            // A closed receiver means the fixture is gone; losing a report
            // must not panic a pool worker.
            let _send_result = teardown_sender.send(generation);
            async {}
        })
        .on_error(move |_error| {
            let counter = Arc::clone(&error_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        })
        .connect_pool(addr, config)
        .await?;

    Ok((
        pool,
        LifecycleCounters {
            setup_count,
            teardown_generations,
            error_count,
        },
    ))
}

/// Pool type whose contextual hooks record the setup generation.
pub type ContextualTestClientPool =
    crate::client::WireframeClientPool<BincodeSerializer, ClientHello, LifecycleGeneration>;

/// Observations and controls produced by [`build_contextual_pool`].
pub struct ContextualPoolControls {
    /// How many setup callbacks have run.
    pub setup_count: Arc<AtomicUsize>,
    /// Generations observed by the outbound hook, in call order.
    pub observed_generations: Arc<Mutex<Vec<LifecycleGeneration>>>,
    /// Signing sequence advanced by the first outbound hook.
    pub signing_sequence: Arc<AtomicUsize>,
    /// When set, the next outbound hook mutates the connection state.
    pub mutate_next_request: Arc<AtomicBool>,
    /// When set, the next outbound frame is rejected.
    pub reject_next_request: Arc<AtomicBool>,
    /// When set, the next inbound frame is rejected.
    pub reject_next_response: Arc<AtomicBool>,
}

/// Build a pooled client whose contextual hooks expose the setup generation.
///
/// The outbound hooks can mutate the generation and record it, which lets a
/// caller prove whether two leases observed the same physical socket. Either
/// hook can be armed to reject one frame, so tests can compare the recycling
/// policy for outbound and inbound rejections.
///
/// # Errors
///
/// Returns an error if the pool cannot be constructed. Connections open
/// lazily, so handshake failures surface on the first lease operation.
pub async fn build_contextual_pool(
    addr: SocketAddr,
    config: ClientPoolConfig,
) -> Result<(ContextualTestClientPool, ContextualPoolControls), ClientError> {
    let setup_count = Arc::new(AtomicUsize::new(0));
    let observed_generations = Arc::new(Mutex::new(Vec::new()));
    let signing_sequence = Arc::new(AtomicUsize::new(0));
    let mutate_next_request = Arc::new(AtomicBool::new(false));
    let reject_next_request = Arc::new(AtomicBool::new(false));
    let reject_next_response = Arc::new(AtomicBool::new(false));
    // This fixture only needs the handshake to complete; it does not inspect
    // how many preamble callbacks ran.
    let preamble_callback_count = Arc::new(AtomicUsize::new(0));

    let setup_counter = Arc::clone(&setup_count);
    let observed = Arc::clone(&observed_generations);
    let sequence = Arc::clone(&signing_sequence);
    let mutate_request = Arc::clone(&mutate_next_request);
    let reject_request = Arc::clone(&reject_next_request);
    let reject_response = Arc::clone(&reject_next_response);

    let pool = pooled_client_builder(preamble_callback_count)
        .on_connection_setup(move || {
            let counter = Arc::clone(&setup_counter);
            async move { counter.fetch_add(1, Ordering::SeqCst) + 1 }
        })
        .try_before_send(move |ctx| {
            // A signing-style hook advances captured shared state before any
            // later hook runs. If the later hook rejects, the frame never
            // reaches the wire, so the connection must not be reused.
            sequence.fetch_add(1, Ordering::SeqCst);
            if mutate_request.swap(false, Ordering::SeqCst)
                && let Some(state) = ctx.state_mut()
            {
                *state += 100;
            }
            Ok(())
        })
        .try_before_send(move |ctx| {
            let mut log = observed.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(generation) = ctx.state() {
                log.push(*generation);
            }
            drop(log);
            if reject_request.swap(false, Ordering::SeqCst) {
                return Err(ClientHookError::new("request rejected by pool hook"));
            }
            Ok(())
        })
        .try_after_receive(move |_ctx| {
            if reject_response.swap(false, Ordering::SeqCst) {
                return Err(ClientHookError::new("response rejected by pool hook"));
            }
            Ok(())
        })
        .connect_pool(addr, config)
        .await?;

    Ok((
        pool,
        ContextualPoolControls {
            setup_count,
            observed_generations,
            signing_sequence,
            mutate_next_request,
            reject_next_request,
            reject_next_response,
        },
    ))
}

/// Build a pooled client without connection state whose outbound hook can
/// reject one request.
///
/// No `on_connection_setup` handler is installed, so the client has no
/// connection state. That is the case where a rejection could appear safe to
/// reuse; the client must still discard the socket before the next lease.
///
/// # Errors
///
/// Returns an error if the pool cannot be constructed. Connections open
/// lazily, so handshake failures surface on the first lease operation.
pub async fn build_stateless_rejecting_pool(
    addr: SocketAddr,
    config: ClientPoolConfig,
) -> Result<(TestClientPool, Arc<AtomicBool>), ClientError> {
    let reject_next_request = Arc::new(AtomicBool::new(false));
    let reject = Arc::clone(&reject_next_request);
    // This fixture only needs the handshake to complete; it does not inspect
    // how many preamble callbacks ran.
    let preamble_callback_count = Arc::new(AtomicUsize::new(0));

    let pool = pooled_client_builder(preamble_callback_count)
        .try_before_send(move |_ctx| {
            if reject.swap(false, Ordering::SeqCst) {
                return Err(ClientHookError::new("stateless request rejected"));
            }
            Ok(())
        })
        .connect_pool(addr, config)
        .await?;

    Ok((pool, reject_next_request))
}

/// Run an async scenario against a fresh pooled test server, then shut it down.
///
/// Every pool test needs the same lifecycle: start the fixture, run the client
/// work, and stop the accept loop plus its connection tasks even when the
/// scenario returns early or panics. The returned value is the body's result;
/// the fixture's accept-loop join is surfaced as a test failure after a clean
/// body.
///
/// # Errors
///
/// Returns the body's error, or the accept loop's join error after a clean
/// body.
///
/// # Panics
///
/// Resumes the body's panic after the server has been shut down and joined.
#[cfg(feature = "testkit")]
pub async fn run_pool_server_scenario<R, F>(
    behaviour: PoolServerBehavior,
    body: F,
) -> crate::testkit::TestResult<R>
where
    F: AsyncFnOnce(&PoolTestServer) -> crate::testkit::TestResult<R>,
{
    let mut server = PoolTestServer::start_with_behavior(behaviour).await?;
    let result = AssertUnwindSafe(async { body(&server).await })
        .catch_unwind()
        .await;
    let shutdown = server.shutdown().await;
    match result {
        Ok(Ok(value)) => {
            shutdown?;
            Ok(value)
        }
        Ok(Err(error)) => Err(error),
        Err(payload) => {
            let _cleanup = shutdown;
            resume_unwind(payload);
        }
    }
}

#[cfg(all(test, feature = "testkit"))]
#[path = "pool_builders_tests.rs"]
mod tests;
