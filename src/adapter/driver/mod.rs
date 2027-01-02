//! Serial native connection driver.
//!
//! One operation is in flight per connection: the loop reads frames, asks the
//! adapter what they mean, writes control output, dispatches requests to the
//! handler, and writes each completion's output before reading again. The
//! whole loop races against the connection's shutdown and drain signals.
//!
//! The driver shell owns the pending reply-context table and the adapter
//! state, outside the cancellable processing future. When processing ends for
//! any reason, the shell abandons every remaining operation before teardown.

mod read;
mod session;
mod shutdown;
mod write;

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::BytesMut;
use futures::Future;
use session::{LoopExit, Session};
use tokio::io::{AsyncRead, AsyncWrite, WriteHalf, split};
use tracing::{Instrument, warn};

use super::{
    AbandonCause,
    CloseMode,
    NativeAdapter,
    NativeFraming,
    NativeHandler,
    NativeLimits,
    NativeSessionError,
    pending::PendingOperations,
    ticket::GenerationSource,
};
use crate::{
    app::{
        ConnectionView,
        PublishedConnection,
        connection_lifecycle::{ConnectionDriver, ProcessInput},
    },
    close::ConnectionStop,
    metrics::native_sessions,
};

/// Marks the adapter state torn when a panic unwinds through an adapter call.
struct AdapterCallGuard<'a>(&'a AtomicBool);

impl<'a> AdapterCallGuard<'a> {
    /// Arm a guard for one adapter call.
    const fn new(torn: &'a AtomicBool) -> Self { Self(torn) }
}

impl Drop for AdapterCallGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.store(true, Ordering::Relaxed);
        }
    }
}

/// Borrowed shared resources bundled for a [`NativeDriver`].
pub(crate) struct NativeDriverParts<'a, A, Fr, H>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    /// Protocol adapter shared across connections.
    adapter: &'a Arc<A>,
    /// Framing factory shared across connections.
    framing: &'a Arc<Fr>,
    /// Application handler shared across connections.
    handler: &'a Arc<H>,
    /// Driver limits applied to the connection.
    limits: NativeLimits,
}

impl<'a, A, Fr, H> NativeDriverParts<'a, A, Fr, H>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    /// Bundle the prepared application parts for a connection driver.
    pub(crate) const fn new(
        adapter: &'a Arc<A>,
        framing: &'a Arc<Fr>,
        handler: &'a Arc<H>,
        limits: NativeLimits,
    ) -> Self {
        Self {
            adapter,
            framing,
            handler,
            limits,
        }
    }
}

/// Per-connection shell retained across the processing future.
pub(crate) struct NativeDriver<A, Fr, H>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    /// Protocol adapter shared across connections.
    adapter: Arc<A>,
    /// Framing factory shared across connections.
    framing: Arc<Fr>,
    /// Application handler shared across connections.
    handler: Arc<H>,
    /// Per-frame action limit.
    action_limit: usize,
    /// Pending-operation limit.
    pending_limit: usize,
    /// Grace granted to shut down the write half on a graceful close.
    close_grace: Duration,
    /// Stop and drain signals for this connection.
    stop: ConnectionStop,
    /// Pending reply-context table, created when processing begins.
    pending: Option<PendingOperations<A::ReplyContext>>,
    /// Adapter state, created when processing begins.
    state: Option<A::State>,
    /// Cause reported when processing ends without a panic.
    exit_cause: AbandonCause,
    /// Whether a panic unwound through an adapter call.
    torn: AtomicBool,
    /// Source of ledger generations for the pending table.
    generation_source: GenerationSource,
}

impl<A, Fr, H> NativeDriver<A, Fr, H>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    /// Build a driver shell from the prepared application parts.
    pub(crate) fn new(
        parts: &NativeDriverParts<'_, A, Fr, H>,
        stop: ConnectionStop,
        generation_source: GenerationSource,
    ) -> Self {
        let NativeDriverParts {
            adapter,
            framing,
            handler,
            limits,
        } = parts;
        Self {
            adapter: Arc::clone(adapter),
            framing: Arc::clone(framing),
            handler: Arc::clone(handler),
            action_limit: limits.max_actions_per_frame(),
            pending_limit: limits.max_pending_operations(),
            close_grace: limits.close_grace(),
            stop,
            pending: None,
            state: None,
            exit_cause: AbandonCause::Closed,
            torn: AtomicBool::new(false),
            generation_source,
        }
    }

    /// Drive one session to completion, then shut down the write half.
    async fn run_session<W>(
        &mut self,
        stream: W,
        published: PublishedConnection<()>,
        view: ConnectionView<'_>,
    ) -> io::Result<()>
    where
        W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let limits = self.framing.limits();
        let decoder = self.framing.decoder();
        let encoder = self.framing.encoder();
        let (reader, write_half) = split(stream);
        let (exit, mut writer) = {
            let Some(pending) = self.pending.as_mut() else {
                return Err(io::Error::other("native pending table was not initialized"));
            };
            let Some(state) = self.state.as_mut() else {
                return Err(io::Error::other("native adapter state was not initialized"));
            };
            let mut session: Session<'_, A, Fr, H, W> = Session {
                adapter: self.adapter.as_ref(),
                handler: self.handler.as_ref(),
                state,
                pending,
                view,
                reader,
                writer: write_half,
                decoder,
                encoder,
                limits,
                action_limit: self.action_limit,
                inbound_buf: BytesMut::new(),
                torn: &self.torn,
                _published: published,
            };
            let exit = tokio::select! {
                biased;
                () = self.stop.shutdown.cancelled() => Ok(LoopExit::Cancelled),
                _deadline = self.stop.drain.requested() => Ok(LoopExit::Cancelled),
                result = session.run_frames() => result,
            };
            let Session { writer, .. } = session;
            (exit, writer)
        };
        let cause = self.abandonment_cause(&exit);
        self.release_pending(cause);
        finish_transport(&mut writer, exit, self.close_grace).await
    }

    /// Choose the abandonment cause for a loop exit and record it.
    const fn abandonment_cause(
        &mut self,
        exit: &Result<LoopExit, NativeSessionError>,
    ) -> AbandonCause {
        if matches!(exit, Ok(LoopExit::Cancelled)) {
            self.exit_cause = AbandonCause::Cancelled;
            AbandonCause::Cancelled
        } else {
            AbandonCause::Closed
        }
    }
}

/// Shut the write half down for `exit` and convert session errors.
async fn finish_transport<W>(
    writer: &mut WriteHalf<W>,
    exit: Result<LoopExit, NativeSessionError>,
    grace: Duration,
) -> io::Result<()>
where
    W: AsyncWrite + Send + Unpin,
{
    match exit {
        Ok(LoopExit::EndOfStream | LoopExit::Close(CloseMode::Graceful) | LoopExit::Cancelled) => {
            shutdown::shutdown_write(writer, CloseMode::Graceful, grace).await;
            Ok(())
        }
        Ok(LoopExit::Close(CloseMode::Immediate)) => {
            shutdown::shutdown_write(writer, CloseMode::Immediate, grace).await;
            Ok(())
        }
        Err(error) => {
            record_session_termination(&error);
            shutdown::shutdown_write(writer, CloseMode::Graceful, grace).await;
            Err(io::Error::other(error))
        }
    }
}

/// Count and warn about a native session that ended on `error`.
///
/// Use bounded labels because source errors can contain peer input.
fn record_session_termination(error: &NativeSessionError) {
    let error_class = error.class();
    native_sessions::inc_native_session_termination(error_class);
    let (resource_kind, contract_error) = match error {
        NativeSessionError::ResourceExhausted { kind } => (Some(kind.label()), None),
        NativeSessionError::Contract(violation) => (None, Some(violation.label())),
        _ => (None, None),
    };
    #[cfg(feature = "metrics")]
    if let Some(detail) = resource_kind.or(contract_error) {
        native_sessions::refusal(error_class, detail);
    }
    warn!(
        error_class = error_class.label(),
        resource_kind, contract_error, "native connection terminated with a session error"
    );
}

/// Build and record the fail-closed error for an exhausted generation source.
///
/// The pending table is never created, so the adapter is not opened; the
/// shared lifecycle still tears the connection down after this error returns.
fn record_generation_exhaustion() -> io::Error {
    let error = NativeSessionError::ResourceExhausted {
        kind: super::ResourceKind::SessionGenerations,
    };
    record_session_termination(&error);
    io::Error::other(error)
}

impl<C, A, Fr, H, W> ConnectionDriver<C, (), W> for NativeDriver<A, Fr, H>
where
    C: Send + 'static,
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
    W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    fn process<'a>(
        &'a mut self,
        input: ProcessInput<'a, W, ()>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>> {
        let ProcessInput {
            stream,
            published,
            identity,
            state,
        } = input;
        let session = async move {
            let view = identity.with_lent_state(state);
            let Some(pending) = PendingOperations::new(self.pending_limit, self.generation_source)
            else {
                return Err(record_generation_exhaustion());
            };
            self.pending = Some(pending);
            {
                let _guard = AdapterCallGuard::new(&self.torn);
                self.state = Some(self.adapter.open(&view));
            }
            #[cfg(feature = "metrics")]
            native_sessions::accepted();
            self.run_session(stream, published, view).await
        };
        Box::pin(session.instrument(tracing::debug_span!("native.session")))
    }

    fn exit_cause(&self) -> AbandonCause { self.exit_cause }

    fn finish(&mut self, cause: AbandonCause) { self.release_pending(cause); }
}

impl<A, Fr, H> NativeDriver<A, Fr, H>
where
    A: NativeAdapter,
    Fr: NativeFraming<Inbound = A::Inbound, Outbound = A::Outbound>,
    H: NativeHandler<A>,
{
    /// Abandon every remaining pending operation and drop the adapter state.
    fn release_pending(&mut self, cause: AbandonCause) {
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        pending.close();
        let operations = pending.drain();
        if operations.is_empty() {
            self.state = None;
            return;
        }
        #[cfg(feature = "metrics")]
        native_sessions::settled(Some(cause), operations.len());
        if cause == AbandonCause::ProcessingPanicked && self.torn.load(Ordering::Relaxed) {
            report_torn_state(operations.len());
            drop(operations);
            self.state = None;
            return;
        }
        let Some(mut state) = self.state.take() else {
            return;
        };
        let mut remaining = operations.len();
        for operation in operations {
            remaining = remaining.saturating_sub(1);
            let abandoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _guard = AdapterCallGuard::new(&self.torn);
                self.adapter.abandon(&mut state, operation, cause);
            }));
            if let Err(payload) = abandoned {
                // The guard marked the state torn; make no further adapter
                // calls, drop whatever contexts remain with one event, and
                // propagate the panic so the lifecycle re-raises it after
                // teardown even when processing itself did not panic.
                report_torn_state(remaining);
                std::panic::resume_unwind(payload);
            }
        }
    }
}

/// Report that an adapter call panicked and `count` contexts were dropped.
fn report_torn_state(count: usize) {
    tracing::error!(
        count,
        "native adapter state is torn after a panic inside an adapter call; dropping pending \
         reply contexts"
    );
}
