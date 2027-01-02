//! Server construction for the Modbus TCP toy.
//!
//! The toy is hosted by the shared [`WireframeServer`]: the factory clones one
//! prepared template so every connection gets its own register bank through
//! the standard connection setup hook.

use std::convert::Infallible;

use wireframe::{
    adapter::{NativeApp, NativeConfigError, NativeHandler},
    server::{AppFactory, Unbound, WireframeServer},
};

use super::{
    adapter::ModbusAdapter,
    framing::ModbusFraming,
    handler::{ModbusHandler, RegisterBank},
};

/// Native application type served by the Modbus toy.
pub type ModbusNativeApp<H = ModbusHandler> =
    NativeApp<ModbusAdapter, ModbusFraming, H, RegisterBank>;

/// Cloneable application factory passed to [`WireframeServer`].
#[derive(Clone)]
pub struct ModbusFactory<H: NativeHandler<ModbusAdapter> = ModbusHandler> {
    /// Prepared application template cloned per server run.
    app: ModbusNativeApp<H>,
}

impl<H: NativeHandler<ModbusAdapter>> ModbusFactory<H> {
    /// Build a factory around `handler`.
    ///
    /// # Errors
    ///
    /// Returns [`NativeConfigError`] if the configured limits are invalid;
    /// the default limits are always valid.
    pub fn new(handler: H) -> Result<Self, NativeConfigError> {
        let app = NativeApp::new(ModbusAdapter::new(), ModbusFraming::default(), handler)
            .on_connection_setup(|| async { RegisterBank::new() })?;
        Ok(Self { app })
    }
}

impl<H: NativeHandler<ModbusAdapter> + Clone> AppFactory for ModbusFactory<H> {
    type App = ModbusNativeApp<H>;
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
pub fn modbus_toy_with<H: NativeHandler<ModbusAdapter> + Clone>(
    handler: H,
) -> Result<WireframeServer<ModbusFactory<H>, (), Unbound>, NativeConfigError> {
    Ok(WireframeServer::new(ModbusFactory::new(handler)?))
}
