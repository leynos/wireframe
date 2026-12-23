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

use futures::{Future, SinkExt, StreamExt};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe_testing::ServerMode;

use super::helpers::{bind_loopback, spawn_frame_server};
use crate::{
    client::{ClientError, WireframeClient, WireframeClientBuilder},
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
    test_helpers::ServerTaskGuard,
    testkit::TestResult,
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
    run_stateful_test(configure, test_body, spawn_frame_server(ServerMode::Echo)).await
}

/// A fixed reply the recording server can send for each received frame.
#[derive(Clone, Copy)]
enum RecordingReply {
    /// Write nothing back.
    None,
    /// Reply with bytes no test message type can decode.
    Undecodable,
}

impl RecordingReply {
    /// Bytes this reply writes, if any.
    const fn bytes(self) -> Option<&'static [u8]> {
        match self {
            Self::None => None,
            Self::Undecodable => Some(b"not a decodable envelope"),
        }
    }
}

/// Spawn a server that records every received frame, optionally replying.
async fn spawn_recording_server(
    reply: RecordingReply,
) -> TestResult<(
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
            if let Some(reply_bytes) = reply.bytes() {
                framed.send(bytes::Bytes::from_static(reply_bytes)).await?;
            }
        }
        Ok(captured)
    });
    Ok((addr, handle))
}

/// Spawn a server that records every received frame without replying.
pub(super) async fn spawn_record_only_server() -> TestResult<(
    SocketAddr,
    tokio::task::JoinHandle<std::io::Result<Vec<Vec<u8>>>>,
)> {
    spawn_recording_server(RecordingReply::None).await
}

/// Spawn a server that answers every request with bytes that cannot decode.
///
/// A test can prove the inbound hook chain runs before deserialization by
/// rejecting the reply: the caller must observe the hook rejection rather
/// than a decode error.
pub(super) async fn spawn_malformed_reply_server() -> TestResult<(
    SocketAddr,
    tokio::task::JoinHandle<std::io::Result<Vec<Vec<u8>>>>,
)> {
    spawn_recording_server(RecordingReply::Undecodable).await
}

/// Shared harness: start the server, connect, run the body, then reap.
pub(super) async fn run_stateful_test<C, F, T, R, S>(
    configure: F,
    test_body: T,
    server: S,
) -> TestResult<R>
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
