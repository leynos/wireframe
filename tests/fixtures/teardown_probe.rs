//! Shared probe for scenario-teardown ordering tests.
//!
//! A teardown that awaits an abort and one that merely requests it both stop
//! the task eventually, so a closed channel cannot tell them apart. Making the
//! cancellation take measurable time and timing the teardown can: only the
//! awaited form blocks for it.

use std::time::{Duration, Instant};

use tokio::task::JoinHandle;

/// Cancellation delay long enough to distinguish the two teardown forms.
pub(crate) const CANCELLATION_DELAY: Duration = Duration::from_millis(250);

/// Sleep while dropped, so cancelling this task takes [`CANCELLATION_DELAY`].
struct SlowCancel(Option<std::sync::mpsc::Sender<()>>);

impl Drop for SlowCancel {
    fn drop(&mut self) {
        std::thread::sleep(CANCELLATION_DELAY);
        if let Some(completed) = self.0.take() {
            let _sent = completed.send(());
        }
    }
}

/// Spawn a parked task returning `value` whose cancellation takes measurable
/// time.
///
/// This mirrors [`spawn_slow_cancel_task`] for a guard whose task output type is
/// not `()`. The task reports that it has started before parking, so the abort
/// can only land on an established future, and it retains `value` until
/// cancellation drops it. The returned runtime must outlive the teardown under
/// test.
pub(crate) fn spawn_slow_cancel_task_for<T: Send + 'static>(
    runtime: &tokio::runtime::Handle,
    value: T,
) -> JoinHandle<T> {
    spawn_cancel_probe(runtime, value, None)
}

/// Spawn a cancellation probe with an observable destructor-completion signal.
pub(crate) fn spawn_observed_cancel_task_for<T: Send + 'static>(
    runtime: &tokio::runtime::Handle,
    value: T,
) -> (JoinHandle<T>, std::sync::mpsc::Receiver<()>) {
    let (completed, completion) = std::sync::mpsc::channel();
    (
        spawn_cancel_probe(runtime, value, Some(completed)),
        completion,
    )
}

/// Start the probe before exposing its handle to the teardown under test.
fn spawn_cancel_probe<T: Send + 'static>(
    runtime: &tokio::runtime::Handle,
    value: T,
    completed: Option<std::sync::mpsc::Sender<()>>,
) -> JoinHandle<T> {
    let (started, has_started) = tokio::sync::oneshot::channel();
    let handle = runtime.spawn(async move {
        let _slow_cancel = SlowCancel(completed);
        let _value = value;
        let _signalled = started.send(());
        std::future::pending::<T>().await
    });
    has_started
        .blocking_recv()
        .expect("the probe task must start before teardown");
    handle
}

/// Spawn a parked task on `runtime` whose cancellation takes measurable time.
///
/// The task reports that it has started before parking, so the abort can only
/// land on a task whose future is already established and whose cancellation
/// therefore has to drop it. The returned runtime must outlive the teardown
/// under test.
pub(crate) fn spawn_slow_cancel_task(runtime: &tokio::runtime::Handle) -> JoinHandle<()> {
    spawn_slow_cancel_task_for(runtime, ())
}

/// Spawn a task on `runtime` that panics once it has started.
///
/// The start is awaited, so a later abort cannot pre-empt the panic and turn
/// it into a clean cancellation.
pub(crate) fn spawn_panicking_task(runtime: &tokio::runtime::Handle) -> JoinHandle<()> {
    let (started, has_started) = tokio::sync::oneshot::channel();
    let handle = runtime.spawn(async move {
        let _signalled = started.send(());
        panic!("fixture server panicked");
    });
    has_started
        .blocking_recv()
        .expect("the fixture server task must start before it is reaped");
    handle
}

/// Wait, with a fixed deadline, for the live-task count to reach `expected`.
///
/// A replacement is awaited, so the count should already be right when this is
/// called; the poll only tolerates a scheduler that has not yet published the
/// new task. The deadline keeps the wait bounded, and the caller asserts the
/// returned value so a timeout is reported as a failure rather than a wait.
pub(crate) fn wait_for_alive_tasks(runtime: &tokio::runtime::Handle, expected: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let alive = runtime.metrics().num_alive_tasks();
        if alive == expected || Instant::now() >= deadline {
            return alive;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Assert that a teardown blocked for the probe task's cancellation.
///
/// A teardown that only requests the abort returns without waiting, so its
/// elapsed time stays well under the cancellation delay.
pub(crate) fn assert_waited_for_cancellation(elapsed: Duration) {
    assert!(
        elapsed >= CANCELLATION_DELAY.saturating_sub(Duration::from_millis(50)),
        "teardown must await the abort, not just request it (took {elapsed:?})"
    );
}

/// Time `teardown` and assert that it waited for the cancelled probe task.
pub(crate) fn assert_teardown_awaits(teardown: impl FnOnce()) {
    let started = Instant::now();
    teardown();
    assert_waited_for_cancellation(started.elapsed());
}
