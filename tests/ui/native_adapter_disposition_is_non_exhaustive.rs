//! `Disposition` requires a wildcard arm downstream.
//!
//! `Disposition` is `#[non_exhaustive]` so a later disposition can be added
//! without a breaking change. A downstream match over today's variants must
//! therefore be rejected.
use wireframe::adapter::Disposition;

fn describe_disposition(disposition: Disposition) -> &'static str {
    match disposition {
        Disposition::Continue => "continue",
        Disposition::Close(_) => "close",
    }
}

fn main() {
    let _ = describe_disposition;
}
