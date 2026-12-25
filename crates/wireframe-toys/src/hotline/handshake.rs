//! Twelve-byte Hotline session handshake and its eight-byte reply.
//!
//! The client opens a connection with `TRTPHOTL`, a version and a
//! sub-version; the server answers with `TRTP` and a four-byte status that is
//! zero for success. The handshake is decoded as a typed server preamble.

use std::io;

use futures::future::BoxFuture;
use tokio::{io::AsyncWriteExt, net::TcpStream};
use wireframe::preamble::{PreambleDecodeStep, PreambleRejection, decode_bincode_prefix};

/// Magic prefix shared by normal Hotline sessions.
pub const HANDSHAKE_MAGIC: [u8; 8] = *b"TRTPHOTL";

/// Protocol version the toy accepts.
pub const HANDSHAKE_VERSION: u16 = 1;

/// Sub-version for a normal session.
pub const HANDSHAKE_SUB_VERSION: u16 = 2;

/// Eight-byte server handshake reply with zero status.
pub const HANDSHAKE_REPLY_OK: [u8; 8] = *b"TRTP\x00\x00\x00\x00";

/// Eight-byte server handshake reply with non-zero status.
pub const HANDSHAKE_REPLY_REJECTED: [u8; 8] = *b"TRTP\x00\x00\x00\x01";

/// Client handshake decoded from the session preamble.
#[derive(Clone, Debug, Eq, PartialEq, bincode::Decode, bincode::Encode)]
pub struct HotlineHandshake {
    /// Protocol and sub-protocol tags; must be `TRTPHOTL`.
    pub magic: [u8; 8],
    /// Protocol version; the toy accepts 1.
    pub version: u16,
    /// Session sub-version; a normal session uses 2.
    pub sub_version: u16,
}

impl HotlineHandshake {
    /// Build the normal twelve-byte client handshake.
    #[must_use]
    pub const fn normal() -> Self {
        Self {
            magic: HANDSHAKE_MAGIC,
            version: HANDSHAKE_VERSION,
            sub_version: HANDSHAKE_SUB_VERSION,
        }
    }

    /// Validate the magic, version and sub-version.
    ///
    /// # Errors
    ///
    /// Returns a reason string when the peer did not announce the normal
    /// Hotline session.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.magic != HANDSHAKE_MAGIC {
            return Err("unsupported hotline handshake magic");
        }
        if self.version != HANDSHAKE_VERSION {
            return Err("unsupported hotline protocol version");
        }
        if self.sub_version != HANDSHAKE_SUB_VERSION {
            return Err("unsupported hotline session sub-version");
        }
        Ok(())
    }
}

/// Decode a client handshake prefix and validate its advertised session.
pub fn decode_handshake(bytes: &[u8]) -> PreambleDecodeStep<HotlineHandshake, &'static str> {
    decode_bincode_prefix::<HotlineHandshake, &'static str>(bytes).try_map(|handshake| {
        match handshake.validate() {
            Ok(()) => Ok(handshake),
            Err(reason) => Err(reason),
        }
    })
}

/// Write the success reply on the borrowed handshake stream.
pub fn write_handshake_reply<'a>(
    _handshake: &'a HotlineHandshake,
    stream: &'a mut TcpStream,
) -> BoxFuture<'a, io::Result<()>> {
    Box::pin(async move { write_status(stream, HANDSHAKE_REPLY_OK).await })
}

/// Write the rejection reply on the borrowed handshake stream.
pub fn write_handshake_rejection<'a>(
    _rejection: &'a PreambleRejection<&'static str>,
    stream: &'a mut TcpStream,
) -> BoxFuture<'a, io::Result<()>> {
    Box::pin(async move { write_status(stream, HANDSHAKE_REPLY_REJECTED).await })
}

/// Write one eight-byte handshake reply and flush it.
async fn write_status(stream: &mut TcpStream, reply: [u8; 8]) -> io::Result<()> {
    stream.write_all(&reply).await?;
    stream.flush().await
}
