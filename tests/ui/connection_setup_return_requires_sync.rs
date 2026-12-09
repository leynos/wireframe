//! Reject a connection setup value that is not `Sync`.
//!
//! Handlers and middleware on one connection share the value by reference, so
//! it must be safe to share. `Cell` is `Send` but not `Sync`, which isolates
//! the missing bound.
use std::cell::Cell;

use wireframe::{app::WireframeApp, serializer::BincodeSerializer};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _app = WireframeApp::<BincodeSerializer>::new()?
        .on_connection_setup(|_| async { Cell::new(0_u32) })?;
    Ok(())
}