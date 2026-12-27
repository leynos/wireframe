//! Discarding a `NativeLimits` builder or accessor must be rejected.
//!
//! Every value-returning method on `NativeLimits` is `#[must_use]`, so a
//! discarded builder or accessor result is a warning-level error that this
//! fixture pins.
#![deny(unused_must_use)]

use std::time::Duration;

use wireframe::adapter::NativeLimits;

fn main() {
    let limits = NativeLimits::default();
    limits.with_close_grace(Duration::from_secs(1));
    limits.max_actions_per_frame();
    limits.max_pending_operations();
    limits.close_grace();
}
