//! Shared support for the fallible, context-aware client hook tests.
//!
//! The harnesses here mirror [`super::request_hooks_support`] but parameterize
//! the client over an arbitrary connection state type, which the contextual
//! hooks require.

use std::{
    future::{Ready, ready},
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use futures::{Future, StreamExt};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe_testing::ServerMode;

use super::{
    helpers::{TestResult, bind_loopback, spawn_frame_server},
    request_hooks_support::spawn_capturing_server,
};
use crate::{
    client::{ClientError, WireframeClient, WireframeClientBuilder},
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
    test_helpers::ServerTaskGuard,
};

/// Client type used by the stateful hook harnesses.
pub(super) type StatefulTestClient<C> =
    WireframeClient<BincodeSerializer, RewindStream<tokio::net::TcpStream>, C>;

/// The builder form produced by [`WireframeClient::builder`].
pub(super) type DefaultBuilder = WireframeClientBuilder<BincodeSerializer, (), ()>;

/// Run a stateful hook test against an echoing frame server.
pub(super) async fn run_stateful_hook_test<C, F, T>(configure: F, test_body: T) -> TestResult
where
    C: Send + 'static,
    F: FnOnce(DefaultBuilder) -> WireframeClientBuilder<BincodeSerializer, (), C>,
    T: for<'a> FnOnce(
        &'a mut StatefulTestClient<C>,
    ) -> Pin<Box<dyn Future<Output = TestResult> + 'a>>,
{
    run_with_server(configure, test_body, spawn_frame_server(ServerMode::Echo)).await
}

/// Run a stateful hook test against a server that captures every frame.
pub(super) async fn run_stateful_capture_test<C, F, T>(
    configure: F,
    test_body: T,
) -> TestResult<Vec<Vec<u8>>>
where
    C: Send + 'static,
    F: FnOnce(DefaultBuilder) -> WireframeClientBuilder<BincodeSerializer, (), C>,
    T: for<'a> FnOnce(
        &'a mut StatefulTestClient<C>,
    ) -> Pin<Box<dyn Future<Output = TestResult> + 'a>>,
{
    run_with_server(configure, test_body, spawn_capturing_server()).await
}

/// Run a stateful hook test against a server that records without replying.
///
/// `send_streaming` does not read replies. Echoing them would leave unread
/// data in the client's receive buffer, and dropping the client could send a
/// reset that discards the last frame before the server records it.
pub(super) async fn run_stateful_record_test<C, F, T>(
    configure: F,
    test_body: T,
) -> TestResult<Vec<Vec<u8>>>
where
    C: Send + 'static,
    F: FnOnce(DefaultBuilder) -> WireframeClientBuilder<BincodeSerializer, (), C>,
    T: for<'a> FnOnce(
        &'a mut StatefulTestClient<C>,
    ) -> Pin<Box<dyn Future<Output = TestResult> + 'a>>,
{
    run_with_server(configure, test_body, spawn_record_only_server()).await
}

/// Spawn a server that records every received frame without replying.
async fn spawn_record_only_server() -> TestResult<(
    SocketAddr,
    tokio::task::JoinHandle<std::io::Result<Vec<Vec<u8>>>>,
)> {
    let (listener, addr) = bind_loopback().await?;
    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut framed = Framed::new(stream, LengthDelimitedCodec::new());
        let mut captured = Vec::new();
        while let Some(frame) = framed.next().await {
            captured.push(frame?.to_vec());
        }
        Ok(captured)
    });
    Ok((addr, handle))
}

/// Shared harness: start the server, connect, run the body, then reap.
async fn run_with_server<C, F, T, R, S>(configure: F, test_body: T, server: S) -> TestResult<R>
where
    C: Send + 'static,
    F: FnOnce(DefaultBuilder) -> WireframeClientBuilder<BincodeSerializer, (), C>,
    T: for<'a> FnOnce(
        &'a mut StatefulTestClient<C>,
    ) -> Pin<Box<dyn Future<Output = TestResult> + 'a>>,
    S: Future<Output = TestResult<(SocketAddr, tokio::task::JoinHandle<std::io::Result<R>>)>>,
{
    let (addr, server_task) = server.await?;

    let ((), server_result) = ServerTaskGuard::new(server_task)
        .run_and_join(async {
            let mut client = configure(WireframeClient::builder()).connect(addr).await?;
            let outcome = test_body(&mut client).await;
            drop(client);
            outcome
        })
        .await?;

    Ok(server_result?)
}

/// Lock a test log, recovering the data if a previous holder panicked.
pub(super) fn lock_log<T>(log: &Mutex<T>) -> MutexGuard<'_, T> {
    log.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Build an error handler that counts every invocation.
pub(super) fn counting_error_handler(
    counter: Arc<AtomicUsize>,
) -> impl for<'a> Fn(&'a ClientError) -> Ready<()> + Send + Sync + 'static {
    move |_error| {
        counter.fetch_add(1, Ordering::SeqCst);
        ready(())
    }
}

/// A future that resolves after `polls` pending polls.
///
/// Used to prove that a `ResponseStream` waits for the error hook and only
/// then yields the error.
pub(super) struct PendingThenReady {
    /// Number of polls that must still return `Pending`.
    remaining: usize,
}

impl PendingThenReady {
    /// Construct a future that stays pending for `polls` polls.
    pub(super) const fn new(polls: usize) -> Self { Self { remaining: polls } }
}

impl Future for PendingThenReady {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.remaining == 0 {
            return Poll::Ready(());
        }
        self.remaining -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
