//! Body failures retain precedence over exchange cleanup failures.

use std::panic::AssertUnwindSafe;

use futures::FutureExt;
use rstest::rstest;
use wireframe::test_helpers::ServerTaskGuard;
use wireframe_testing::TestResult;

use super::with_guarded_exchange;

/// Start and observe a failing exchange before its cleanup is requested.
async fn failed_exchange(panics: bool) -> ServerTaskGuard<TestResult<Vec<u8>>> {
    let (started, ready) = tokio::sync::oneshot::channel();
    let task = ServerTaskGuard::new(tokio::spawn(async move {
        let _sent = started.send(());
        assert!(!panics, "exchange panic");
        Err("exchange failed".into())
    }));
    ready.await.expect("exchange failure must have started");
    task
}

#[rstest]
#[case::body_error_and_exchange_error(true, false)]
#[case::body_error_and_exchange_panic(true, true)]
#[case::body_success_and_exchange_error(false, false)]
#[case::body_success_and_exchange_panic(false, true)]
#[tokio::test]
async fn exchange_cleanup_preserves_error_precedence(
    #[case] body_fails: bool,
    #[case] cleanup_panics: bool,
) {
    let task = failed_exchange(cleanup_panics).await;
    let result = with_guarded_exchange(task, async move |_| -> TestResult<u8> {
        if body_fails {
            Err("body failed".into())
        } else {
            Ok(7)
        }
    })
    .await;
    let error = result.expect_err("cleanup or the body must fail");
    if body_fails {
        assert_eq!(error.to_string(), "body failed");
    } else if cleanup_panics {
        assert!(error.to_string().contains("exchange task panicked"));
    } else {
        assert_eq!(error.to_string(), "exchange failed");
    }
}

#[tokio::test]
async fn a_body_panic_survives_an_exchange_failure() {
    let task = failed_exchange(false).await;
    let result = AssertUnwindSafe(with_guarded_exchange(task, async |_| -> TestResult<()> {
        panic!("body panic");
    }))
    .catch_unwind()
    .await;
    let payload = result.expect_err("the body panic must resume");
    assert_eq!(payload.downcast_ref::<&str>().copied(), Some("body panic"));
}
