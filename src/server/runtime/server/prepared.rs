//! Prepared server state and the accept-loop supervisor run boundary.
//!
//! `PreparedServerRuntime` carries immutable application, callback, and
//! preamble strategy state from server startup into accepted connection tasks.
//! The accept-loop supervisor uses it to create those tasks and observe their
//! shutdown, keeping preparation separate from per-connection work.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use futures::Future;
use log::warn;
use tokio::{net::TcpListener, sync::oneshot};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument;

use super::super::{
    AcceptLoopOptions,
    PreambleHooks,
    SupervisorLifecycle,
    accept_loop,
    backoff::BackoffConfig,
    supervisor::await_supervisor_termination,
};
use crate::{
    app::{Envelope, Packet, PreparedApp},
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    metrics::{ServerStartupOutcome, record_server_startup_duration},
    preamble::Preamble,
    serializer::Serializer,
    server::{PreambleFailure, PreambleHandler, ServerError, preamble_strategy::PreambleStrategy},
};

/// State retained exclusively by the supervisor task after preparation.
pub(super) struct PreparedServerRuntime<
    T: Preamble,
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
> where
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
{
    /// Number of accept loops owned by this supervisor.
    pub(super) workers: usize,
    /// Handler run after a successfully decoded connection preamble.
    pub(super) on_preamble_success: Option<PreambleHandler<T>>,
    /// Handler run when a connection preamble cannot be decoded.
    pub(super) on_preamble_failure: Option<PreambleFailure>,
    /// Optional paired typed decoder and rejection handler.
    pub(super) preamble_strategy: Option<Arc<dyn PreambleStrategy<T>>>,
    /// Optional readiness notification sent after accept loops are spawned.
    pub(super) ready_tx: Option<oneshot::Sender<()>>,
    /// Listener shared with every accept loop; dropped once they hold clones.
    pub(super) listener: Arc<TcpListener>,
    /// Retry policy copied into each accept loop.
    pub(super) backoff_config: BackoffConfig,
    /// Optional deadline for decoding a connection preamble.
    pub(super) preamble_timeout: Option<Duration>,
    /// Application template shared by independent connection tasks.
    pub(super) app: Arc<PreparedApp<Ser, Ctx, E, Codec>>,
}

/// State whose ownership must survive a supervisor panic long enough to drain.
pub(super) struct SupervisorRuntime {
    /// Cancellation signal owned by the supervisor for workers and panic cleanup.
    pub(super) worker_shutdown_token: CancellationToken,
    /// Bounded cancellation reason shared with accept-loop observability.
    pub(super) lifecycle: SupervisorLifecycle,
    /// Every accept and connection task that must drain before publication.
    pub(super) tracker: TaskTracker,
}

impl SupervisorRuntime {
    /// Create one supervisor-owned cancellation and task-lifetime context.
    pub(super) fn new(worker_shutdown_token: CancellationToken) -> Self {
        Self {
            worker_shutdown_token,
            lifecycle: SupervisorLifecycle::new(),
            tracker: TaskTracker::new(),
        }
    }
}

impl<T, Ser, Ctx, E, Codec> PreparedServerRuntime<T, Ser, Ctx, E, Codec>
where
    T: Preamble,
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
{
    /// Spawn accept loops, await their stop condition, and drain tracked work.
    pub(super) async fn run_with_shutdown<S>(
        self,
        shutdown: S,
        supervisor: &SupervisorRuntime,
        startup_started: Instant,
    ) -> Result<(), ServerError>
    where
        S: Future<Output = ()>,
    {
        let preamble = PreambleHooks {
            on_success: self.on_preamble_success,
            on_failure: self.on_preamble_failure,
            strategy: self.preamble_strategy,
            timeout: self.preamble_timeout,
        };

        for _ in 0..self.workers {
            let worker_listener = Arc::clone(&self.listener);
            let worker_app = Arc::clone(&self.app);
            let preamble_hooks = preamble.clone();
            let token = supervisor.worker_shutdown_token.clone();
            let tracker_clone = supervisor.tracker.clone();
            let span = tracing::Span::current();
            supervisor.tracker.spawn(
                accept_loop(
                    worker_listener,
                    AcceptLoopOptions {
                        app: worker_app,
                        preamble: preamble_hooks,
                        shutdown: token,
                        tracker: tracker_clone,
                        backoff: self.backoff_config,
                        lifecycle: supervisor.lifecycle.clone(),
                    },
                )
                .instrument(span),
            );
        }

        drop(self.listener); // Every loop holds a clone; the socket dies with them.
        record_server_startup_duration(ServerStartupOutcome::Success, startup_started.elapsed());

        if let Some(tx) = self.ready_tx
            && tx.send(()).is_err()
        {
            warn!("Failed to send readiness signal: receiver dropped");
        }

        supervisor.tracker.close();
        await_supervisor_termination(
            shutdown,
            &supervisor.worker_shutdown_token,
            &supervisor.tracker,
            &supervisor.lifecycle,
        )
        .await;
        supervisor.tracker.wait().await;
        Ok(())
    }
}
