//! Modbus TCP toy protocol built on the native adapter boundary.
//!
//! The module separates the wire frame ([`frame`]), the bounded framing
//! ([`framing`]), the adapter contract implementation ([`adapter`]) and the
//! register-bank handler ([`handler`]); [`server`] assembles them into a
//! runnable [`WireframeServer`](wireframe::server::WireframeServer).

pub mod adapter;
pub mod frame;
pub mod framing;
pub mod handler;
#[cfg(test)]
mod register_bank_tests;
pub mod server;
