//! Pair failures await shutdown before returning errors or propagating panics.

use std::{
    future::Ready,
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures::FutureExt;
use rstest::rstest;
use wireframe::client::WireframeClientBuilder;
use wireframe_testing::{
    CommonTestApp,
    CommonTestEnvelope,
    TestResult,
    WireframePair,
    spawn_wireframe_pair,
};

use super::{pair_scenario::run_pair, support::fragmenting_factory};

#[path = "../../wireframe_testing/src/test_runtime.rs"]
mod test_runtime;

/// Count teardown of the connection whose request the body has observed.
fn teardown_factory(count: Arc<AtomicUsize>) -> impl Fn() -> TestResult<CommonTestApp> + Clone {
    let requests = Arc::new(AtomicUsize::new(0));
    move || {
        let observed = Arc::clone(&count);
        let build = fragmenting_factory(&requests);
        Ok(build()?
            .on_connection_setup(|_| async {})?
            .on_connection_teardown(move |()| {
                let completed = Arc::clone(&observed);
                async move {
                    completed.fetch_add(1, Ordering::SeqCst);
                }
            })?)
    }
}

#[rstest]
#[case::body_error(false)]
#[case::polling_panic(true)]
#[test]
fn pair_cleanup_finishes_before_the_body_outcome_propagates(#[case] panics: bool) {
    test_runtime::run(
        async move {
            let count = Arc::new(AtomicUsize::new(0));
            let running = spawn_wireframe_pair(
                teardown_factory(Arc::clone(&count)),
                WireframeClientBuilder::enable_fragmentation,
            )
            .await
            .expect("pair startup");
            let addr = running.local_addr();
            let outcome =
                AssertUnwindSafe(run_pair(running, async move |pair| -> TestResult<()> {
                    let request = CommonTestEnvelope::new(1, Some(7), b"probe".to_vec());
                    let _response: CommonTestEnvelope = pair.client_mut()?.call(&request).await?;
                    assert!(!panics, "pair body panic");
                    Err("pair body sentinel".into())
                }))
                .catch_unwind()
                .await;
            let teardowns = count.load(Ordering::SeqCst);
            let probe = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100));
            assert_eq!(
                teardowns, 1,
                "pair shutdown must finish teardown before propagation"
            );
            assert!(
                probe.is_err(),
                "pair shutdown must release the listener before propagation"
            );
            match outcome {
                Err(payload) if panics => assert_eq!(
                    payload.downcast_ref::<&str>().copied(),
                    Some("pair body panic")
                ),
                Ok(Err(error)) if !panics => assert_eq!(error.to_string(), "pair body sentinel"),
                _ => panic!("the body must preserve its selected error or panic"),
            }
        },
        Duration::from_secs(10),
    )
    .expect("the pair cleanup case must remain bounded");
}

/// Panic synchronously while constructing the callback's returned future.
fn panic_before_future(_pair: &mut WireframePair) -> Ready<TestResult<()>> {
    panic!("pair callback construction panic");
}

#[test]
fn callback_construction_panics_await_pair_shutdown() {
    test_runtime::run(
        async {
            let count = Arc::new(AtomicUsize::new(0));
            let pair = spawn_wireframe_pair(teardown_factory(count), |builder| builder)
                .await
                .expect("pair startup");
            let addr = pair.local_addr();
            let outcome = AssertUnwindSafe(run_pair(pair, panic_before_future))
                .catch_unwind()
                .await;
            let probe = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100));
            assert!(
                probe.is_err(),
                "callback construction failure must await shutdown"
            );
            let payload = outcome.expect_err("the construction panic must resume");
            assert_eq!(
                payload.downcast_ref::<&str>().copied(),
                Some("pair callback construction panic")
            );
        },
        Duration::from_secs(10),
    )
    .expect("the construction-panic case must remain bounded");
}
