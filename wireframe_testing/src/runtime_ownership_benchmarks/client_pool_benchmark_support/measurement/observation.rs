//! Ordered contended observations that stop when cleanup cannot prove safety.
//!
//! A benchmark runs several contended workloads on one runtime. An ordinary
//! burst failure is recorded and the next workload may start, but a cleanup
//! failure means a contender may still be alive. Continuing on the same runtime
//! could let that task contaminate a later observation, so the run stops.

use super::{
    distribution::ContendedLatency,
    error::{BurstError, MeasurementError},
};
use crate::runtime_ownership_benchmarks::client_pool_benchmark_support::workload::PoolWorkload;

/// One observed contended workload, as handed to the benchmark's reporter.
#[derive(Debug)]
pub enum ContendedObservation<'a> {
    /// The sampling run completed.
    Success(&'a ContendedLatency),
    /// A burst failed, but every contender was reaped.
    Failure(&'a str),
    /// Cleanup could not prove termination; no later workload may run.
    Cleanup(&'a str),
}

/// Run contended allocation observations in order, stopping on cleanup failure.
///
/// The allocation benchmarks count one workload at a time. A cleanup failure
/// means a contender may still be running, so the next count could be
/// contaminated; the loop reports the attempt and returns the error.
///
/// # Errors
///
/// Returns the cleanup failure that stopped the run.
pub fn observe_contended_allocations<I, M, R>(
    workloads: I,
    mut measure: M,
    mut report: R,
) -> Result<(), MeasurementError>
where
    I: IntoIterator<Item = PoolWorkload>,
    M: FnMut(PoolWorkload) -> Result<usize, MeasurementError>,
    R: FnMut(PoolWorkload, Result<usize, &str>),
{
    for workload in workloads {
        match measure(workload) {
            Ok(allocations) => report(workload, Ok(allocations)),
            Err(error @ MeasurementError::Burst(BurstError::Cleanup(_))) => {
                report(workload, Err(&error.to_string()));
                return Err(error);
            }
            Err(error) => report(workload, Err(&error.to_string())),
        }
    }
    Ok(())
}

/// Run contended observations in order, stopping on a cleanup failure.
///
/// `report` is called once per attempted workload. A [`BurstError::Cleanup`]
/// stops the loop before the next workload starts and is returned to the
/// caller, because a surviving contender could contaminate a later observation
/// on the same runtime.
///
/// # Errors
///
/// Returns the cleanup failure that stopped the run.
pub fn observe_contended_workloads<I, M, R>(
    workloads: I,
    mut measure: M,
    mut report: R,
) -> Result<(), BurstError>
where
    I: IntoIterator<Item = PoolWorkload>,
    M: FnMut(PoolWorkload) -> Result<ContendedLatency, BurstError>,
    R: FnMut(PoolWorkload, ContendedObservation<'_>),
{
    for workload in workloads {
        match measure(workload) {
            Ok(latency) => report(workload, ContendedObservation::Success(&latency)),
            Err(BurstError::Burst(error)) => {
                report(workload, ContendedObservation::Failure(&error));
            }
            Err(error @ BurstError::Cleanup(_)) => {
                if let BurstError::Cleanup(message) = &error {
                    report(workload, ContendedObservation::Cleanup(message));
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Cleanup failures stop the sequence; ordinary failures do not.

    use super::*;
    use crate::runtime_ownership_benchmarks::client_pool_benchmark_support::{
        AcquisitionMode,
        PoolWorkload,
    };

    /// A valid contended workload for a pool of `pool_size` slots.
    fn workload(pool_size: usize) -> PoolWorkload {
        PoolWorkload {
            pool_size,
            mode: AcquisitionMode::ContendedFifo,
            contenders: pool_size.saturating_add(1),
            ..PoolWorkload::default()
        }
    }

    #[test]
    fn a_cleanup_failure_stops_before_the_next_workload() {
        let mut measured = 0;
        let mut observed = 0;
        let result = observe_contended_workloads(
            [workload(1), workload(4)],
            |_| {
                measured += 1;
                Err(BurstError::Cleanup("contender survived".to_owned()))
            },
            |_, observation| {
                assert!(matches!(observation, ContendedObservation::Cleanup(_)));
                observed += 1;
            },
        );

        assert!(matches!(result, Err(BurstError::Cleanup(_))));
        assert_eq!(measured, 1, "the next workload must not start");
        assert_eq!(observed, 1, "the cleanup failure is reported once");
    }

    #[test]
    fn an_allocation_cleanup_failure_stops_before_the_next_workload() {
        let mut measured = 0;
        let mut observed = 0;
        let result = observe_contended_allocations(
            [workload(1), workload(4)],
            |_| {
                measured += 1;
                Err(MeasurementError::Burst(BurstError::Cleanup(
                    "contender survived".to_owned(),
                )))
            },
            |_, outcome| {
                assert!(outcome.is_err());
                observed += 1;
            },
        );

        assert!(matches!(
            result,
            Err(MeasurementError::Burst(BurstError::Cleanup(_)))
        ));
        assert_eq!(measured, 1, "the next allocation workload must not start");
        assert_eq!(observed, 1, "the cleanup failure is reported once");
    }

    #[test]
    fn an_ordinary_burst_failure_continues() {
        let mut measured = 0;
        let result = observe_contended_workloads(
            [workload(1), workload(4)],
            |_| {
                measured += 1;
                if measured == 1 {
                    Err(BurstError::Burst("known failure".to_owned()))
                } else {
                    Ok(ContendedLatency::default())
                }
            },
            |_, _| {},
        );

        assert!(
            result.is_ok(),
            "an ordinary burst failure must not stop the run"
        );
        assert_eq!(measured, 2, "both workloads must be attempted");
    }
}
