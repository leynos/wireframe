//! Behavioural tests for the guard's success, error, panic, and drop paths.

use tokio::sync::oneshot;

use super::*;

/// Error type used by the guarded bodies in these tests.
type BodyError = Box<dyn std::error::Error + Send + Sync>;

/// Spawn a server that never finishes and report when its task is dropped.
///
/// Holding the sender inside the task keeps the channel open for exactly as
/// long as the task runs, so the receiver closes when the guard reaps it.
fn spawn_pending_server() -> (ServerTaskGuard<()>, oneshot::Receiver<()>) {
    let (sender, receiver) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let _keep_alive = sender;
        std::future::pending::<()>().await;
    });
    (ServerTaskGuard::new(handle), receiver)
}

/// Whether the task holding the channel's sender has been dropped.
fn is_reaped(receiver: &mut oneshot::Receiver<()>) -> bool {
    matches!(
        receiver.try_recv(),
        Err(oneshot::error::TryRecvError::Closed)
    )
}

/// Yield until an abort has taken effect and its task has been dropped.
///
/// `abort` only marks the task, so the scheduler needs a turn before the
/// task's future, and the sender it holds, are dropped.
async fn wait_until_reaped(receiver: &mut oneshot::Receiver<()>) {
    for _ in 0..64 {
        if is_reaped(receiver) {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// Assert that the guarded server task has finished and released its state.
fn assert_reaped(receiver: &mut oneshot::Receiver<()>, context: &str) {
    let outcome = receiver.try_recv();
    assert!(
        matches!(outcome, Err(oneshot::error::TryRecvError::Closed)),
        "{context}: the server task must be dropped once the guard reaps it, got {outcome:?}"
    );
}

/// Assert that a guarded run returned the body's error and reaped the server.
fn assert_body_error<T: std::fmt::Debug>(
    outcome: Result<T, std::io::Error>,
    receiver: &mut oneshot::Receiver<()>,
    context: &str,
) {
    let error = outcome.expect_err("a body error must be returned");
    assert_eq!(
        error.to_string(),
        "body failed",
        "the body error must survive"
    );
    assert_reaped(receiver, context);
}

/// Assert that a guarded run resumed the body's panic after reaping.
fn assert_body_panic_resumed<T: std::fmt::Debug>(
    outcome: Result<T, Box<dyn std::any::Any + Send>>,
    receiver: &mut oneshot::Receiver<()>,
    context: &str,
) {
    let payload = outcome.expect_err("a body panic must be resumed");
    assert_eq!(
        payload.downcast_ref::<&str>().copied(),
        Some("body panicked"),
        "the original panic payload must be resumed"
    );
    assert_reaped(receiver, context);
}

/// Assert that a bounded join reported a timeout and reaped the server.
fn assert_timed_out<T: std::fmt::Debug>(
    outcome: &JoinOutcome<T>,
    receiver: &mut oneshot::Receiver<()>,
    context: &str,
) {
    assert!(
        matches!(outcome, JoinOutcome::TimedOut),
        "a server that outlives the bound must report a timeout, got {outcome:?}"
    );
    assert_reaped(receiver, context);
}

#[tokio::test]
async fn run_and_join_returns_the_body_and_server_values() {
    let handle = tokio::spawn(async { 7_u32 });

    let (body_value, server_value) = ServerTaskGuard::new(handle)
        .run_and_join(async { Ok::<_, BodyError>(5_u32) })
        .await
        .expect("join a completed server");

    assert_eq!(body_value, 5, "the body value must be returned");
    assert_eq!(server_value, 7, "the server value must be returned");
}

#[tokio::test]
async fn run_and_join_returns_a_body_error_and_reaps_the_server() {
    let (guard, mut receiver) = spawn_pending_server();

    let outcome = guard
        .run_and_join(async { Err::<(), _>(std::io::Error::other("body failed")) })
        .await;

    assert_body_error(outcome, &mut receiver, "body error");
}

#[tokio::test]
async fn run_and_join_resumes_a_body_panic_after_reaping_the_server() {
    let (guard, mut receiver) = spawn_pending_server();

    let outcome =
        AssertUnwindSafe(guard.run_and_join::<(), BodyError, _>(async { panic!("body panicked") }))
            .catch_unwind()
            .await;

    assert_body_panic_resumed(outcome, &mut receiver, "body panic");
}

#[tokio::test]
async fn run_and_join_surfaces_a_server_panic_after_body_success() {
    // The panic is deliberate and the runtime reports it to stderr.
    let handle = tokio::spawn(async { panic!("server panicked") });

    let outcome = ServerTaskGuard::new(handle)
        .run_and_join(async { Ok::<_, BodyError>(()) })
        .await;

    assert!(
        outcome.is_err(),
        "a server panic must fail the runner instead of reporting success"
    );
}

#[tokio::test]
async fn run_and_abort_treats_cancellation_as_clean() {
    let (guard, mut receiver) = spawn_pending_server();

    let ((), server_value) = guard
        .run_and_abort(async { Ok::<_, BodyError>(()) })
        .await
        .expect("aborting a pending server is a clean outcome");

    assert!(server_value.is_none(), "an aborted server reports no value");
    assert_reaped(&mut receiver, "aborted server");
}

#[tokio::test]
async fn run_and_abort_surfaces_a_server_panic() {
    // An abort can pre-empt a task that has not run yet, in which case the
    // panic never happens and the outcome is a clean cancellation. Wait for
    // the task to start so the panic is guaranteed to precede the abort.
    // The panic is deliberate and the runtime reports it to stderr.
    let (started, has_started) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let _signalled = started.send(());
        panic!("server panicked");
    });
    has_started.await.expect("the server task must start");

    let outcome = ServerTaskGuard::new(handle)
        .run_and_abort(async { Ok::<_, BodyError>(()) })
        .await;

    assert!(
        outcome.is_err(),
        "a server panic must not be mistaken for a clean abort"
    );
}

#[tokio::test]
async fn join_within_returns_the_finished_value() {
    let handle = tokio::spawn(async { 7_u32 });

    let outcome = ServerTaskGuard::new(handle)
        .join_within(Duration::from_secs(1))
        .await;

    let JoinOutcome::Finished(value) = outcome else {
        panic!("a completed server must report its value, got {outcome:?}");
    };
    assert_eq!(value, 7, "the server value must be returned");
}

#[tokio::test]
async fn join_within_reports_a_panic_without_waiting_for_the_bound() {
    let handle = tokio::spawn(async { panic!("server panicked") });

    let outcome = ServerTaskGuard::new(handle)
        .join_within(Duration::from_secs(1))
        .await;

    assert!(
        matches!(outcome, JoinOutcome::Failed(_)),
        "a panicking server must fail the bounded join, got {outcome:?}"
    );
}

#[tokio::test]
async fn join_within_aborts_and_reaps_a_server_that_outlives_the_bound() {
    let (guard, mut receiver) = spawn_pending_server();

    let outcome = guard.join_within(Duration::from_millis(1)).await;
    assert_timed_out(&outcome, &mut receiver, "expired bound");
}

#[tokio::test]
async fn run_and_join_within_returns_body_and_finished_outcome() {
    let handle = tokio::spawn(async { 7_u32 });

    let (body_value, outcome) = ServerTaskGuard::new(handle)
        .run_and_join_within(Duration::from_secs(1), async { Ok::<_, BodyError>(5_u32) })
        .await
        .expect("a completed body must return its value");

    assert_eq!(body_value, 5, "the body value must be returned");
    let JoinOutcome::Finished(server_value) = outcome else {
        panic!("a completed server must report its value, got {outcome:?}");
    };
    assert_eq!(server_value, 7, "the server value must be returned");
}

#[tokio::test]
async fn run_and_join_within_reports_a_server_panic() {
    let handle = tokio::spawn(async { panic!("server panicked") });

    let ((), outcome) = ServerTaskGuard::new(handle)
        .run_and_join_within(Duration::from_secs(1), async { Ok::<_, BodyError>(()) })
        .await
        .expect("a clean body must return the server outcome");

    assert!(
        matches!(outcome, JoinOutcome::Failed(_)),
        "a panicking server must fail the bounded runner, got {outcome:?}"
    );
}

#[tokio::test]
async fn run_and_join_within_aborts_and_reaps_a_server_that_outlives_the_bound() {
    let (guard, mut receiver) = spawn_pending_server();

    let ((), outcome) = guard
        .run_and_join_within(Duration::from_millis(1), async { Ok::<_, BodyError>(()) })
        .await
        .expect("the body itself succeeded");

    assert_timed_out(&outcome, &mut receiver, "expired bound");
}

#[tokio::test]
async fn run_and_join_within_aborts_and_reaps_the_server_on_body_error() {
    let (guard, mut receiver) = spawn_pending_server();

    let outcome = guard
        .run_and_join_within(Duration::from_secs(1), async {
            Err::<(), _>(std::io::Error::other("body failed"))
        })
        .await;

    assert_body_error(outcome, &mut receiver, "body error");
}

#[tokio::test]
async fn run_and_join_within_resumes_a_body_panic_after_reaping_the_server() {
    let (guard, mut receiver) = spawn_pending_server();

    let outcome = AssertUnwindSafe(
        guard.run_and_join_within::<(), BodyError, _>(Duration::from_secs(1), async {
            panic!("body panicked")
        }),
    )
    .catch_unwind()
    .await;

    assert_body_panic_resumed(outcome, &mut receiver, "body panic");
}

#[tokio::test]
async fn abort_on_drop_stops_an_unreaped_server() {
    let (guard, mut receiver) = spawn_pending_server();

    drop(guard);
    wait_until_reaped(&mut receiver).await;

    assert_reaped(&mut receiver, "dropped guard");
}
