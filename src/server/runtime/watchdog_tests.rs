//! Independently bounded tests for directly polled server run futures.

use super::*;
use crate::testkit::TestResult;

#[path = "../../../wireframe_testing/src/test_attempt.rs"]
mod test_attempt;

#[rstest]
#[test]
fn test_run_with_immediate_shutdown(
    factory: impl Fn() -> WireframeApp + Send + Sync + Clone + 'static,
    free_listener: std::io::Result<std::net::TcpListener>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    test_attempt::test_runtime::run(
        async move {
            let server = bind_server(factory, free_listener?)?;
            let shutdown_future = async { tokio::time::sleep(Duration::from_millis(10)).await };
            let attempt = test_attempt::Attempt::new(server.run_with_shutdown(shutdown_future));
            let (outcome, watchdog) = attempt.finish(Duration::from_secs(1), || {}).await;
            watchdog?;
            outcome?;
            Ok(())
        },
        Duration::from_secs(3),
    )?
}

#[rstest]
#[test]
fn test_multiple_worker_creation(
    free_listener: std::io::Result<std::net::TcpListener>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    test_attempt::test_runtime::run(
        async move {
            let call_count = Arc::new(AtomicUsize::new(0));
            let clone = call_count.clone();
            let factory = move || -> WireframeApp {
                clone.fetch_add(1, Ordering::SeqCst);
                WireframeApp::default()
            };
            let server = WireframeServer::new(factory)
                .workers(3)
                .bind_existing_listener(free_listener?)
                .expect("Failed to bind");
            let shutdown_future = async { tokio::time::sleep(Duration::from_millis(10)).await };
            let attempt = test_attempt::Attempt::new(server.run_with_shutdown(shutdown_future));
            let (outcome, watchdog) = attempt.finish(Duration::from_secs(1), || {}).await;
            watchdog?;
            outcome?;
            if call_count.load(Ordering::SeqCst) != 1 {
                return Err("the server factory must be called exactly once".into());
            }
            Ok(())
        },
        Duration::from_secs(3),
    )?
}
