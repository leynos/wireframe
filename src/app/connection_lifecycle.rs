//! Protocol-neutral connection lifecycle skeleton.
//!
//! Both the envelope path and the native adapter path share one lifecycle:
//! publish the connection, run setup under close and drain preemption, arm the
//! finalizer, run a processing future under `catch_unwind`, release whatever
//! the driver still owns, finalize teardown at most once, and re-raise a
//! recovered panic. The driver differs only in what it does inside processing
//! and in how it releases outstanding work when processing stops.

use std::{any::Any, io, panic::AssertUnwindSafe, pin::Pin, sync::Arc};

use futures::{Future, FutureExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tracing::{debug, error};

use super::{
    connection_runtime::finalizer::{ConnectionFinalizer, FinalizationOutcome},
    connection_view::{ConnectionView, LentState, StateLender},
    inbound_handler::PublishedConnection,
    lifecycle::{ConnectionTeardown, SetupHook, lend_state},
};
use crate::{
    adapter::AbandonCause,
    close::{CloseControl, DrainSignal},
    hooks::ConnectionOrigin,
    metrics::close::{ClosePreemptionCause, inc_close_preemption},
    push::{FrameLike, PushQueuesBuilder},
    session::{ConnectionId, SessionRegistry},
};

/// Panic payload recovered by [`futures::FutureExt::catch_unwind`].
pub(crate) type PanicPayload = Box<dyn Any + Send>;

/// Inputs shared by every connection lifecycle.
pub(crate) struct LifecycleContext<'a, C, Fr: FrameLike> {
    /// Optional setup hook producing the lent connection state.
    pub(crate) setup: Option<&'a SetupHook<C>>,
    /// Optional teardown hook consuming that state at most once.
    pub(crate) teardown: Option<&'a ConnectionTeardown<C>>,
    /// Push-queue template used to publish the connection.
    pub(crate) push_queues: &'a PushQueuesBuilder<Fr>,
    /// Session registry the connection publishes into.
    pub(crate) session_registry: &'a Arc<SessionRegistry<Fr>>,
    /// Server drain signal observed during setup.
    pub(crate) drain: &'a DrainSignal,
    /// Accept-side facts the server resolved.
    pub(crate) origin: ConnectionOrigin,
}

/// Inputs the lifecycle hands a [`ConnectionDriver`] for one connection.
pub(crate) struct ProcessInput<'a, W, Fr: FrameLike> {
    /// Accepted transport with any read bytes rewound.
    pub(crate) stream: W,
    /// Push-queue and registry publication for this connection.
    pub(crate) published: PublishedConnection<Fr>,
    /// Connection identity and view handed to handlers.
    pub(crate) identity: ConnectionView<'static>,
    /// Lent setup state borrowed for the processing future.
    pub(crate) state: Option<LentState<'a>>,
}

/// Processing side of the shared lifecycle.
///
/// The skeleton owns publication, setup, finalization and panic recovery; the
/// driver owns the processing future and any per-connection state retained
/// outside it.
pub(crate) trait ConnectionDriver<C, Fr, W>
where
    C: Send + 'static,
    Fr: FrameLike,
    W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    /// Build the processing future, borrowing the driver's retained state.
    fn process<'a>(
        &'a mut self,
        input: ProcessInput<'a, W, Fr>,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'a>>;

    /// Cause assigned to abandoned operations when processing ends without a
    /// panic. Defaults to [`AbandonCause::Closed`].
    fn exit_cause(&self) -> AbandonCause { AbandonCause::Closed }

    /// Release outstanding work after processing stops and before teardown.
    fn finish(&mut self, _cause: AbandonCause) {}
}

/// What setup produced before the connection's framed work began.
pub(crate) enum SetupOutcome<C> {
    /// Setup finished, or the connection registered no hook.
    Ready(Option<C>),
    /// The server drain's deadline passed before setup finished.
    Drained,
    /// A close of this connection preempted setup before it finished.
    Closed,
}

/// What can end a connection while its setup hook is still running.
pub(crate) struct SetupStops<'a> {
    /// Server drain; its deadline ends a setup that has not finished.
    pub(crate) drain: &'a DrainSignal,
    /// This connection's close control, reachable from before setup starts.
    pub(crate) close: &'a CloseControl,
}

/// Await the optional setup hook, unless a drain or a close ends it first.
pub(crate) async fn await_setup<C>(
    setup: Option<&SetupHook<C>>,
    identity: ConnectionView<'static>,
    stops: SetupStops<'_>,
) -> SetupOutcome<C> {
    let Some(hook) = setup else {
        return SetupOutcome::Ready(None);
    };
    tokio::select! {
        biased;
        state = hook.run(identity) => SetupOutcome::Ready(Some(state)),
        () = stops.drain.expired() => SetupOutcome::Drained,
        () = stops.close.preempted() => SetupOutcome::Closed,
    }
}

/// Report a close or drain that ended setup before it produced state.
pub(crate) fn report_setup_preemption(
    connection_id: Option<ConnectionId>,
    cause: ClosePreemptionCause,
) {
    inc_close_preemption(cause);
    debug!(
        stage = "setup",
        cause = cause.as_str(),
        connection_id = ?connection_id,
        "connection setup preempted before it produced state"
    );
}

/// Publish, set up, process and finalize one connection.
///
/// The lifecycle owns the finalizer and the processing boundary, so a panic,
/// an error, a close or an interrupt all pass through the same cleanup order:
/// the driver releases its retained work, teardown runs at most once, and a
/// recovered panic is re-raised for the spawner to count.
pub(crate) async fn run_connection_lifecycle<C, Fr, W, D>(
    stream: W,
    context: LifecycleContext<'_, C, Fr>,
    driver: &mut D,
) -> io::Result<()>
where
    C: Send + 'static,
    Fr: FrameLike,
    W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    D: ConnectionDriver<C, Fr, W>,
{
    let LifecycleContext {
        setup,
        teardown,
        push_queues,
        session_registry,
        drain,
        origin,
    } = context;
    let published = super::inbound_handler::publish_connection(push_queues, session_registry)?;
    let identity =
        ConnectionView::from_origin(&origin).with_connection_id(published.connection_id());
    let close = published.close_control();
    let mut finalizer = ConnectionFinalizer::not_set_up();
    let stops = SetupStops {
        drain,
        close: &close,
    };
    let connection_id = identity.connection_id();
    let setup_state = match await_setup(setup, identity.clone(), stops).await {
        SetupOutcome::Ready(state) => state,
        SetupOutcome::Closed => {
            report_setup_preemption(connection_id, ClosePreemptionCause::CloseRequest);
            return Ok(());
        }
        SetupOutcome::Drained => {
            report_setup_preemption(connection_id, ClosePreemptionCause::ServerDrain);
            return Ok(());
        }
    };
    let mut lender: Option<StateLender<C>> = None;
    if let (Some(state), Some(hook)) = (setup_state, setup) {
        finalizer.arm(state);
        lender = Some(hook.lender());
    }
    let processing_future = {
        let state = lend_state(lender, finalizer.armed_state());
        driver.process(ProcessInput {
            stream,
            published,
            identity,
            state,
        })
    };
    let processing_outcome = AssertUnwindSafe(processing_future).catch_unwind().await;
    let outcome = classify_processing_outcome(&processing_outcome);
    let cause = match outcome {
        FinalizationOutcome::ProcessingPanic => AbandonCause::ProcessingPanicked,
        FinalizationOutcome::Clean | FinalizationOutcome::ReturnedError => driver.exit_cause(),
    };
    driver.finish(cause);
    finalizer.finalize(teardown, outcome).await;
    resolve_processing_outcome(processing_outcome)
}

/// Classify a processing result and record a recovered panic.
fn classify_processing_outcome(
    processing: &Result<io::Result<()>, PanicPayload>,
) -> FinalizationOutcome {
    match processing {
        Ok(Ok(())) => FinalizationOutcome::Clean,
        Ok(Err(_)) => FinalizationOutcome::ReturnedError,
        Err(_) => {
            error!(
                stage = "connection_lifecycle",
                operation = "process",
                "connection processing panicked; finalizing before re-raise"
            );
            FinalizationOutcome::ProcessingPanic
        }
    }
}

/// Return the processing result, re-raising a recovered panic.
///
/// Finalization has already run by the time this is called, so the payload is
/// re-raised purely for supervision's existing logging and metric path.
pub(crate) fn resolve_processing_outcome(
    processing: Result<io::Result<()>, PanicPayload>,
) -> io::Result<()> {
    match processing {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}
