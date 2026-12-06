//! Typed failures from one pool measurement.
//!
//! The distinction matters to callers that retry: an ordinary burst failure
//! leaves the pool reusable, while a contender cleanup failure does not prove
//! termination and must stop further measurements on the same runtime.

use super::contenders::BurstError;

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
