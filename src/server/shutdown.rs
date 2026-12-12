//! Cloneable control for stopping and observing a running server.

use std::{sync::Arc, time::Duration};

use static_assertions::assert_impl_all;
use tokio::sync::watch;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::ServerError;
use crate::{
    close::DrainSignal,
    metrics::close::{CloseRequestKind, inc_close_request},
};

/// Terminal state published after the server supervisor exits.
#[derive(Clone, Debug)]
pub(in crate::server) enum ServerTerminal {
    /// The supervisor closed and drained all tracked tasks.
    Clean,
    /// The supervisor task returned unexpectedly or panicked.
    Abnormal {
        /// Diagnostic captured from the supervisor failure.
        message: String,
        /// Original typed supervisor error, when one was returned.
        source: Option<Arc<ServerError>>,
    },
    /// Tokio cancelled the supervisor task before it completed.
    Cancelled,
}

/// Request shutdown and await terminal server lifecycle state.
///
/// Cloning this handle creates another control endpoint, not another server
/// owner. Every clone observes the same single terminal outcome.
/// Dropping the final clone requests shutdown; keep a clone alive while
/// awaiting [`Self::drained`] when the terminal outcome matters.
#[derive(Clone)]
pub struct ServerShutdown {
    /// Shared control and terminal observation state.
    inner: Arc<ServerShutdownInner>,
}

// Callers move it across tasks and share it by reference; test-support handles will wrap it.
assert_impl_all!(ServerShutdown: Send, Sync, Unpin);

/// State shared by cloneable shutdown controls.
struct ServerShutdownInner {
    /// Level-triggered request observed by the supervisor before it cancels workers.
    stop_requested: CancellationToken,
    /// Cancels the supervisor when the final shared control is dropped.
    _stop_guard: DropGuard,
    /// Drain request observed by the supervisor and by every connection.
    drain: DrainSignal,
    /// Terminal descriptor published by the join-handle observer.
    terminal: watch::Receiver<Option<ServerTerminal>>,
}

impl ServerShutdown {
    /// Assemble a handle from the supervisor's control and observation state.
    pub(in crate::server) fn new(
        stop_requested: CancellationToken,
        drain: DrainSignal,
        terminal: watch::Receiver<Option<ServerTerminal>>,
    ) -> Self {
        let stop_guard = stop_requested.clone().drop_guard();
        Self {
            inner: Arc::new(ServerShutdownInner {
                stop_requested,
                _stop_guard: stop_guard,
                drain,
                terminal,
            }),
        }
    }

    /// Request that every accept loop stop accepting new connections.
    ///
    /// This method is non-blocking and idempotent. Existing connection tasks
    /// continue to drain according to the server's normal graceful policy.
    ///
    /// # Examples
    ///
    /// `stop` requests a clean drain; `drained` waits until that outcome is
    /// published:
    ///
    /// ```
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///         .bind("127.0.0.1:0".parse()?)?;
    ///     let shutdown = server.spawn().await?;
    ///     shutdown.stop();
    ///     shutdown.drained().await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn stop(&self) { self.inner.stop_requested.cancel(); }

    /// Stop accepting connections, and give every connection up to `deadline`
    /// to write the output it has already accepted before it closes.
    ///
    /// This is a two-step stop. The accept loops stop at once. Each connection
    /// is then closed gracefully, as if
    /// [`CloseMode::Graceful`](crate::close::CloseMode::Graceful) had been
    /// requested for it with the same deadline: it stops reading, finishes
    /// the reply it is writing, writes the frames already queued on its push
    /// lanes, and closes. A frame pushed to an idle connection before this
    /// call is therefore written before that connection ends, which
    /// [`stop`](Self::stop) does not promise.
    ///
    /// The deadline bounds the whole drain. A peer that stops reading, or a
    /// handler that never returns, is abandoned when it passes, and the server
    /// then stops exactly as [`stop`](Self::stop) would. A connection still
    /// waiting in its setup callback at the deadline is dropped without
    /// teardown. A teardown callback is never cut short, so
    /// [`drained`](Self::drained) waits for one that is slow.
    ///
    /// Calling [`stop`](Self::stop) during the drain applies its rules at
    /// once: a write that would block is abandoned without waiting for the
    /// deadline. It does not preempt a handler, which keeps its connection
    /// until the drain deadline.
    ///
    /// This method is non-blocking and idempotent: the first deadline wins.
    /// Await [`drained`](Self::drained) to learn when the server has finished.
    ///
    /// The call that stores the deadline records one
    /// `wireframe_close_requests_total{mode="drain"}`; a repeat is the same
    /// close and is not counted again
    /// (`a_repeated_drain_request_is_counted_once`).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///         .bind("127.0.0.1:0".parse()?)?;
    ///     let shutdown = server.spawn().await?;
    ///     shutdown.stop_with_drain(Duration::from_secs(5));
    ///     shutdown.drained().await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn stop_with_drain(&self, deadline: Duration) {
        // Only the call that stores the deadline counts; a repeat against an
        // already-draining server is the same close.
        if self.inner.drain.request(deadline) {
            inc_close_request(CloseRequestKind::Drain);
        }
    }

    /// Wait for the server supervisor's terminal outcome.
    ///
    /// A successful result guarantees that every accept loop has exited, the
    /// listener is released, and the supervisor has drained its task tracker.
    /// An abnormal termination is returned with its captured diagnostic, but
    /// does not by itself prove that the drain completed.
    ///
    /// # Examples
    ///
    /// After requesting shutdown, awaiting this method returns `Ok(())` once
    /// the clean drain has completed:
    ///
    /// ```
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///         .bind("127.0.0.1:0".parse()?)?;
    ///     let shutdown = server.spawn().await?;
    ///     shutdown.stop();
    ///     shutdown.drained().await?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ServerError::AbnormalTermination`] when the supervisor task
    /// fails, is cancelled, or its observer ends without a terminal outcome.
    pub async fn drained(&self) -> Result<(), ServerError> {
        let mut terminal = self.inner.terminal.clone();

        loop {
            if let Some(outcome) = terminal.borrow_and_update().clone() {
                return terminal_result(outcome);
            }

            terminal
                .changed()
                .await
                .map_err(|_| ServerError::AbnormalTermination {
                    message: "server shutdown observer ended without a terminal outcome".to_owned(),
                    source: None,
                })?;
        }
    }

    /// Clone the terminal descriptor without retaining this control.
    ///
    /// Test-only. The returned receiver shares only the terminal watch channel,
    /// not the shared control state, so dropping the final `ServerShutdown`
    /// still requests shutdown while a test observes the published outcome.
    #[cfg(test)]
    pub(in crate::server) fn terminal_receiver(&self) -> watch::Receiver<Option<ServerTerminal>> {
        self.inner.terminal.clone()
    }
}

/// Translate a shared terminal descriptor into the public result type.
fn terminal_result(terminal: ServerTerminal) -> Result<(), ServerError> {
    match terminal {
        ServerTerminal::Clean => Ok(()),
        ServerTerminal::Abnormal { message, source } => {
            Err(ServerError::AbnormalTermination { message, source })
        }
        ServerTerminal::Cancelled => Err(ServerError::AbnormalTermination {
            message: "server supervisor task was cancelled before a clean shutdown".to_owned(),
            source: None,
        }),
    }
}
