//! Regression coverage for supervisor termination and panic-aware cleanup.

use std::{future::pending, time::Duration};

use tokio::{sync::oneshot, time::Instant};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{SupervisorRuntime, await_supervisor_termination, run_with_panic_cleanup};
use crate::{close::DrainSignal, server::ServerError};

/// Build a supervisor context whose drain the test can request.
fn supervisor_with_drain() -> (SupervisorRuntime, DrainSignal) {
    let drain = DrainSignal::default();
    let supervisor = SupervisorRuntime::new(CancellationToken::new(), drain.clone());
    supervisor.tracker.close();
    (supervisor, drain)
}

#[tokio::test]
async fn a_stop_cancels_accept_loops_and_connections_together() {
    let (supervisor, _drain) = supervisor_with_drain();
    // One tracked task that only a stop can end keeps the tracker open.
    let worker_stop = supervisor.worker_shutdown_token.clone();
    supervisor
        .tracker
        .spawn(async move { worker_stop.cancelled().await });

    await_supervisor_termination(async {}, &supervisor).await;

    assert!(
        supervisor.worker_shutdown_token.is_cancelled(),
        "a stop cancels the connections' token"
    );
    assert!(
        supervisor.accept_shutdown_token.is_cancelled(),
        "the accept loops' token is a child, so a stop reaches them too"
    );
}

#[tokio::test(start_paused = true)]
async fn a_drain_stops_accepting_at_once_and_stops_connections_at_its_deadline() {
    const DEADLINE: Duration = Duration::from_secs(5);
    let (supervisor, drain) = supervisor_with_drain();
    // A connection that never finishes on its own holds the drain open.
    let worker_stop = supervisor.worker_shutdown_token.clone();
    supervisor
        .tracker
        .spawn(async move { worker_stop.cancelled().await });
    let accept_stop = supervisor.accept_shutdown_token.clone();
    let connection_stop = supervisor.worker_shutdown_token.clone();
    let started = Instant::now();
    drain.request(DEADLINE);

    let quiesced = tokio::spawn(async move {
        accept_stop.cancelled().await;
        (Instant::now(), connection_stop.is_cancelled())
    });
    await_supervisor_termination(pending(), &supervisor).await;

    let (quiesced_at, connections_stopped_early) =
        quiesced.await.expect("quiesce observer should not panic");
    assert_eq!(
        quiesced_at, started,
        "the accept loops stop as soon as the drain is requested"
    );
    assert!(
        !connections_stopped_early,
        "connections keep running while they drain"
    );
    assert_eq!(
        started.elapsed(),
        DEADLINE,
        "connections are stopped only when the drain deadline passes"
    );
    assert!(
        supervisor.worker_shutdown_token.is_cancelled(),
        "the deadline bounds whatever a connection could not finish"
    );
}

#[tokio::test(start_paused = true)]
async fn a_drain_ends_as_soon_as_every_tracked_task_has_finished() {
    const DEADLINE: Duration = Duration::from_secs(60);
    const WORK: Duration = Duration::from_secs(1);
    let (supervisor, drain) = supervisor_with_drain();
    supervisor.tracker.spawn(tokio::time::sleep(WORK));
    let started = Instant::now();
    drain.request(DEADLINE);

    await_supervisor_termination(pending(), &supervisor).await;

    assert_eq!(
        started.elapsed(),
        WORK,
        "a drain that completes early does not wait for its deadline"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_during_a_drain_ends_it_without_waiting_for_the_deadline() {
    const DEADLINE: Duration = Duration::from_secs(60);
    const STOP_AFTER: Duration = Duration::from_secs(2);
    let (supervisor, drain) = supervisor_with_drain();
    let worker_stop = supervisor.worker_shutdown_token.clone();
    supervisor
        .tracker
        .spawn(async move { worker_stop.cancelled().await });
    let started = Instant::now();
    drain.request(DEADLINE);

    await_supervisor_termination(tokio::time::sleep(STOP_AFTER), &supervisor).await;

    assert_eq!(
        started.elapsed(),
        STOP_AFTER,
        "an explicit stop ends the drain early"
    );
    assert!(
        supervisor.worker_shutdown_token.is_cancelled(),
        "the stop cancels the connections' token"
    );
}

async fn panicking_supervisor() -> Result<(), ServerError> {
    tokio::task::yield_now().await;
    panic!("supervisor cleanup test panic");
}

#[tokio::test]
async fn panic_cancels_and_drains_tracked_workers_before_resuming() {
    let token = CancellationToken::new();
    let tracker = TaskTracker::new();
    let (worker_done_tx, worker_done_rx) = oneshot::channel();
    let worker_token = token.clone();
    tracker.spawn(async move {
        worker_token.cancelled().await;
        let _worker_done_sent = worker_done_tx.send(());
    });

    let supervisor_token = token.clone();
    let supervisor = tokio::spawn(async move {
        run_with_panic_cleanup(panicking_supervisor(), &supervisor_token, &tracker).await
    });

    assert!(
        supervisor
            .await
            .expect_err("supervisor should panic")
            .is_panic(),
        "assertion failed: supervisor .await .expect_err(\"supervisor should panic\") .is_panic()"
    );
    worker_done_rx
        .await
        .expect("panic cleanup should drain the tracked worker");
    assert!(
        token.is_cancelled(),
        "assertion failed: token.is_cancelled()"
    );
}
