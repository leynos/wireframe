//! Server construction for the Modbus TCP toy.
//!
//! The toy is hosted by the shared [`WireframeServer`]: the factory clones one
//! prepared template so every connection gets its own register bank through
//! the standard connection setup hook.

use std::convert::Infallible;

use wireframe::{
    adapter::{NativeApp, NativeConfigError},
    server::{AppFactory, Unbound, WireframeServer},
};

use super::{
    adapter::ModbusAdapter,
    framing::ModbusFraming,
    handler::{ModbusHandler, RegisterBank},
};

/// Native application type served by the Modbus toy.
pub type ModbusNativeApp = NativeApp<ModbusAdapter, ModbusFraming, ModbusHandler, RegisterBank>;

/// Cloneable application factory passed to [`WireframeServer`].
#[derive(Clone)]
pub struct ModbusFactory {
    /// Prepared application template cloned per server run.
    app: ModbusNativeApp,
}

impl ModbusFactory {
    /// Build a factory around `handler`.
    ///
    /// # Errors
    ///
    /// Returns [`NativeConfigError`] if the configured limits are invalid;
    /// the default limits are always valid.
    pub fn new(handler: ModbusHandler) -> Result<Self, NativeConfigError> {
        let app = NativeApp::new(ModbusAdapter::new(), ModbusFraming::default(), handler)
            .on_connection_setup(|| async { RegisterBank::new() })?;
        Ok(Self { app })
    }
}

impl AppFactory for ModbusFactory {
    type App = ModbusNativeApp;
    type Error = Infallible;

    fn build(&self) -> Result<Self::App, Infallible> { Ok(self.app.clone()) }
}

/// Build an unbound Modbus TCP toy server with the default handler.
///
/// # Errors
///
/// Returns [`NativeConfigError`] if the default limits cannot be built; they
/// always can.
pub fn modbus_toy() -> Result<WireframeServer<ModbusFactory, (), Unbound>, NativeConfigError> {
    modbus_toy_with(ModbusHandler::new())
}

/// Build an unbound Modbus TCP toy server around a custom handler.
///
/// # Errors
///
/// Returns [`NativeConfigError`] when the application's default limits are
/// rejected.
pub fn modbus_toy_with(
    handler: ModbusHandler,
) -> Result<WireframeServer<ModbusFactory, (), Unbound>, NativeConfigError> {
    Ok(WireframeServer::new(ModbusFactory::new(handler)?))
}
