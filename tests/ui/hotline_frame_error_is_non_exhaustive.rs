//! `HotlineFrameError` requires a wildcard arm in a downstream match.
//!
//! The enum is `#[non_exhaustive]` so a later frame error can be added without
//! a breaking change. A downstream exhaustive match over today's variants must
//! therefore be rejected.
use wireframe_toys::hotline::frame::HotlineFrameError;

fn describe(error: HotlineFrameError) -> &'static str {
    match error {
        HotlineFrameError::ZeroSize => "zero size",
        HotlineFrameError::InvalidReplyMarker(_) => "invalid reply marker",
        HotlineFrameError::FragmentationUnsupported => "fragmentation unsupported",
        HotlineFrameError::PayloadTooSmall => "payload too small",
        HotlineFrameError::PayloadTooLarge(_) => "payload too large",
    }
}

fn main() { let _ = describe; }
