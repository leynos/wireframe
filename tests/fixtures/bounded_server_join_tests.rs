//! BDD finite-server joins retain outputs and reap tasks before timeout errors.

use super::*;

/// Record that cancellation destroyed the task's established state.
struct Completion(Option<tokio::sync::oneshot::Sender<()>>);

impl Drop for Completion {
    fn drop(&mut self) {
        if let Some(completed) = self.0.take() {
            let _sent = completed.send(());
        }
    }
}

/// Establish a pending task before exposing its guarded handle to a join.
async fn pending_task<T: Send + 'static>()
-> (ServerTaskGuard<T>, tokio::sync::oneshot::Receiver<()>) {
    let (completed, completion) = tokio::sync::oneshot::channel();
    let (started, ready) = tokio::sync::oneshot::channel();
    let guard = ServerTaskGuard::new(tokio::spawn(async move {
        let _completion = Completion(Some(completed));
        let _sent = started.send(());
        std::future::pending::<T>().await
    }));
    ready.await.expect("server started");
    (guard, completion)
}

#[tokio::test(start_paused = true)]
async fn a_pending_fixture_task_is_reaped_before_timeout_returns() {
    let (guard, mut completion) = pending_task::<()>().await;
    let began = tokio::time::Instant::now();
    let error = join_task(guard)
        .await
        .expect_err("the pending task must time out");
    assert!(
        error
            .to_string()
            .contains("did not complete within timeout")
    );
    assert!(
        began.elapsed() >= STEP_TIMEOUT,
        "the natural join must get its bound"
    );
    completion
        .try_recv()
        .expect("task destruction must precede the timeout error");
}

#[tokio::test]
async fn a_fixture_join_preserves_its_inner_io_error() {
    let guard = ServerTaskGuard::new(tokio::spawn(async {
        Err::<(), _>(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "server I/O sentinel",
        ))
    }));
    let inner = join_task(guard).await.expect("the task completed normally");
    let error = inner.expect_err("the server I/O error must survive");
    assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
    assert_eq!(error.to_string(), "server I/O sentinel");
}

#[tokio::test]
async fn a_fixture_join_reports_a_task_panic() {
    let guard: ServerTaskGuard<()> = ServerTaskGuard::new(tokio::spawn(async {
        panic!("server panic sentinel");
    }));
    let error = join_task(guard)
        .await
        .expect_err("the panic must fail the join");
    assert!(error.to_string().contains("server panic sentinel"));
}

#[test]
fn the_bdd_fragmentation_receiver_reaps_before_its_step_reports_timeout() {
    use super::super::client_fragmentation_assembly::{
        RawServer,
        client_fragmentation_assembly_world,
    };

    let mut world = client_fragmentation_assembly_world().expect("fragmentation world");
    let runtime = world.runtime.as_ref().expect("world runtime");
    runtime.block_on(async {
        tokio::time::pause();
    });
    let (guard, mut completion) = runtime.block_on(pending_task::<io::Result<Vec<Vec<u8>>>>());
    world.server = Some(RawServer {
        addr: "127.0.0.1:0".parse().expect("loopback address"),
        handle: guard,
    });
    let (outcome, elapsed) = world
        .block_on(|scenario| {
            Box::pin(async move {
                let began = tokio::time::Instant::now();
                let result = scenario.collect_server_frames().await;
                (result, began.elapsed())
            })
        })
        .expect("the world runtime must be restored");
    let error = outcome.expect_err("the pending receiver must time out");
    assert!(
        error
            .to_string()
            .contains("did not complete within timeout")
    );
    assert!(
        elapsed >= STEP_TIMEOUT,
        "the step must preserve its natural-join grace"
    );
    completion
        .try_recv()
        .expect("the step must reap before returning its timeout error");
    assert!(
        world.runtime.is_some(),
        "the failed step must restore its runtime"
    );
}
