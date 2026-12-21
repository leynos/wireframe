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

/// Record completion after a deliberately slow cancellation destructor.
struct Completion(Arc<AtomicBool>);

impl Drop for Completion {
    fn drop(&mut self) {
        std::thread::sleep(Duration::from_millis(50));
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Start a task whose destructor makes the timeout path observable.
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancellation_timeout_still_observes_task_termination() {
    let (task, completed) = parked_call().await;
    let result = abort_unfinished_call(task, Duration::ZERO).await;
    assert!(result.is_err(), "slow destruction must exceed the bound");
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
