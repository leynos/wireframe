//! Adapter pairing independent codec halves for one `Framed` transport.
//!
//! A [`FrameCodec`](super::FrameCodec) hands out its decoder and encoder
//! separately, while `tokio_util::codec::Framed` wants a single value that is
//! both. The server connection and the client runtime share this adapter so
//! each builds its transport from the same two halves.

use bytes::BytesMut;
use tokio_util::codec::{Decoder, Encoder};

/// Adapter combining independent decoder and encoder halves for `Framed`.
pub(crate) struct CombinedCodec<D, E> {
    /// Decoder that consumes bytes from the transport.
    decoder: D,
    /// Encoder that writes protocol frames to the transport.
    encoder: E,
}

impl<D, E> CombinedCodec<D, E> {
    /// Pair codec halves without changing either half's buffering semantics.
    pub(crate) const fn new(decoder: D, encoder: E) -> Self { Self { decoder, encoder } }
}

impl<D, E> Decoder for CombinedCodec<D, E>
where
    D: Decoder,
{
    type Item = D::Item;
    type Error = D::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        self.decoder.decode(src)
    }

    fn decode_eof(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        self.decoder.decode_eof(src)
    }
}

impl<D, E, Item> Encoder<Item> for CombinedCodec<D, E>
where
    E: Encoder<Item>,
{
    type Error = E::Error;

    fn encode(&mut self, item: Item, dst: &mut BytesMut) -> Result<(), Self::Error> {
        self.encoder.encode(item, dst)
    }
}
