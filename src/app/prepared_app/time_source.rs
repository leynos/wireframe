//! Production time source for preparation timing.

use std::time::{Duration, Instant};

use super::PreparationTimeSource;

/// Production time source backed by the monotonic standard-library clock.
pub(super) struct SystemPreparationTimeSource;

impl PreparationTimeSource for SystemPreparationTimeSource {
    type StartedAt = Instant;

    fn start(&self) -> Self::StartedAt { Instant::now() }

    fn elapsed(&self, started_at: Self::StartedAt) -> Duration { started_at.elapsed() }
}
