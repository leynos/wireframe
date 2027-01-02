//! Protocol-neutral connection lifecycle skeleton.
//!
//! Both the envelope path and the native adapter path share one lifecycle:
//! publish the connection, run setup under close, drain and stop preemption, arm the
//! finalizer, run a processing future under `catch_unwind`, release whatever
//! the driver still owns, finalize teardown at most once, and re-raise a
//! recovered panic. The driver differs only in what it does inside processing
//! and in how it releases outstanding work when processing stops.

use std::{any::Any, io, panic::AssertUnwindSafe, pin::Pin, sync::Arc};

use futures::{Future, FutureExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;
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
    /// Worker cancellation also interrupts setup on a plain server stop.
    pub(crate) shutdown: &'a CancellationToken,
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
    /// Setup ended without producing state, so no teardown is owed.
    Preempted(ClosePreemptionCause),
}

/// What can end a connection while its setup hook is still running.
pub(crate) struct SetupStops<'a> {
    /// Worker cancellation, independent of the accept loop stopping.
    pub(crate) shutdown: &'a CancellationToken,
    /// A drain ends setup only at its deadline.
    pub(crate) drain: &'a DrainSignal,
    /// This connection's close control, reachable from before setup starts.
    pub(crate) close: &'a CloseControl,
}

/// Await the optional setup hook, unless a drain, close or stop ends it first.
pub(crate) async fn await_setup<C>(
    setup: Option<&SetupHook<C>>,
    identity: ConnectionView<'static>,
    stops: SetupStops<'_>,
) -> SetupOutcome<C> {
    let Some(hook) = setup else {
        return SetupOutcome::Ready(None);
    };
    // A drain also cancels the worker at expiry. Prefer the specific cause
    // when both are ready, without delaying a plain stop.
    tokio::select! {
        biased;
        state = hook.run(identity) => SetupOutcome::Ready(Some(state)),
        () = stops.drain.expired() => SetupOutcome::Preempted(ClosePreemptionCause::ServerDrain),
        () = stops.close.preempted() => SetupOutcome::Preempted(ClosePreemptionCause::CloseRequest),
        () = stops.shutdown.cancelled() => SetupOutcome::Preempted(ClosePreemptionCause::ServerShutdown),
    }
}

/// Report a close, drain or stop that ended setup before it produced state.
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
        shutdown,
        drain,
        origin,
    } = context;
    let published = super::inbound_handler::publish_connection(push_queues, session_registry)?;
    let identity =
        ConnectionView::from_origin(&origin).with_connection_id(published.connection_id());
    let close = published.close_control();
    let mut finalizer = ConnectionFinalizer::not_set_up();
    let stops = SetupStops {
        shutdown,
        drain,
        close: &close,
    };
    let connection_id = identity.connection_id();
    let setup_state = match await_setup(setup, identity.clone(), stops).await {
        SetupOutcome::Ready(state) => state,
        SetupOutcome::Preempted(cause) => {
            report_setup_preemption(connection_id, cause);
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
    finalize_connection(driver, &mut finalizer, teardown, processing_outcome).await
}

/// Release the driver, finalize teardown, and resolve the connection's outcome.
///
/// Teardown always runs, even when the driver panicked while releasing its
/// work. The processing panic, when present, is the original failure that
/// triggered cleanup and is the one re-raised; otherwise a cleanup panic is
/// re-raised after teardown.
async fn finalize_connection<C, Fr, W, D>(
    driver: &mut D,
    finalizer: &mut ConnectionFinalizer<C>,
    teardown: Option<&ConnectionTeardown<C>>,
    processing_outcome: Result<io::Result<()>, PanicPayload>,
) -> io::Result<()>
where
    C: Send + 'static,
    Fr: FrameLike,
    W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    D: ConnectionDriver<C, Fr, W>,
{
    let outcome = classify_processing_outcome(&processing_outcome);
    let cause = match outcome {
        FinalizationOutcome::ProcessingPanic => AbandonCause::ProcessingPanicked,
        FinalizationOutcome::Clean | FinalizationOutcome::ReturnedError => driver.exit_cause(),
    };
    let finish_panic = finish_driver(driver, cause).await;
    let teardown_panic = AssertUnwindSafe(finalizer.finalize(teardown, outcome))
        .catch_unwind()
        .await
        .err();
    match (processing_outcome, finish_panic, teardown_panic) {
        (Ok(result), None, None) => result,
        (Err(payload), ..) | (_, Some(payload), _) | (_, _, Some(payload)) => {
            std::panic::resume_unwind(payload)
        }
    }
}

/// Run the driver's release step under a panic boundary.
///
/// The driver is adapter code, so a panic while abandoning its pending work
/// must neither skip teardown nor replace a processing panic. The panic payload
/// is returned for the caller to re-raise after finalization.
async fn finish_driver<C, Fr, W, D>(driver: &mut D, cause: AbandonCause) -> Option<PanicPayload>
where
    C: Send + 'static,
    Fr: FrameLike,
    W: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    D: ConnectionDriver<C, Fr, W>,
{
    let finished = AssertUnwindSafe(async move { driver.finish(cause) })
        .catch_unwind()
        .await;
    match finished {
        Ok(()) => None,
        Err(payload) => {
            error!(
                stage = "connection_lifecycle",
                operation = "finish",
                "connection driver panicked while releasing pending work; finalizing and \
                 re-raising"
            );
            Some(payload)
        }
    }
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
