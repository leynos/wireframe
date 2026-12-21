//! Guarded loopback peer that records the bytes a client writes.
//!
//! The sink owns its accept-and-read task from spawn, so a failed client
//! exchange still aborts and awaits the task instead of detaching it.

use std::{io, net::SocketAddr, time::Duration};

use tokio::{io::AsyncReadExt, net::TcpListener};
use wireframe::test_helpers::{JoinOutcome, ServerTaskGuard};
use wireframe_testing::{TestError, TestResult};

/// How long the sink task may take to finish after the client closes.
const SINK_BOUND: Duration = Duration::from_secs(2);

/// A guarded sink that accepts one connection and reads it to end-of-file.
pub(crate) struct ByteSink {
    addr: SocketAddr,
    guard: ServerTaskGuard<io::Result<Vec<u8>>>,
}

impl ByteSink {
    /// Bind a loopback listener and own the accepting task.
    pub(crate) async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let guard = ServerTaskGuard::new(tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            let mut received = Vec::new();
            stream.read_to_end(&mut received).await?;
            Ok(received)
        }));
        Ok(Self { addr, guard })
    }

    /// Run `body` against the sink, then join the sink and return both.
    ///
    /// A body error or panic aborts and awaits the sink before propagating;
    /// on success a stalled sink is aborted and awaited by the bounded join.
    pub(crate) async fn run_and_collect<R>(
        self,
        body: impl AsyncFnOnce(SocketAddr) -> TestResult<R>,
    ) -> TestResult<(R, Vec<u8>)> {
        let (value, outcome) = self
            .guard
            .run_and_join_within(SINK_BOUND, async { body(self.addr).await })
            .await?;
        let received = match outcome {
            JoinOutcome::Finished(Ok(bytes)) => bytes,
            JoinOutcome::Finished(Err(error)) => {
                return Err(TestError::Msg(format!("peer sink failed: {error}")));
            }
            JoinOutcome::Failed(error) => {
                return Err(TestError::Msg(format!("peer sink task failed: {error}")));
            }
            JoinOutcome::TimedOut => {
                return Err(TestError::Msg(format!(
                    "the peer sink did not finish within {SINK_BOUND:?}"
                )));
            }
        };
        Ok((value, received))
    }

    /// Run `body`, then abort and await the sink.
    ///
    /// A body error or panic takes precedence; a completed sink that reported
    /// an I/O failure after a clean body is surfaced.
    pub(crate) async fn run_and_abort<R>(
        self,
        body: impl AsyncFnOnce(SocketAddr) -> TestResult<R>,
    ) -> TestResult<R> {
        let (value, outcome) = self
            .guard
            .run_and_abort(async { body(self.addr).await })
            .await?;
        match outcome {
            Some(Err(error)) => Err(TestError::Msg(format!("peer sink failed: {error}"))),
            _ => Ok(value),
        }
    }
}
