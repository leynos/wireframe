//! Warm-up and shutdown errors preserve cleanup order and diagnostics.

use std::cell::Cell;

use rstest::rstest;

use super::*;

#[tokio::test]
async fn build_reports_injected_warmup_failure() {
    let result = PoolHarness::build_with_warmup(PoolWorkload::default(), async |_| {
        Err("pool warm-up acquire failed: sentinel".to_owned())
    })
    .await;
    assert!(matches!(result, Err(message) if message == "pool warm-up acquire failed: sentinel"));
}

#[rstest]
#[case(Ok(()), "warm-up sentinel")]
#[case(Err("shutdown sentinel".to_owned()), "warm-up sentinel; pool test server shutdown failed: shutdown sentinel")]
fn warmup_reports_both_failures(#[case] cleanup: Result<(), String>, #[case] expected: &str) {
    assert_eq!(
        warmup_failure("warm-up sentinel".to_owned(), cleanup),
        expected
    );
}

#[tokio::test]
async fn shutdown_error_is_reported_after_pool_closes() {
    let closed = Cell::new(false);
    let result = close_in_order(
        async {
            closed.set(true);
        },
        async {
            if !closed.get() {
                return Err("pool closure must precede server shutdown".to_owned());
            }
            Err("shutdown sentinel".to_owned())
        },
    )
    .await;
    assert_eq!(
        result,
        Err("pool test server shutdown failed: shutdown sentinel".to_owned())
    );
}
