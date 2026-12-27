//! `NativeSessionError` requires a wildcard arm downstream.
//!
//! `NativeSessionError` is `#[non_exhaustive]` so a later failure class can be
//! added without a breaking change. A downstream match over today's variants
//! must therefore be rejected.
use wireframe::adapter::NativeSessionError;

fn describe_session(error: NativeSessionError) -> &'static str {
    match error {
        NativeSessionError::Malformed(_) => "malformed",
        NativeSessionError::Adapter(_) => "adapter",
        NativeSessionError::Contract(_) => "contract",
        NativeSessionError::ResourceExhausted { .. } => "resource exhausted",
        NativeSessionError::Transport(_) => "transport",
    }
}

fn main() {
    let _ = describe_session;
}
