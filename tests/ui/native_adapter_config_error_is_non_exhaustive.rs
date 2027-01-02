//! `NativeConfigError` requires a wildcard arm downstream.
//!
//! `NativeConfigError` is `#[non_exhaustive]` so a later configuration error
//! can be added without a breaking change. A downstream match over today's
//! variant must therefore be rejected.
use wireframe::adapter::NativeConfigError;

fn describe_config(error: NativeConfigError) -> &'static str {
    match error {
        NativeConfigError::PendingLimitTooLarge { .. } => "pending limit too large",
    }
}

fn main() {
    let _ = describe_config;
}
