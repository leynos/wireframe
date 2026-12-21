//! Regression coverage for BDD world runtime restoration across panics.

use std::{
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::Pin,
};

use wireframe::test_helpers::ServerTaskGuard;
use wireframe_testing::TestResult;

use super::{
    client_fragmentation_assembly::{RawServer, client_fragmentation_assembly_world},
    client_send_streaming::client_send_streaming_world,
    client_streaming::client_streaming_world,
    teardown_probe::spawn_observed_cancel_task_for,
};

/// Build a probe future that panics when `should_panic` is true.
fn runtime_probe(should_panic: bool, message: &'static str) -> Pin<Box<dyn Future<Output = u8>>> {
    Box::pin(async move {
        assert!(!should_panic, "{message}");
        7_u8
    })
}

/// Build a scenario future that always panics with `message`.
fn panicking_scenario(message: &'static str) -> Pin<Box<dyn Future<Output = ()>>> {
    Box::pin(async move {
        panic!("{message}");
    })
}

/// Assert that a world's `block_on` restores its runtime before resuming a
/// panic, so the world remains usable afterwards.
fn assert_runtime_restored<W>(
    mut world: W,
    mut block_on: impl FnMut(&mut W, bool) -> TestResult<u8>,
) {
    let panic = catch_unwind(AssertUnwindSafe(|| {
        let _outcome = block_on(&mut world, true);
    }));
    assert!(panic.is_err(), "the scenario body must panic");
    let value = block_on(&mut world, false).expect("the runtime must be restored");
    assert_eq!(value, 7, "the restored runtime must run futures again");
}

/// Assert that a world letting a panic unwind awaits its server abort before
/// returning control to the outer panic catcher.
fn assert_unwind_teardown_awaits_abort(
    probe_runtime: &tokio::runtime::Runtime,
    scenario: impl FnOnce(&tokio::runtime::Handle, &mut Option<std::sync::mpsc::Receiver<()>>),
) {
    let mut completion = None;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        scenario(probe_runtime.handle(), &mut completion);
    }));
    assert!(panic.is_err(), "the world scenario must panic");
    completion
        .expect("probe installed")
        .try_recv()
        .expect("task destruction must complete before the panic catcher returns");
}

#[test]
fn bdd_worlds_restore_their_runtime_before_resuming_a_panic() {
    let send = client_send_streaming_world().expect("send-streaming world");
    assert_runtime_restored(send, |world, should_panic| {
        world.block_on(|_| runtime_probe(should_panic, "send-streaming scenario panic"))
    });

    assert_runtime_restored(client_streaming_world(), |world, should_panic| {
        world.block_on(|_| runtime_probe(should_panic, "streaming scenario panic"))
    });

    let fragmentation = client_fragmentation_assembly_world().expect("client fragmentation world");
    assert_runtime_restored(fragmentation, |world, should_panic| {
        world.block_on(|_| runtime_probe(should_panic, "client fragmentation scenario panic"))
    });
}

#[test]
fn bdd_worlds_await_server_cleanup_when_dropped_during_unwinding() {
    let send_probe_runtime = tokio::runtime::Runtime::new().expect("probe runtime");
    assert_unwind_teardown_awaits_abort(&send_probe_runtime, |handle, completion| {
        let mut world = client_send_streaming_world().expect("send-streaming world");
        let (task, signal) = spawn_observed_cancel_task_for(handle, Ok(Vec::new()));
        *completion = Some(signal);
        world.server = Some(ServerTaskGuard::new(task));
        let _outcome = world.block_on(|_| panicking_scenario("send-streaming scenario panic"));
    });
    drop(send_probe_runtime);

    let streaming_probe_runtime = tokio::runtime::Runtime::new().expect("probe runtime");
    assert_unwind_teardown_awaits_abort(&streaming_probe_runtime, |handle, completion| {
        let mut world = client_streaming_world();
        let (task, signal) = spawn_observed_cancel_task_for(handle, ());
        *completion = Some(signal);
        world.server = Some(ServerTaskGuard::new(task));
        let _outcome = world.block_on(|_| panicking_scenario("streaming scenario panic"));
    });
    drop(streaming_probe_runtime);

    let fragmentation_probe_runtime = tokio::runtime::Runtime::new().expect("probe runtime");
    assert_unwind_teardown_awaits_abort(&fragmentation_probe_runtime, |handle, completion| {
        let mut world = client_fragmentation_assembly_world().expect("client fragmentation world");
        let (task, signal) = spawn_observed_cancel_task_for(handle, Ok(Vec::new()));
        *completion = Some(signal);
        world.server = Some(RawServer {
            addr: "127.0.0.1:0".parse().expect("loopback address"),
            handle: ServerTaskGuard::new(task),
        });
        let _outcome =
            world.block_on(|_| panicking_scenario("client fragmentation scenario panic"));
    });
    drop(fragmentation_probe_runtime);
}
