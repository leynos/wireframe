//! Regression coverage for pooled-call cleanup across readiness and timeout.

use std::{
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures::FutureExt;
use rstest::rstest;

use super::{abort_unfinished_call, cancel_call_after};

/// Record that cancellation destroyed the task's owned state.
struct Completion(Arc<AtomicBool>);

impl Drop for Completion {
    fn drop(&mut self) { self.0.store(true, Ordering::SeqCst); }
}

/// Start a task whose destructor makes cancellation completion observable.
async fn parked_call() -> (tokio::task::JoinHandle<()>, Arc<AtomicBool>) {
    let completed = Arc::new(AtomicBool::new(false));
    let probe = Completion(Arc::clone(&completed));
    let (started, ready) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let _probe = probe;
        let _sent = started.send(());
        std::future::pending::<()>().await;
    });
    ready.await.expect("call started");
    (task, completed)
}

/// Hold destruction until the test has observed the expired timeout.
struct GatedCompletion {
    entered: Option<tokio::sync::oneshot::Sender<()>>,
    release: std::sync::mpsc::Receiver<()>,
    completed: Arc<AtomicBool>,
}

impl Drop for GatedCompletion {
    fn drop(&mut self) {
        if let Some(entered) = self.entered.take() {
            let _sent = entered.send(());
        }
        let _released = self.release.recv_timeout(Duration::from_secs(2));
        self.completed.store(true, Ordering::SeqCst);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_timeout_still_observes_task_termination() {
    let completed = Arc::new(AtomicBool::new(false));
    let (entered, destruction_started) = tokio::sync::oneshot::channel();
    let (release, destruction_release) = std::sync::mpsc::channel();
    let probe = GatedCompletion {
        entered: Some(entered),
        release: destruction_release,
        completed: Arc::clone(&completed),
    };
    let (started, ready) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let _probe = probe;
        let _sent = started.send(());
        std::future::pending::<()>().await;
    });
    ready.await.expect("call started");
    let mut cancellation = std::pin::pin!(abort_unfinished_call(task, Duration::ZERO));
    let mut early = match futures::poll!(cancellation.as_mut()) {
        std::task::Poll::Ready(outcome) => Some(outcome),
        std::task::Poll::Pending => None,
    };
    tokio::time::timeout(Duration::from_secs(2), destruction_started)
        .await
        .expect("destructor must start within its bound")
        .expect("cancellation entered its destructor");
    // The timer is due, and the destructor gate prevents inner-first polling
    // from observing a completed handle before the timeout is established.
    tokio::time::sleep_until(tokio::time::Instant::now()).await;
    if early.is_none()
        && let std::task::Poll::Ready(outcome) = futures::poll!(cancellation.as_mut())
    {
        early = Some(outcome);
    }
    let waited = early.is_none();
    let _released = release.send(());
    let result = match early {
        Some(outcome) => outcome,
        None => cancellation.await,
    };
    assert!(
        waited,
        "an expired timeout must still await gated destruction"
    );
    assert!(
        result.is_err(),
        "the timeout must expire before destruction is released"
    );
    assert!(completed.load(Ordering::SeqCst), "timeout must still reap");
}

#[rstest]
#[case(0)]
#[case(1)]
#[case(2)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readiness_outcomes_reap_the_call(#[case] outcome: u8) {
    let (task, completed) = parked_call().await;
    let result = AssertUnwindSafe(cancel_call_after(task, Duration::from_secs(2), async {
        match outcome {
            0 => Ok(()),
            1 => Err("readiness failed".into()),
            _ => panic!("readiness panicked"),
        }
    }))
    .catch_unwind()
    .await;
    match outcome {
        0 => assert!(result.expect("no panic").is_ok()),
        1 => assert!(result.expect("no panic").is_err()),
        _ => assert!(result.is_err()),
    }
    assert!(completed.load(Ordering::SeqCst), "readiness must reap");
}
