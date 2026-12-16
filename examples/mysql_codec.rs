#![cfg(feature = "examples")]
//! Example `MySQL` classic packet-header codec wired into a `WireframeApp`.
//!
//! The codec implements only the 4-byte classic packet header: a three-byte
//! little-endian payload length and a one-byte sequence number. It does not
//! reassemble continuation packets or empty terminator packets, does not track
//! sequence numbers, and applies a configured payload limit. The codec
//! implementation lives in `wireframe::codec::examples` so tests can exercise
//! it directly.

#![forbid(unsafe_code)]

use std::io;

use wireframe::{
    app::{Envelope, WireframeApp},
    codec::examples::MysqlFrameCodec,
    serializer::BincodeSerializer,
};

fn main() -> io::Result<()> {
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .map_err(|error| io::Error::other(error.to_string()))?
        .with_codec(MysqlFrameCodec::new(1024))
        .route(1, std::sync::Arc::new(|_: &Envelope, _| Box::pin(async {})))
        .map_err(|error| io::Error::other(error.to_string()))?;

    let _ = app;
    Ok(())
}
