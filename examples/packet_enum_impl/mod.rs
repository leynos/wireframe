//! Shared implementation for the `packet_enum` example.
//!
//! The example is split out of its binary root so its tests can exercise the
//! same application builder and serializer that the server runs. The
//! [`preflight`] module validates peer-declared lengths against the bytes that
//! remain before bincode reserves container capacity, and the [`serializer`]
//! module applies that validation while decoding route-1 envelopes.

pub mod app;
pub mod middleware;
pub mod packet;
pub mod preflight;
pub mod serializer;

#[cfg(test)]
mod tests;
