//! Shared fixtures for the client fragmentation and assembly TCP tests.

use std::{
    io,
    net::SocketAddr,
    panic::{AssertUnwindSafe, resume_unwind},
    sync::Arc,
    time::Duration,
};

use futures::{FutureExt, SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    client::WireframeClient,
    rewind_stream::RewindStream,
    serializer::BincodeSerializer,
    test_helpers::{JoinOutcome, ServerTaskGuard, TestAssembler},
};
use wireframe_testing::{CommonTestApp, CommonTestEnvelope, TestResult, echo_handler};

/// Bound for a finite raw server after its client body succeeds.
const RAW_JOIN_BOUND: Duration = Duration::from_secs(2);

/// Client type produced by the raw-server fixtures.
pub(crate) type AssemblingClient =
    WireframeClient<BincodeSerializer, RewindStream<tokio::net::TcpStream>>;

/// App factory that enables transport fragmentation on every connection.
pub(crate) fn fragmenting_factory(
    counter: &Arc<std::sync::atomic::AtomicUsize>,
) -> impl Fn() -> TestResult<CommonTestApp> + Send + Sync + Clone + 'static {
    let handler = echo_handler(counter);
    move || {
        let app = CommonTestApp::new()?;
        Ok(app.route(1, handler.clone())?.enable_fragmentation())
    }
}

/// What one scripted server connection returns to its test.
pub(crate) enum ServerOutcome {
    /// The server only wrote frames.
    Wrote,
    /// The server read every frame until the client disconnected.
    Received(Vec<Vec<u8>>),
}

/// A loopback server that writes prepared frames or captures received ones.
pub(crate) struct RawServer {
    /// Address the client connects to.
    pub(crate) addr: SocketAddr,
    handle: Option<ServerTaskGuard<io::Result<ServerOutcome>>>,
}

impl RawServer {
    /// Run `body`, then abort and await the server task.
    ///
    /// A writing server may still be holding the connection open, so the
    /// success path aborts and awaits it. A body error or panic also aborts
    /// and awaits it before propagating, keeping the body outcome.
    ///
    /// # Errors
    ///
    /// Returns `body`'s error, or a server panic observed during cleanup.
    ///
    /// # Panics
    ///
    /// Resumes the body's panic after the server has been reaped.
    pub(crate) async fn run_and_abort<R>(
        self,
        body: impl AsyncFnOnce(SocketAddr) -> TestResult<R>,
    ) -> TestResult<R> {
        let addr = self.addr;
        let mut this = self;
        let result = AssertUnwindSafe(async { body(addr).await })
            .catch_unwind()
            .await;
        let cleanup = this.abort().await;
        match result {
            Ok(Ok(value)) => {
                cleanup?;
                Ok(value)
            }
            Ok(Err(error)) => {
                let _cleanup = cleanup;
                Err(error)
            }
            Err(payload) => {
                let _cleanup = cleanup;
                resume_unwind(payload)
            }
        }
    }

    /// Run the client body and require a finite writer to finish successfully.
    ///
    /// Body errors and panics abort and reap the writer before propagating.
    /// A successful body gives the writer two seconds to finish naturally;
    /// expiry aborts and awaits the writer before reporting a timeout.
    ///
    /// # Errors
    ///
    /// Returns the body error or a writer I/O, join, timeout or outcome error.
    ///
    /// # Panics
    ///
    /// Resumes the body panic after the writer is reaped.
    pub(crate) async fn run_and_finish<R>(
        mut self,
        body: impl AsyncFnOnce(SocketAddr) -> TestResult<R>,
    ) -> TestResult<R> {
        let guard = self
            .handle
            .take()
            .ok_or("server handle already collected")?;
        let (value, outcome) = guard
            .run_and_join_within(RAW_JOIN_BOUND, async { body(self.addr).await })
            .await?;
        match outcome {
            JoinOutcome::Finished(Ok(ServerOutcome::Wrote)) => Ok(value),
            JoinOutcome::Finished(Ok(ServerOutcome::Received(_))) => {
                Err("the server was not writing".into())
            }
            JoinOutcome::Finished(Err(error)) => Err(error.into()),
            JoinOutcome::Failed(error) => Err(error.into()),
            JoinOutcome::TimedOut => {
                Err("finite writer did not finish within its join bound".into())
            }
        }
    }

    /// Run `body`, then join the server and return the frames it received.
    ///
    /// The body must drop its client before returning, so the receiving
    /// server observes end-of-input and finishes within the raw-server bound.
    /// A stalled receiver is aborted and awaited before reporting timeout.
    ///
    /// # Errors
    ///
    /// Returns `body`'s error, or a server panic, timeout or connection failure.
    ///
    /// # Panics
    ///
    /// Resumes the body's panic after the server has been reaped.
    pub(crate) async fn run_and_collect<R>(
        mut self,
        body: impl AsyncFnOnce(SocketAddr) -> TestResult<R>,
    ) -> TestResult<(R, Vec<Vec<u8>>)> {
        let result = AssertUnwindSafe(async { body(self.addr).await })
            .catch_unwind()
            .await;
        let guard = self
            .handle
            .take()
            .ok_or("server handle already collected")?;
        match result {
            Ok(Ok(value)) => match guard.join_within(RAW_JOIN_BOUND).await {
                JoinOutcome::Finished(Ok(ServerOutcome::Received(frames))) => Ok((value, frames)),
                JoinOutcome::Finished(Ok(ServerOutcome::Wrote)) => {
                    Err("the server was not receiving".into())
                }
                JoinOutcome::Finished(Err(error)) => Err(error.into()),
                JoinOutcome::Failed(error) => Err(error.into()),
                JoinOutcome::TimedOut => {
                    Err("receiver did not finish within its join bound".into())
                }
            },
            Ok(Err(error)) => {
                let _cleanup = guard.abort_and_join().await;
                Err(error)
            }
            Err(payload) => {
                let _cleanup = guard.abort_and_join().await;
                resume_unwind(payload)
            }
        }
    }

    /// Abort and await the server task, reporting panics and server errors.
    async fn abort(&mut self) -> TestResult {
        let Some(guard) = self.handle.take() else {
            return Ok(());
        };
        match guard.abort_and_join().await {
            Ok(Some(Err(error))) => Err(format!("server failed before abort: {error}").into()),
            Ok(_) => Ok(()),
            Err(error) => Err(format!("server task panicked before abort: {error}").into()),
        }
    }
}

/// Start a server that writes `frames` as length-delimited payloads.
///
/// When `hold_open` is set the server keeps the connection open after writing,
/// so a client waiting for a completing frame can exercise its assembly
/// deadline. Otherwise it closes once the frames are flushed.
pub(crate) async fn spawn_writer(frames: Vec<Vec<u8>>, hold_open: bool) -> TestResult<RawServer> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = ServerTaskGuard::new(tokio::spawn(async move {
        let (tcp, _peer) = listener.accept().await?;
        let mut transport = Framed::new(tcp, LengthDelimitedCodec::new());
        for frame in frames {
            // `SinkExt::send` flushes, so each frame is on the wire before the
            // next loop iteration.
            transport.send(bytes::Bytes::from(frame)).await?;
        }
        if hold_open {
            // Keep the connection open until the test drops this handle. A
            // pending future is cancelled immediately on abort, unlike a long
            // sleep that would delay the test's teardown.
            std::future::pending::<()>().await;
        }
        Ok(ServerOutcome::Wrote)
    }));
    Ok(RawServer {
        addr,
        handle: Some(handle),
    })
}

/// Start a server that reads every frame until the client disconnects.
///
/// The frames are returned by [`RawServer::run_and_collect`].
pub(crate) async fn spawn_receiver() -> TestResult<RawServer> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = ServerTaskGuard::new(tokio::spawn(async move {
        let (tcp, _peer) = listener.accept().await?;
        let mut transport = Framed::new(tcp, LengthDelimitedCodec::new());
        let mut received = Vec::new();
        while let Some(frame) = transport.next().await {
            received.push(frame?.to_vec());
        }
        Ok(ServerOutcome::Received(received))
    }));
    Ok(RawServer {
        addr,
        handle: Some(handle),
    })
}

/// Connect a client that assembles protocol-defined multi-frame messages.
pub(crate) async fn connect_with_assembler(addr: SocketAddr) -> TestResult<AssemblingClient> {
    Ok(WireframeClient::builder()
        .with_message_assembler(TestAssembler)
        .connect(addr)
        .await?)
}

/// Connect a client that assembles with an explicitly bounded configuration.
pub(crate) async fn connect_with_bounded_assembler(
    addr: SocketAddr,
    config: wireframe::fragment::FragmentationConfig,
) -> TestResult<AssemblingClient> {
    Ok(WireframeClient::builder()
        .fragmentation(Some(config))
        .with_message_assembler(TestAssembler)
        .connect(addr)
        .await?)
}

/// Serialize a test envelope for the default client framing.
pub(crate) fn envelope_frame(envelope: &CommonTestEnvelope) -> TestResult<Vec<u8>> {
    use wireframe::serializer::Serializer;

    Ok(BincodeSerializer.serialize(envelope)?)
}

#[cfg(test)]
#[path = "support_tests.rs"]
mod tests;
