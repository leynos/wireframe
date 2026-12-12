//! Exhaustive downstream matches are rejected for non-exhaustive close outcomes.

use wireframe::close::{CloseMode, CloseOutcome};

fn describe(outcome: CloseOutcome, mode: CloseMode) -> &'static str {
    match outcome {
        CloseOutcome::Flushed => "flushed",
        CloseOutcome::Abandoned => "abandoned",
        CloseOutcome::AlreadyClosed => "closed",
    }
}

fn main() {
    let _ = (describe(CloseOutcome::Flushed, CloseMode::Immediate), CloseMode::Immediate);
}
