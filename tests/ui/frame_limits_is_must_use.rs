//! Discarding a `FrameLimits` constructor or accessor must be rejected.
//!
//! Every value-returning method on `FrameLimits` is `#[must_use]`, so a
//! discarded constructor, inbound cap or outbound cap must warn.
#![deny(unused_must_use)]

use std::num::NonZeroUsize;

use wireframe::adapter::FrameLimits;

fn main() {
    let cap = NonZeroUsize::new(256).expect("non-zero");
    FrameLimits::new(cap, cap);
    let limits = FrameLimits::default();
    limits.inbound();
    limits.outbound();
}
