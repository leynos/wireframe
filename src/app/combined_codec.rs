//! Recovery-aware connection codec for server `Framed` streams.

use super::recovery_codec::RecoveryDecoder;
use crate::codec::{FrameCodec, combined::CombinedCodec};

/// Codec type selected from a [`FrameCodec`] implementation.
///
/// The decoder half is wrapped by [`RecoveryDecoder`], so the stream item is a
/// [`DecodedItem`](super::recovery_codec::DecodedItem) carrying either a real
/// frame or a recovery failure. The encoder half is unchanged, so the sink
/// still accepts `F::Frame`.
pub(super) type ConnectionCodec<F> =
    CombinedCodec<RecoveryDecoder<<F as FrameCodec>::Decoder>, <F as FrameCodec>::Encoder>;

/// Build the recovery-aware connection codec from a codec template.
///
/// Cloning and constructing happen per connection so stateful decoders and
/// encoders start from the template's initial state.
pub(super) fn connection_codec<F: FrameCodec>(codec: &F) -> ConnectionCodec<F> {
    CombinedCodec::new(RecoveryDecoder::new(codec.decoder()), codec.encoder())
}
