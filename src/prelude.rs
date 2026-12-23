//! Optional convenience imports for common Wireframe workflows.
//!
//! This module is intentionally small and focused on high-frequency types.
//! Prefer importing specialized APIs directly from their owning modules.
//!
//! # Examples
//!
//! ```rust,no_run
//! use wireframe::prelude::*;
//!
//! fn build() -> Result<WireframeApp> { WireframeApp::new() }
//! ```

#[cfg(feature = "serializer-serde")]
pub use crate::message::serde_bridge::{IntoSerdeMessage, SerdeMessage};
pub use crate::{
    app::{ConnectionView, Envelope, Handler, Middleware, WireframeApp},
    error::{NoProtocolError, Result, WireframeError},
    message::{DecodeWith, DeserializeContext, EncodeWith, Message},
    request::{RequestBodyStream, RequestParts},
    response::Response,
    serializer::{BincodeSerializer, MessageCompatibilitySerializer, Serializer},
};
#[cfg(not(loom))]
pub use crate::{
    client::{ClientError, PreambleExchangeError, WireframeClient},
    server::{ServerError, WireframeServer},
};
