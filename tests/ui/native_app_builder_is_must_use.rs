//! Discarding a `NativeApp` constructor or builder must be rejected.
//!
//! `NativeApp::new` and `NativeApp::with_limits` return a configured
//! application, so both are `#[must_use]` and a discarded value must fail.
#![deny(unused_must_use)]

use wireframe::adapter::{NativeApp, NativeLimits};
use wireframe_toys::modbus::{adapter::ModbusAdapter, framing::ModbusFraming, handler::ModbusHandler};

fn main() {
    NativeApp::new(
        ModbusAdapter::new(),
        ModbusFraming::default(),
        ModbusHandler::new(),
    );
    let app = NativeApp::new(
        ModbusAdapter::new(),
        ModbusFraming::default(),
        ModbusHandler::new(),
    );
    app.with_limits(NativeLimits::default());
}
