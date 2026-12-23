//! Cleanup failures remain visible after successful benchmark measurements.

use rstest::rstest;

use super::{BurstError, MeasurementError, finish_pool_measurement};

#[rstest]
#[case(false)]
#[case(true)]
fn measurement_cleanup_failure_is_typed(#[case] burst: bool) {
    let cleanup = Err("shutdown sentinel".to_owned());
    if burst {
        let result = finish_pool_measurement(Ok(7), cleanup, BurstError::Cleanup);
        assert!(
            matches!(result, Err(BurstError::Cleanup(message)) if message == "shutdown sentinel")
        );
    } else {
        let result = finish_pool_measurement(Ok(7), cleanup, MeasurementError::Failed);
        assert!(
            matches!(result, Err(MeasurementError::Failed(message)) if message == "shutdown sentinel")
        );
    }
}

#[rstest]
#[case(Ok(()), Ok(7))]
#[case(Err("close".to_owned()), Err("close".to_owned()))]
fn allocation_and_timing_windows_propagate_cleanup(
    #[case] cleanup: Result<(), String>,
    #[case] expected: Result<usize, String>,
) {
    assert_eq!(
        finish_pool_measurement(Ok(7), cleanup, |error| error),
        expected
    );
}

#[test]
fn measurement_failure_has_precedence() {
    assert_eq!(
        finish_pool_measurement::<usize, _>(Err("measure"), Err("close".into()), |_| "cleanup"),
        Err("measure")
    );
}
