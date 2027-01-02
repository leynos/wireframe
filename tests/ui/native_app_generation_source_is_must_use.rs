//! Discarding either test-support control result must be rejected.
#![deny(unused_must_use)]

use std::time::Duration;
use wireframe::adapter::{ConnectionDrain, NativeApp};
use wireframe_toys::modbus::{adapter::ModbusAdapter, framing::ModbusFraming, handler::ModbusHandler};

fn exhausted() -> Option<u64> { None }

fn main() {
    let app = NativeApp::new(
        ModbusAdapter::new(),
        ModbusFraming::default(),
        ModbusHandler::new(),
    );
    app.with_generation_source(exhausted);
    ConnectionDrain::default().request(Duration::from_secs(1));
}
