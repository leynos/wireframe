//! Discarding `ConnectionDrain::request` must be rejected.
//!
//! The test-support drain seam returns whether the call was the first request,
//! so it is `#[must_use]`; a discarded result must warn. This fixture runs only
//! where the `test-support` feature is enabled.
#![deny(unused_must_use)]

use std::time::Duration;

use wireframe::adapter::ConnectionDrain;

fn main() {
    let drain = ConnectionDrain::default();
    drain.request(Duration::from_secs(1));
}
