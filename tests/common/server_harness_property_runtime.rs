//! Run generated lifecycle cases while retaining owned cleanup after a watchdog.

use std::{future::Future, time::Duration};

use proptest::test_runner::{TestCaseError, TestCaseResult};
use wireframe_testing::TestResult;

#[path = "../../wireframe_testing/src/test_attempt.rs"]
mod test_attempt;

/// Watchdog for one generated lifecycle case.
const CASE_TIMEOUT: Duration = Duration::from_secs(10);

/// Run a property case, retaining its owned cleanup after watchdog expiry.
pub(super) fn run_bounded_case(case: impl Future<Output = TestCaseResult>) -> TestCaseResult {
    test_attempt::test_runtime::run(case, CASE_TIMEOUT)
        .map_err(|error| TestCaseError::fail(error.to_string()))?
}
