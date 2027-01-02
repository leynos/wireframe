//! Server construction for the Hotline toy.
//!
//! The server registers the typed [`HotlineHandshake`] preamble and answers
//! the eight-byte status reply before handing the connection to the native
//! adapter application.

use std::convert::Infallible;

use wireframe::{
    adapter::NativeApp,
    server::{AppFactory, Unbound, WireframeServer},
};

use super::{
    adapter::HotlineAdapter,
    framing::HotlineFraming,
    handler::HotlineHandler,
    handshake::{
        HotlineHandshake,
        decode_handshake,
        write_handshake_rejection,
        write_handshake_reply,
    },
};

/// Native application type served by the Hotline toy.
pub type HotlineNativeApp = NativeApp<HotlineAdapter, HotlineFraming, HotlineHandler, ()>;

/// Cloneable application factory passed to [`WireframeServer`].
#[derive(Clone)]
pub struct HotlineFactory {
    /// Prepared application template cloned per server run.
    app: HotlineNativeApp,
}

impl HotlineFactory {
    /// Build a factory around the default handler.
    #[must_use]
    pub fn new() -> Self {
        Self {
            app: NativeApp::new(
                HotlineAdapter::new(),
                HotlineFraming::default(),
                HotlineHandler::new(),
            ),
        }
    }
}

impl Default for HotlineFactory {
    fn default() -> Self { Self::new() }
}

impl AppFactory for HotlineFactory {
    type App = HotlineNativeApp;
    type Error = Infallible;

    fn build(&self) -> Result<Self::App, Infallible> { Ok(self.app.clone()) }
}

/// Build an unbound Hotline toy server with the normal handshake.
#[must_use]
pub fn hotline_toy() -> WireframeServer<HotlineFactory, HotlineHandshake, Unbound> {
    WireframeServer::new(HotlineFactory::new())
        .with_preamble::<HotlineHandshake>()
        .with_preamble_decoder(decode_handshake, write_handshake_rejection)
        .on_preamble_decode_success(write_handshake_reply)
}
