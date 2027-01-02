//! Cancellation of the accept loop's back-off wait.
//!
//! The supervisor's drain deadline waits for the accept task, so a stop that
//! arrives during a retry delay must end the wait rather than let it expire.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use rstest::rstest;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{
    AcceptLoopOptions,
    BackoffConfig,
    PreambleHooks,
    SupervisorLifecycle,
    accept_loop,
    tests::setup_backoff_mock_listener,
};
use crate::{app::WireframeApp, close::ConnectionStop, server::test_util::factory};

/// A stop during a long back-off is not delayed by the remaining retry delay.
///
/// The retry delay is far longer than the bound below, so an implementation
/// that slept without observing the stop would fail the test.
#[rstest]
#[tokio::test]
async fn a_stop_during_backoff_ends_the_accept_loop(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let listener = Arc::new(setup_backoff_mock_listener(&calls, 1));
    let token = CancellationToken::new();
    let tracker = TaskTracker::new();
    let backoff = BackoffConfig {
        initial_delay: Duration::from_secs(60),
        max_delay: Duration::from_secs(60),
    };
    let app = Arc::new(factory().prepare().await.expect("prepare app"));

    tracker.spawn(accept_loop(
        listener,
        AcceptLoopOptions::<()> {
            service: app,
            preamble: PreambleHooks::default(),
            shutdown: token.clone(),
            connections: ConnectionStop::stopped_by(token.clone()),
            tracker: tracker.clone(),
            backoff,
            lifecycle: SupervisorLifecycle::new(),
        },
    ));

    // Wait until the accept attempt has failed, so the loop has entered (or is
    // about to enter) the back-off sleep.
    let deadline = Instant::now() + Duration::from_secs(5);
    while calls.lock().expect("lock").is_empty() {
        if Instant::now() >= deadline {
            return Err("the accept loop never attempted an accept".into());
        }
        sleep(Duration::from_millis(5)).await;
    }

    token.cancel();
    tracker.close();
    timeout(Duration::from_secs(2), tracker.wait())
        .await
        .map_err(|_| "a stop waited out the back-off delay")?;
    Ok(())
}
