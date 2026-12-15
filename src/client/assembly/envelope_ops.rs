//! Serializer-bound envelope encoding for the client assembly layer.
//!
//! The client's fragmentation and message-assembly layers operate on the
//! server-compatible [`Envelope`] wire form. A client is generic over its
//! serializer, so the operations that need metadata-aware envelope decoding are
//! captured as function pointers when the builder installs a layer. The rest of
//! the client can then encode and decode envelopes without restating those
//! bounds on every method.

use std::error::Error;

use crate::{
    app::Envelope,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};

/// Boxed error returned by a captured envelope operation.
type EnvelopeError = Box<dyn Error + Send + Sync>;

/// Serialize one envelope with a concrete serializer.
type EncodeEnvelopeFn<S> = fn(&S, &Envelope) -> Result<Vec<u8>, EnvelopeError>;

/// Decode one envelope with a concrete serializer's metadata rules.
type DecodeEnvelopeFn<S> = fn(&S, &[u8]) -> Result<(Envelope, usize), EnvelopeError>;

/// Serializer-bound operations that produce and consume server-compatible
/// envelopes.
pub(crate) struct EnvelopeOps<S> {
    /// Serialize one envelope into the exact bytes a frame carries.
    encode: EncodeEnvelopeFn<S>,
    /// Decode exactly one envelope using the server's metadata rules.
    decode: DecodeEnvelopeFn<S>,
}

impl<S> Clone for EnvelopeOps<S> {
    fn clone(&self) -> Self { *self }
}

impl<S> Copy for EnvelopeOps<S> {}

impl<S> EnvelopeOps<S>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync,
    Envelope: EncodeWith<S> + DecodeWith<S>,
{
    /// Capture the envelope operations for serializer `S`.
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            encode: encode_envelope::<S>,
            decode: decode_envelope::<S>,
        }
    }
}

impl<S> EnvelopeOps<S> {
    /// Serialize an envelope with the captured serializer.
    pub(crate) fn encode(
        &self,
        serializer: &S,
        envelope: &Envelope,
    ) -> Result<Vec<u8>, EnvelopeError> {
        (self.encode)(serializer, envelope)
    }

    /// Decode one envelope with the server's metadata rules.
    pub(crate) fn decode(
        &self,
        serializer: &S,
        bytes: &[u8],
    ) -> Result<(Envelope, usize), EnvelopeError> {
        (self.decode)(serializer, bytes)
    }
}

/// Serialize one envelope using the configured serializer.
fn encode_envelope<S>(serializer: &S, envelope: &Envelope) -> Result<Vec<u8>, EnvelopeError>
where
    S: Serializer,
    Envelope: EncodeWith<S>,
{
    serializer.serialize(envelope)
}

/// Decode one envelope exactly as the server's inbound path does.
fn decode_envelope<S>(serializer: &S, bytes: &[u8]) -> Result<(Envelope, usize), EnvelopeError>
where
    S: Serializer + FrameMetadata<Frame = Envelope> + Send + Sync,
    Envelope: DecodeWith<S>,
{
    crate::app::parse_envelope(serializer, bytes)
}
