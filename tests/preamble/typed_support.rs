//! Shared real-server lifecycle and typed preamble fixtures.

use std::{
    fmt::Debug,
    future::Future,
    net::SocketAddr,
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use futures::FutureExt;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::oneshot,
    time::{Duration, timeout},
};
use wireframe::{
    app::{Envelope, WireframeApp},
    codec::LengthDelimitedFrameCodec,
    preamble::{Preamble, PreambleDecodeStep, PreambleRejection},
    serializer::BincodeSerializer,
    server::{AppFactory, Bound, WireframeServer},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{TestError, TestResult, unused_listener, wait_for_server_readiness};

/// Consumer reasons selecting silence or one of two protocol replies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Reason {
    /// A peer speaking another protocol receives no reply.
    WrongMagic,
    /// A recognized but unsupported version receives `A`.
    UnsupportedVersion,
    /// A missing capability receives `B`.
    MissingCapability,
}

/// Both public server startup paths must preserve the paired strategy.
#[derive(Clone, Copy, Debug)]
pub(super) enum Startup {
    /// Return the awaitable shutdown control.
    Spawn,
    /// Let the caller own the foreground supervisor future.
    RunWithShutdown,
}

/// Upper bound for test observation, separate from configured read deadlines.
pub(super) const OBSERVE: Duration = Duration::from_secs(5);

/// A one-byte handshake with three rejections and a deliberately incomplete form.
pub(super) fn decode(bytes: &[u8]) -> PreambleDecodeStep<u8, Reason> {
    match bytes {
        [] | [4] => PreambleDecodeStep::NeedMore { additional: 1 },
        [0, ..] => PreambleDecodeStep::Reject(Reason::WrongMagic),
        [1, ..] => PreambleDecodeStep::Reject(Reason::UnsupportedVersion),
        [2, ..] => PreambleDecodeStep::Reject(Reason::MissingCapability),
        [value, ..] => PreambleDecodeStep::Complete {
            value: *value,
            consumed: 1,
        },
    }
}

/// Count actual application setup so rejected peers cannot silently dispatch.
pub(super) fn counted_app(counter: Arc<AtomicUsize>) -> TestResult<WireframeApp> {
    let app: WireframeApp = WireframeApp::default();
    Ok(app.on_connection_setup(move |_connection| {
        let observed = Arc::clone(&counter);
        async move {
            observed.fetch_add(1, Ordering::SeqCst);
        }
    })?)
}

/// Bind a private listener and run a test through the chosen startup path.
pub(super) async fn with_server<F, T, B, Fut>(
    server: WireframeServer<F, T>,
    startup: Startup,
    block: B,
) -> TestResult
where
    F: AppFactory<BincodeSerializer, (), Envelope, LengthDelimitedFrameCodec>,
    T: Preamble,
    B: FnOnce(SocketAddr) -> Fut,
    Fut: Future<Output = TestResult>,
{
    with_bound_server(
        server.bind_existing_listener(unused_listener()?)?,
        startup,
        block,
    )
    .await
}

/// Exercise an already-bound server, including registration after binding.
pub(super) async fn with_bound_server<F, T, B, Fut>(
    server: WireframeServer<F, T, Bound>,
    startup: Startup,
    block: B,
) -> TestResult
where
    F: AppFactory<BincodeSerializer, (), Envelope, LengthDelimitedFrameCodec>,
    T: Preamble,
    B: FnOnce(SocketAddr) -> Fut,
    Fut: Future<Output = TestResult>,
{
    let address = server
        .local_addr()
        .ok_or("bound server has no local address")?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let ready = server.ready_signal(ready_tx);
    match startup {
        Startup::Spawn => with_spawned_server(ready, address, ready_rx, block).await,
        Startup::RunWithShutdown => with_foreground_server(ready, address, ready_rx, block).await,
    }
}

/// Start through the shutdown control and drain after observing the client result.
async fn with_spawned_server<F, T, B, Fut>(
    server: WireframeServer<F, T, Bound>,
    address: SocketAddr,
    ready_rx: oneshot::Receiver<()>,
    block: B,
) -> TestResult
where
    F: AppFactory<BincodeSerializer, (), Envelope, LengthDelimitedFrameCodec>,
    T: Preamble,
    B: FnOnce(SocketAddr) -> Fut,
    Fut: Future<Output = TestResult>,
{
    let control = server.spawn().await?;
    let body = AssertUnwindSafe(async move {
        wait_for_server_readiness(ready_rx).await?;
        block(address).await
    })
    .catch_unwind()
    .await;
    control.stop();
    let drained = timeout(OBSERVE, control.drained()).await;
    match body {
        Ok(result) => {
            drained??;
            result
        }
        Err(payload) => {
            let _cleanup = drained;
            resume_unwind(payload)
        }
    }
}

/// Own the foreground supervisor until a stop signal and bounded join complete.
async fn with_foreground_server<F, T, B, Fut>(
    server: WireframeServer<F, T, Bound>,
    address: SocketAddr,
    ready_rx: oneshot::Receiver<()>,
    block: B,
) -> TestResult
where
    F: AppFactory<BincodeSerializer, (), Envelope, LengthDelimitedFrameCodec>,
    T: Preamble,
    B: FnOnce(SocketAddr) -> Fut,
    Fut: Future<Output = TestResult>,
{
    let (stop_tx, stop_rx) = oneshot::channel();
    let guard = ServerTaskGuard::new(tokio::spawn(server.run_with_shutdown(async move {
        let _stopped = stop_rx.await;
    })));
    let ((), outcome) = guard
        .run_and_join_within(OBSERVE, async move {
            wait_for_server_readiness(ready_rx).await?;
            let result = block(address).await;
            let _stopped = stop_tx.send(());
            result
        })
        .await?;
    match outcome {
        JoinOutcome::Finished(result) => result.map_err(TestError::from),
        JoinOutcome::Failed(error) => Err(error.into()),
        JoinOutcome::TimedOut => {
            Err(format!("foreground server did not stop within {OBSERVE:?}").into())
        }
    }
}

/// Send a preamble, half-close, and observe exactly the bytes before server close.
pub(super) async fn exchange(address: SocketAddr, bytes: &[u8]) -> TestResult<Vec<u8>> {
    let mut stream = TcpStream::connect(address).await?;
    stream.write_all(bytes).await?;
    stream.shutdown().await?;
    let mut reply = Vec::new();
    timeout(OBSERVE, stream.read_to_end(&mut reply)).await??;
    Ok(reply)
}

/// Report a failed behavioural invariant through the fallible test boundary.
pub(super) fn ensure(condition: bool, description: &str) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(description.to_owned().into())
    }
}

/// Preserve actual and expected diagnostics when a fallible test comparison fails.
pub(super) fn ensure_equal<A, B>(actual: &A, expected: &B, description: &str) -> TestResult
where
    A: Debug + PartialEq<B> + ?Sized,
    B: Debug + ?Sized,
{
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{description}: expected {expected:?}, got {actual:?}").into())
    }
}

/// Choose protocol replies from typed consumer reasons without string matching.
pub(super) fn rejection_reply(
    rejection: &PreambleRejection<Reason>,
) -> std::io::Result<&'static [u8]> {
    match rejection {
        PreambleRejection::Rejected(Reason::WrongMagic) => Ok(b""),
        PreambleRejection::Rejected(Reason::UnsupportedVersion) => Ok(b"A"),
        PreambleRejection::Rejected(Reason::MissingCapability) => Ok(b"B"),
        other => Err(std::io::Error::other(format!(
            "unexpected rejection: {other:?}"
        ))),
    }
}
