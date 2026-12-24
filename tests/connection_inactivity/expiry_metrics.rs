//! The expiry counter, observed on connections that really expire.
//!
//! The counter is the aggregate signal that connections are going idle, so it
//! is asserted from a real expiry on a paused clock rather than by calling the
//! recording helper.

use std::sync::Arc;

use metrics::with_local_recorder;
use rstest::rstest;
use tokio::{io::AsyncWriteExt, time::sleep};
use wireframe::{
    app::{Envelope, Handler},
    inactivity::{InactivityConfig, InactivityDecision},
    metrics::INACTIVITY_EXPIRIES,
};
use wireframe_testing::{ObservabilityHandle, TestResult};

use crate::inactivity_support::{Connection, InactivityApp, PERIOD, ROUTE, ScriptedProtocol};

/// Run one connection whose protocol answers expiries with `decisions`.
///
/// The peer stays silent for three periods and then closes, which ends a
/// connection the script left open.
async fn run_to_close(decisions: &[InactivityDecision]) -> TestResult {
    let handler: Handler<Envelope> = Arc::new(|_env: &Envelope, _| Box::pin(async {}));
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD))
        .route(ROUTE, handler)?
        .with_protocol(ScriptedProtocol::new(decisions, None));
    let connection = Connection::start(app).await?;
    let ((), _teardowns) = connection
        .run(async |peer| {
            sleep(PERIOD * 3).await;
            peer.client.shutdown().await?;
            peer.read_until_closed().await?;
            Ok(())
        })
        .await?;
    Ok(())
}

/// Each case scripts the decisions for successive expiries and names the
/// samples the counter must then hold.
#[rstest]
#[case::close(&[InactivityDecision::Close], &[("close", 1)])]
#[case::rearm_then_close(
    &[InactivityDecision::Rearm, InactivityDecision::Close],
    &[("rearm", 1), ("close", 1)]
)]
#[case::disarm(&[InactivityDecision::Disarm], &[("disarm", 1)])]
fn an_expiry_is_counted_under_the_decision_taken(
    #[case] decisions: &[InactivityDecision],
    #[case] expected: &[(&str, u64)],
) -> TestResult {
    let mut observability = ObservabilityHandle::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()?;

    with_local_recorder(observability.recorder(), || {
        runtime.block_on(run_to_close(decisions))
    })?;

    observability.snapshot();
    for (decision, count) in expected {
        observability
            .assert_counter(INACTIVITY_EXPIRIES, [("decision", *decision)], *count)
            .map_err(|error| format!("expiry counter for {decision}: {error}"))?;
    }
    Ok(())
}
