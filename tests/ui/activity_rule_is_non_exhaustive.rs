//! `ActivityRule` requires a wildcard arm in a downstream match.
//!
//! The enum is `#[non_exhaustive]` so a later rule can be added without a
//! breaking change. A downstream exhaustive match over today's variants must
//! therefore be rejected.
use wireframe::inactivity::ActivityRule;

fn describe(rule: ActivityRule) -> &'static str {
    match rule {
        ActivityRule::CompletedMessage => "completed message",
        ActivityRule::InboundFrame => "inbound frame",
        ActivityRule::Manual => "manual",
    }
}

fn main() { let _ = describe(ActivityRule::CompletedMessage); }
