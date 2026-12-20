//! Regression coverage for BDD world runtime restoration across panics.

use std::{
    future::Future,
    panic::{AssertUnwindSafe, catch_unwind},
    pin::Pin,
};

use wireframe_testing::TestResult;

use super::{
    client_fragmentation_assembly::client_fragmentation_assembly_world,
    client_send_streaming::client_send_streaming_world,
    client_streaming::client_streaming_world,
};

/// Build a probe future that panics when `should_panic` is true.
fn runtime_probe(should_panic: bool, message: &'static str) -> Pin<Box<dyn Future<Output = u8>>> {
    Box::pin(async move {
        assert!(!should_panic, "{message}");
        7_u8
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
