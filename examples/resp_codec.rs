#![cfg(feature = "examples")]
//! Example RESP2 subset codec wired into a `WireframeApp`.
//!
//! The codec implements a restricted RESP2 subset:
//! - Simple strings (`+OK\r\n`)
//! - Errors (`-ERR unknown\r\n`)
//! - Integers (`:1\r\n`)
//! - Bulk strings (`$3\r\nfoo\r\n`, including `$-1\r\n`)
//! - Arrays (`*2\r\n$3\r\nfoo\r\n:1\r\n`, including `*-1\r\n`)
//!
//! It does not support RESP3 types, restricts simple strings and errors to
//! UTF-8, and applies local limits. Decoding caps frame size, line length,
//! array elements and nesting depth; encoding enforces frame size and nesting
//! depth but not element count. The encoder does not reject CR or LF inside
//! simple strings or errors, and the line parser treats a lone CR or LF as
//! content; a value containing CRLF can therefore produce more than one wire
//! frame, so callers must keep those values free of CR and LF. It is not a
//! conformant Redis codec, client or server. Wireframe payloads are carried
//! in bulk strings. Other frame types are decoded for completeness but do not
//! expose a payload for routing.

#![forbid(unsafe_code)]

use std::io;

#[path = "resp_codec_impl/mod.rs"]
mod resp_codec_impl;

pub use resp_codec_impl::{codec::RespFrameCodec, frame::RespFrame};
use wireframe::{
    app::{Envelope, WireframeApp},
    serializer::BincodeSerializer,
};

fn main() -> io::Result<()> {
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .map_err(|error| io::Error::other(error.to_string()))?
        .with_codec(RespFrameCodec::new(1024))
        .route(1, std::sync::Arc::new(|_: &Envelope, _| Box::pin(async {})))
        .map_err(|error| io::Error::other(error.to_string()))?;

    let _ = app;
    Ok(())
}
