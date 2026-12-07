//! `InactivityDecision` requires a wildcard arm in a downstream match.
//!
//! The enum is `#[non_exhaustive]` so a later decision can be added without a
//! breaking change. A downstream exhaustive match over today's variants must
//! therefore be rejected.
use wireframe::inactivity::InactivityDecision;

fn describe(decision: InactivityDecision) -> &'static str {
    match decision {
        InactivityDecision::Close => "close",
        InactivityDecision::Rearm => "rearm",
        InactivityDecision::Disarm => "disarm",
    }
}

fn main() { let _ = describe(InactivityDecision::Close); }
