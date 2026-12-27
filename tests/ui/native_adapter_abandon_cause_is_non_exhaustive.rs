//! `AbandonCause` requires a wildcard arm downstream.
//!
//! `AbandonCause` is `#[non_exhaustive]` so a later cause can be added without
//! a breaking change. A downstream match over today's variants must therefore
//! be rejected.
use wireframe::adapter::AbandonCause;

fn describe_cause(cause: AbandonCause) -> &'static str {
    match cause {
        AbandonCause::Closed => "closed",
        AbandonCause::Cancelled => "cancelled",
        AbandonCause::ProcessingPanicked => "panicked",
    }
}

fn main() {
    let _ = describe_cause;
}
