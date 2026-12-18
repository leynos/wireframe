//! Running-server ownership and terminal observation.

use std::time::Instant;

use futures::Future;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{
    startup::{prepare_application, prepare_application_or_shutdown},
    supervisor::{SupervisorCancellationDropGuard, SupervisorRuntime, run_with_panic_cleanup},
};
use crate::{
    app::{Envelope, Packet},
    close::DrainSignal,
    codec::FrameCodec,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    preamble::Preamble,
    serializer::Serializer,
    server::{AppFactory, Bound, ServerError, ServerShutdown, WireframeServer},
};

mod prepared;
use prepared::PreparedServerRuntime;

mod observer;

pub(super) use observer::observe_supervisor_termination;

impl<F, T, Ser, Ctx, E, Codec> WireframeServer<F, T, Bound, Ser, Ctx, E, Codec>
where
    F: AppFactory<Ser, Ctx, E, Codec>,
    T: Preamble,
    Ser: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync + 'static,
    Ctx: Send + 'static,
    E: Packet + 'static,
    Codec: FrameCodec,
    Envelope: DecodeWith<Ser> + EncodeWith<Ser>,
{
    /// Run the server until a shutdown signal is received.
    ///
    /// This preserves the original foreground lifecycle: the caller owns the
    /// supervisor future and Ctrl+C requests graceful shutdown.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    ///
    /// # #[tokio::main]
    /// # async fn main() -> Result<(), wireframe::server::ServerError> {
    /// let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///     .bind(([127, 0, 0, 1], 8080).into())?;
    /// server.run().await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns typed application factory or preparation errors before the
    /// server begins accepting connections.
    ///
    /// Attempting to run an unbound server fails to compile:
    ///
    /// ```compile_fail
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    /// fn main() {
    ///     let _ = WireframeServer::new(|| WireframeApp::default()).run();
    /// }
    /// ```
    pub async fn run(self) -> Result<(), ServerError> {
        self.run_with_shutdown(async {
            let _signal_result = tokio::signal::ctrl_c().await;
        })
        .await
    }

    /// Run the server until the supplied shutdown future resolves.
    ///
    /// Dropping this future still cancels the accept loops. Existing
    /// connection tasks retain their established graceful-drain behaviour.
    ///
    /// # Examples
    ///
    /// Bind an ephemeral listener; a oneshot signal shuts it down after drain:
    ///
    /// ```
    /// use tokio::sync::oneshot;
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///     let server = WireframeServer::new(|| -> WireframeApp { WireframeApp::default() })
    ///         .bind("127.0.0.1:0".parse()?)?;
    ///     let (shutdown_tx, shutdown_rx) = oneshot::channel();
    ///     let task = tokio::spawn(server.run_with_shutdown(async {
    ///         let _ = shutdown_rx.await;
    ///     }));
    ///     let _ = shutdown_tx.send(());
    ///     task.await??;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// Attempting to run an unbound server fails to compile:
    ///
    /// ```compile_fail
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    /// fn main() {
    ///     let _ = WireframeServer::new(|| WireframeApp::default()).run_with_shutdown(async {});
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns typed application factory or preparation errors before the
    /// server begins accepting connections.
    pub async fn run_with_shutdown<S>(self, shutdown: S) -> Result<(), ServerError>
    where
        S: Future<Output = ()> + Send,
    {
        let startup_started = Instant::now();
        let Self {
            factory,
            workers,
            on_preamble_success,
            on_preamble_failure,
            preamble_strategy,
            ready_tx,
            state: Bound { listener },
            backoff_config,
            preamble_timeout,
            ..
        } = self;
        let Some((app, prepared_shutdown)) =
            prepare_application_or_shutdown(factory, shutdown, startup_started).await?
        else {
            return Ok(());
        };
        let runtime = PreparedServerRuntime {
            workers,
            on_preamble_success,
            on_preamble_failure,
            preamble_strategy,
            ready_tx,
            listener,
            backoff_config,
            preamble_timeout,
            app,
        };
        // A foreground run has no drain control, so its signal is never requested.
        let supervisor = SupervisorRuntime::new(CancellationToken::new(), DrainSignal::default());
        // No worker exists until application preparation has succeeded.
        let _cancel_workers_on_drop = SupervisorCancellationDropGuard::new(
            supervisor.worker_shutdown_token.drop_guard_ref(),
            supervisor.lifecycle.clone(),
        );
        runtime
            .run_with_shutdown(prepared_shutdown, &supervisor, startup_started)
            .await
    }

    /// Prepare and start the server, returning its shutdown control.
    ///
    /// Startup failures are reported before a control handle exists. Once this
    /// method succeeds, [`ServerShutdown::drained`] reports either a clean
    /// drain or an abnormal supervisor termination.
    ///
    /// # Examples
    ///
    /// Bind to an ephemeral loopback port, start the server, and wait for a
    /// clean shutdown:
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
    /// An unbound server cannot be spawned:
    ///
    /// ```compile_fail
    /// use wireframe::{app::WireframeApp, server::WireframeServer};
    /// fn main() {
    ///     let _ = WireframeServer::new(|| WireframeApp::default()).spawn();
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns typed application factory or preparation errors before a
    /// running shutdown control is returned.
    pub async fn spawn(self) -> Result<ServerShutdown, ServerError> {
        let startup_started = Instant::now();
        let runtime = self.prepare_runtime(startup_started).await?;
        let stop_token = CancellationToken::new();
        let drain = DrainSignal::default();
        let (terminal_tx, terminal_rx) = watch::channel(None);
        let supervisor_context = SupervisorRuntime::new(CancellationToken::new(), drain.clone());
        let shutdown = stop_token.clone().cancelled_owned();
        let supervisor = tokio::spawn(async move {
            let run = runtime.run_with_shutdown(shutdown, &supervisor_context, startup_started);
            run_with_panic_cleanup(
                run,
                &supervisor_context.worker_shutdown_token,
                &supervisor_context.tracker,
            )
            .await
        });

        // The observer exclusively owns the supervisor handle until it sends
        // the terminal outcome shared by all `ServerShutdown` clones.
        drop(tokio::spawn(observe_supervisor_termination(
            supervisor,
            terminal_tx,
        )));

        Ok(ServerShutdown::new(stop_token, drain, terminal_rx))
    }

    /// Build and prepare the shared application before starting any worker.
    async fn prepare_runtime(
        self,
        startup_started: Instant,
    ) -> Result<PreparedServerRuntime<T, Ser, Ctx, E, Codec>, ServerError> {
        let Self {
            factory,
            workers,
            on_preamble_success,
            on_preamble_failure,
            preamble_strategy,
            ready_tx,
            state: Bound { listener },
            backoff_config,
            preamble_timeout,
            ..
        } = self;
        let app = prepare_application(factory, startup_started).await?;

        Ok(PreparedServerRuntime {
            workers,
            on_preamble_success,
            on_preamble_failure,
            preamble_strategy,
            ready_tx,
            listener,
            backoff_config,
            preamble_timeout,
            app,
        })
    }
}

#[cfg(test)]
#[path = "observation_tests.rs"]
mod observation_tests;
