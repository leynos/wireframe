//! Discarding `NativeApp::with_generation_source` must be rejected.
//!
//! The `doc(hidden)` test-support seam replaces the ledger generation source
//! and is `#[must_use]`, so a discarded rebuild must warn. This fixture runs
//! only where the `test-support` feature is enabled.
#![deny(unused_must_use)]

use wireframe::adapter::NativeApp;
use wireframe_toys::modbus::{adapter::ModbusAdapter, framing::ModbusFraming, handler::ModbusHandler};

fn exhausted() -> Option<u64> { None }

fn main() {
    let app = NativeApp::new(
        ModbusAdapter::new(),
        ModbusFraming::default(),
        ModbusHandler::new(),
    );
    app.with_generation_source(exhausted);
}
