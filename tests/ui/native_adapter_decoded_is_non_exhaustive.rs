//! `Decoded` requires a wildcard arm in a downstream match.
//!
//! The enum is `#[non_exhaustive]` so a later decode outcome can be added
//! without a breaking change. A downstream exhaustive match over today's
//! variants must therefore be rejected.
use wireframe::adapter::Decoded;

fn describe<F>(decoded: Decoded<F>) -> &'static str {
    match decoded {
        Decoded::Frame(_) => "frame",
        Decoded::NeedMoreBytes => "need more bytes",
    }
}

fn main() { let _ = describe::<u8>; }
