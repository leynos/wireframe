//! Timeout cleanup preserves consumed outcomes and reaps pending observers.

use super::*;

/// Signal that cancellation destroyed the pending observer's future.
struct Completion(Option<tokio::sync::oneshot::Sender<()>>);

impl Drop for Completion {
    fn drop(&mut self) {
        if let Some(completed) = self.0.take() {
            let _sent = completed.send(());
        }
    }
}

/// Start a pending observer and expose completion of its cancellation.
async fn pending_observer() -> (
    tokio::task::JoinHandle<Result<(), ServerError>>,
    tokio::sync::oneshot::Receiver<()>,
) {
    let (completed, completion) = tokio::sync::oneshot::channel();
    let (started, ready) = tokio::sync::oneshot::channel();
    let pending = tokio::spawn(async move {
        let _completion = Completion(Some(completed));
        let _sent = started.send(());
        std::future::pending::<Result<(), ServerError>>().await
    });
    ready.await.expect("observer started");
    (pending, completion)
}

/// Produce a known abnormal server result or a known observer panic.
async fn failing_observer(panics: bool) -> tokio::task::JoinHandle<Result<(), ServerError>> {
    let (started, ready) = tokio::sync::oneshot::channel();
    let failed = tokio::spawn(async move {
        let _sent = started.send(());
        assert!(!panics, "observer panic");
        Err(ServerError::AbnormalTermination {
            message: "abnormal sentinel".to_owned(),
            source: None,
        })
    });
    ready.await.expect("observer failure started");
    failed
}

#[tokio::test(start_paused = true)]
async fn timeout_reaps_only_the_unconsumed_observer() {
    let listener = wireframe_testing::unused_listener().expect("listener");
    let addr = listener.local_addr().expect("address");
    let (pending, mut completion) = pending_observer().await;
    let finished = tokio::spawn(async { Ok(()) });
    let result =
        await_observers_and_listener_release(vec![Some(finished), Some(pending)], addr).await;
    assert!(
        result.is_err(),
        "the pending observer must exceed the bound"
    );
    completion
        .try_recv()
        .expect("timeout must await pending observer cancellation");
    drop(listener);
}

#[tokio::test(start_paused = true)]
async fn listener_timeout_does_not_repoll_consumed_observers() {
    let listener = wireframe_testing::unused_listener().expect("listener");
    let addr = listener.local_addr().expect("address");
    let finished = tokio::spawn(async { Ok(()) });
    let result = await_observers_and_listener_release(vec![Some(finished)], addr).await;
    assert!(result.is_err(), "the held listener must exceed the bound");
    drop(listener);
}

#[tokio::test]
async fn completed_observer_failures_remain_visible() {
    let listener = wireframe_testing::unused_listener().expect("listener");
    let addr = listener.local_addr().expect("address");
    let failed = tokio::spawn(async { panic!("observer panic") });
    let result = await_observers_and_listener_release(vec![Some(failed)], addr).await;
    let error = result.expect_err("observer failures must fail the case");
    assert!(error.to_string().contains("drain observer 0 task failed"));
    drop(listener);
}

#[rstest::rstest]
#[case::server_failure(false, "abnormal sentinel")]
#[case::observer_panic(true, "observer panic")]
#[tokio::test(start_paused = true)]
async fn a_completed_failure_survives_another_observers_timeout(
    #[case] panics: bool,
    #[case] expected: &str,
) {
    let listener = wireframe_testing::unused_listener().expect("listener");
    let addr = listener.local_addr().expect("address");
    let failed = failing_observer(panics).await;
    let (pending, mut completion) = pending_observer().await;
    let result =
        await_observers_and_listener_release(vec![Some(failed), Some(pending)], addr).await;
    let message = result.expect_err("mixed observers must fail").to_string();
    assert!(
        message.contains("did not complete within one second"),
        "{message}"
    );
    assert!(message.contains(expected), "{message}");
    completion
        .try_recv()
        .expect("the pending observer must be reaped");
    drop(listener);
}

#[rstest::rstest]
#[case::server_failure(false, "abnormal sentinel")]
#[case::observer_panic(true, "observer panic")]
#[tokio::test]
async fn cleanup_records_an_unconsumed_abnormal_result(
    #[case] panics: bool,
    #[case] expected: &str,
) {
    let failed = failing_observer(panics).await;
    let mut tasks = vec![Some(failed)];
    let mut failures = vec![None];
    abort_observers(&mut tasks, &mut failures).await;
    assert!(
        tasks.iter().all(Option::is_none),
        "cleanup must consume the handle"
    );
    assert!(
        failures
            .first()
            .and_then(Option::as_deref)
            .is_some_and(|message| message.contains(expected))
    );
}
