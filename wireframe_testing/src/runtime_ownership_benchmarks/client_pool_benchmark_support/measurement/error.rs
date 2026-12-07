//! Typed failures from one pool measurement.
//!
//! The distinction matters to callers that retry: an ordinary burst failure
//! leaves the pool reusable, while a contender cleanup failure does not prove
//! termination and must stop further measurements on the same runtime.

use std::time::Duration;

/// Failure of one pool measurement.
#[derive(Debug)]
pub enum MeasurementError {
    /// A contended burst failed.
    ///
    /// [`BurstError::Cleanup`] means the run must stop rather than retry or
    /// measure another workload on the affected runtime.
    Burst(BurstError),
    /// Any other measurement failure, such as an acquire error or a gauge that
    /// would not settle.
    Failed(String),
}

impl std::fmt::Display for MeasurementError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Burst(error) => error.fmt(formatter),
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for MeasurementError {}

impl From<String> for MeasurementError {
    fn from(message: String) -> Self { Self::Failed(message) }
}

/// Failure of a bounded contended burst.
#[derive(Debug)]
pub enum BurstError {
    /// The burst failed, but its contenders were reaped; sampling can continue.
    Burst(String),
    /// Contender cleanup could not prove termination; sampling must stop.
    Cleanup(String),
}

impl std::fmt::Display for BurstError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Burst(message) | Self::Cleanup(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for BurstError {}

/// Combine a completed burst result with its cleanup outcome.
pub(super) fn classify_completed(
    result: Result<u64, String>,
    cleanup: Result<Option<String>, String>,
) -> Result<u64, BurstError> {
    match (result, cleanup) {
        (Ok(grants), Ok(None)) => Ok(grants),
        (Ok(_), Ok(Some(message))) => Err(BurstError::Burst(message)),
        (Ok(_), Err(cleanup_error)) => Err(BurstError::Cleanup(cleanup_error)),
        (Err(error), Ok(None)) => Err(BurstError::Burst(error)),
        (Err(error), Ok(Some(message))) => Err(BurstError::Burst(format!("{error}; {message}"))),
        (Err(error), Err(cleanup_error)) => {
            Err(BurstError::Cleanup(format!("{error}; {cleanup_error}")))
        }
    }
}

/// Classify a burst that hit its timeout after cleanup ran.
pub(super) fn classify_timed_out(
    limit: Duration,
    cleanup: Result<Option<String>, String>,
) -> Result<u64, BurstError> {
    let mut error = format!(
        "contended burst did not complete within {limit:?}: every contender is stalled with \
         waiters still queued (pool acquire-path hang, last observed before #535 and not \
         reproduced since; see docs/runtime-ownership-baselines.md and issue #647)"
    );
    match cleanup {
        Ok(recorded) => {
            if let Some(message) = recorded {
                error.push_str("; ");
                error.push_str(&message);
            }
            Err(BurstError::Burst(error))
        }
        Err(cleanup_error) => {
            error.push_str("; ");
            error.push_str(&cleanup_error);
            Err(BurstError::Cleanup(error))
        }
    }
}
