//! Startup preparation and bounded startup observability.

use std::{sync::Arc, time::Instant};

use futures::Future;
use tokio::select;
use tracing::error;

use crate::{
    app::PrepareError,
    metrics::{
        ServerStartupFailureStage,
        ServerStartupOutcome,
        inc_server_startup_failure,
        record_server_startup_duration,
    },
    server::{AppFactory, ConnectionService, ServerApplication, ServerError},
};

/// Build and prepare an application unless shutdown wins the startup race.
pub(super) async fn prepare_application_or_shutdown<F, S>(
    factory: F,
    shutdown: S,
    startup_started: Instant,
) -> Result<Option<(Arc<dyn ConnectionService>, std::pin::Pin<Box<S>>)>, ServerError>
where
    F: AppFactory,
    S: Future<Output = ()> + Send,
{
    let app = build_application(&factory, startup_started)?;
    prepare_or_shutdown(app.prepare(), shutdown, startup_started).await
}

/// Await preparation unless shutdown completes first, recording its outcome.
pub(super) async fn prepare_or_shutdown<T, P, S>(
    preparation: P,
    shutdown: S,
    startup_started: Instant,
) -> Result<Option<(T, std::pin::Pin<Box<S>>)>, ServerError>
where
    P: Future<Output = Result<T, PrepareError>>,
    S: Future<Output = ()> + Send,
{
    let mut prepared_shutdown = Box::pin(shutdown);
    let startup_result = select! {
        () = &mut prepared_shutdown => {
            record_server_startup_duration(
                ServerStartupOutcome::Cancelled,
                startup_started.elapsed(),
            );
            Ok(None)
        },
        result = preparation => Ok(Some((record_preparation_result(result, startup_started)?, prepared_shutdown))),
    };
    startup_result
}

/// Build and prepare an application before starting a controlled server.
pub(super) async fn prepare_application<F>(
    factory: F,
    startup_started: Instant,
) -> Result<Arc<dyn ConnectionService>, ServerError>
where
    F: AppFactory,
{
    let app = build_application(&factory, startup_started)?;
    record_preparation_result(app.prepare().await, startup_started)
}

/// Build an application and record a bounded failure outcome when needed.
fn build_application<F>(factory: &F, startup_started: Instant) -> Result<F::App, ServerError>
where
    F: AppFactory,
{
    factory.build().map_err(|error| {
        record_startup_failure(ServerStartupFailureStage::FactoryBuild, &error);
        record_server_startup_duration(
            ServerStartupOutcome::FactoryBuild,
            startup_started.elapsed(),
        );
        ServerError::FactoryBuild(Box::new(error))
    })
}

/// Record the common typed error and duration for a preparation result.
fn record_preparation_result<T>(
    result: Result<T, PrepareError>,
    startup_started: Instant,
) -> Result<T, ServerError> {
    result.map_err(|error| {
        record_startup_failure(ServerStartupFailureStage::Preparation, &error);
        record_server_startup_duration(
            ServerStartupOutcome::Preparation,
            startup_started.elapsed(),
        );
        ServerError::Prepare(error)
    })
}

/// Emit bounded observability for a startup failure without accepting traffic.
fn record_startup_failure<E>(error_stage: ServerStartupFailureStage, _error: &E)
where
    E: std::error::Error,
{
    inc_server_startup_failure(error_stage);
    error!(
        event = "server_startup_failure",
        stage = error_stage.as_str(),
        error_type = std::any::type_name::<E>(),
        "server start-up failed before readiness"
    );
}
