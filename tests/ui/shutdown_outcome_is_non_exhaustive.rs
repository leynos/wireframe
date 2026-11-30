//! `ShutdownOutcome` requires a wildcard arm in a downstream match.
//!
//! The enum is `#[non_exhaustive]` so a later outcome can be added without a
//! breaking change. A downstream exhaustive match over today's variants must
//! therefore be rejected.
use wireframe_testing::ShutdownOutcome;

fn describe(outcome: ShutdownOutcome) -> &'static str {
    match outcome {
        ShutdownOutcome::Completed => "completed",
        ShutdownOutcome::AbnormalTermination => "abnormal",
        ShutdownOutcome::TimedOut => "timed out",
    }
}

fn main() { let _ = describe(ShutdownOutcome::Completed); }