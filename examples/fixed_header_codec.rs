#![cfg(feature = "examples")]
//! Example custom fixed-header framing codec wired into a `WireframeApp`.
//!
//! The format is a custom 20-byte fixed header, not a real protocol: it holds
//! the payload length, frame length, transaction identifier and eight reserved
//! bytes in big-endian order. The codec implementation lives in
//! `wireframe::codec::examples` so tests can exercise it directly.

#![forbid(unsafe_code)]

use std::io;

use wireframe::{
    app::{Envelope, WireframeApp},
    codec::examples::FixedHeaderFrameCodec,
    serializer::BincodeSerializer,
};

fn main() -> io::Result<()> {
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .map_err(|error| io::Error::other(error.to_string()))?
        .with_codec(FixedHeaderFrameCodec::new(1024))
        .route(1, std::sync::Arc::new(|_: &Envelope, _| Box::pin(async {})))
        .map_err(|error| io::Error::other(error.to_string()))?;

    let _ = app;
    Ok(())
}
