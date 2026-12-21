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

#[tokio::test(start_paused = true)]
async fn timeout_reaps_only_the_unconsumed_observer() {
    let listener = wireframe_testing::unused_listener().expect("listener");
    let addr = listener.local_addr().expect("address");
    let (completed, mut completion) = tokio::sync::oneshot::channel();
    let (started, ready) = tokio::sync::oneshot::channel();
    let pending = tokio::spawn(async move {
        let _completion = Completion(Some(completed));
        let _sent = started.send(());
        std::future::pending::<Result<(), ServerError>>().await
    });
    ready.await.expect("observer started");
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
