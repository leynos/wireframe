//! `CloseMode::graceful` is a const constructor.

#![forbid(unsafe_code)]

use std::time::Duration;

use wireframe::close::CloseMode;

const DEADLINE: CloseMode = CloseMode::graceful(Duration::from_secs(1));

fn main() {
    assert!(matches!(DEADLINE, CloseMode::Graceful { .. }));
}
