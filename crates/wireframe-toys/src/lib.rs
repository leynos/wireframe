//! Toy native protocol servers built on Wireframe's adapter boundary.
//!
//! The crate is unpublished and exists to prove the boundary through two
//! deliberately different protocols: Modbus TCP in [`modbus`] and Hotline in
//! [`hotline`]. Nothing here is compiled into the `wireframe` library; both
//! toys reach it through public APIs only.

#![forbid(unsafe_code)]

pub mod hotline;
pub mod modbus;
