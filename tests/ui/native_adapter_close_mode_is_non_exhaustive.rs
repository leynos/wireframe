//! `CloseMode` requires a wildcard arm downstream.
//!
//! `CloseMode` is `#[non_exhaustive]` so a later close mode can be added
//! without a breaking change. A downstream match over today's variants must
//! therefore be rejected.
use wireframe::adapter::CloseMode;

fn describe_close(mode: CloseMode) -> &'static str {
    match mode {
        CloseMode::Graceful => "graceful",
        CloseMode::Immediate => "immediate",
    }
}

fn main() {
    let _ = describe_close;
}
