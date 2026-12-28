//! Hotline toy protocol built on the native adapter boundary.
//!
//! The server module wires the handshake and framing into the connection.
//! The frame module defines transaction fields. The adapter classifies each
//! transaction and retains its reply context while the handler chooses the
//! application response.

pub mod adapter;
pub mod frame;
pub mod framing;
pub mod handler;
pub mod handshake;
pub mod server;
