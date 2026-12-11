//! Verifies `UnsolicitedSinkError` stays non-exhaustive outside its crate.

use wireframe::client::UnsolicitedSinkError;

fn describe(error: UnsolicitedSinkError) -> &'static str {
    match error {
        UnsolicitedSinkError::Full => "full",
        UnsolicitedSinkError::Closed => "closed",
        UnsolicitedSinkError::RejectedPending => "rejected_pending",
    }
}

fn main() {
    let _ = describe;
}