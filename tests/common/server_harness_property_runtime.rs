//! Run generated lifecycle cases while retaining owned cleanup after a watchdog.

use std::{future::Future, time::Duration};

use proptest::test_runner::{TestCaseError, TestCaseResult};
use tokio::runtime::Builder;
use wireframe_testing::TestResult;

#[path = "../../wireframe_testing/src/test_attempt.rs"]
mod test_attempt;

/// Watchdog for one generated lifecycle case.
const CASE_TIMEOUT: Duration = Duration::from_secs(10);

/// Run a property case, retaining its owned cleanup after watchdog expiry.
pub(super) fn run_bounded_case(case: impl Future<Output = TestCaseResult>) -> TestCaseResult {
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
    runtime.block_on(async {
        let (outcome, watchdog) = test_attempt::Attempt::new(case)
            .finish(CASE_TIMEOUT, || {})
            .await;
        watchdog.map_err(|error| TestCaseError::fail(error.to_string()))?;
        outcome
    })
}
