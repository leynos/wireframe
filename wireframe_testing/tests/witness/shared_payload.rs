//! Test-private witness for the serializer materialization.
//!
//! A serializer whose message already holds its encoded bytes as [`Bytes`]
//! exposes the contract-forced copy: [`wireframe::serializer::Serializer`]
//! must return an owned `Vec<u8>` today, so the shared buffer is copied into a
//! fresh allocation before the codec wraps it. The witness states that copy as
//! an address comparison and a copied-byte count, and [`SERIALIZER_OUTPUT`]
//! names the contract in force.
//!
//! The module has no `main.rs` and is therefore not a test target. The
//! `copied_bytes` and `pipeline_allocation_invariants` targets include it with
//! `#[path]`. It must stay test-private because `wireframe_testing` is a
//! published crate, and roadmap item `11.1.2` deliberately rewrites the
//! witness when shared serializer output lands.
//!
//! See [ADR 0030](../../../docs/adrs/adr-0030-removal-criteria-for-the-serializer-materialization.md)
//! for the removal criteria these observations enforce.

use std::error::Error;

use bytes::Bytes;
use wireframe::{
    app::benchmark_encode_message_frame,
    codec::{FrameCodec, LengthDelimitedFrameCodec, examples::FixedHeaderFrameCodec},
    message::{DecodeWith, EncodeWith},
    serializer::Serializer,
};
use wireframe_testing::codec_benchmarks::CodecUnderTest;

/// Bytes of headroom added to a witness codec's frame limit.
///
/// The witness builds its own codecs rather than using the benchmark harness's
/// defaults, because the default 1024-byte limit rejects the 64 KiB class.
const FRAME_LIMIT_HEADROOM: usize = 4096;

/// Contract the witness expects from [`Serializer::serialize`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SerializerOutput {
    /// The serializer must return an owned vector, so the payload is copied.
    Materialized,
    /// The serializer hands off its shared buffer without copying.
    Shared,
}

/// The serializer contract the witness expects to observe.
///
/// Roadmap item `11.1.2` changes this constant to
/// [`SerializerOutput::Shared`] together with the serializer body below. The
/// inversion register's `switch_tracks_roadmap_item_11_1_2` test fails if
/// `docs/roadmap.md` ticks `11.1.2` while this still says `Materialized`.
pub(crate) const SERIALIZER_OUTPUT: SerializerOutput = SerializerOutput::Materialized;

/// Every serializer contract this witness distinguishes.
///
/// Naming both variants keeps the post-migration contract part of the compiled
/// surface in every target that includes the witness, even while the switch
/// still selects `Materialized`.
pub(crate) const SERIALIZER_OUTPUTS: [SerializerOutput; 2] =
    [SerializerOutput::Materialized, SerializerOutput::Shared];

/// Serializer whose message already owns its encoded bytes.
pub(crate) struct SharedPayloadSerializer;

/// Message holding its encoded form as a shareable [`Bytes`] buffer.
pub(crate) struct SharedPayloadMessage {
    /// Encoded message bytes the serializer must hand to the codec.
    payload: Bytes,
}

impl SharedPayloadMessage {
    /// Returns the message's encoded bytes.
    pub(crate) const fn payload(&self) -> &Bytes { &self.payload }
}

impl Serializer for SharedPayloadSerializer {
    fn serialize<M>(&self, value: &M) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>>
    where
        M: EncodeWith<Self>,
    {
        value.encode_with(self)
    }

    fn deserialize<M>(&self, _bytes: &[u8]) -> Result<(M, usize), Box<dyn Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        Err(Box::new(std::io::Error::other(
            "the shared-payload witness never deserializes",
        )))
    }
}

impl EncodeWith<SharedPayloadSerializer> for SharedPayloadMessage {
    fn encode_with(
        &self,
        _serializer: &SharedPayloadSerializer,
    ) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>> {
        // `Serializer::serialize` must return an owned vector today, so the
        // only conforming implementation copies the shared payload. Roadmap
        // item `11.1.2` replaces this body with a shared hand-off and flips
        // `SERIALIZER_OUTPUT`.
        Ok(self.payload.to_vec())
    }
}

/// Builds a message whose bytes never repeat within 64 KiB.
///
/// The payload is the little-endian encoding of successive `u32` indices, so
/// every four-byte group differs. `payload_for_class` is not reused because it
/// supports only two sizes and repeats every 251 bytes; a repeated pattern
/// could hide a comparison that read the wrong region.
///
/// Callers choose a non-empty length; an empty payload would make the address
/// comparison vacuous, so a zero length is a programming error in debug builds.
pub(crate) fn shared_payload_message(len: usize) -> SharedPayloadMessage {
    debug_assert!(len > 0, "the witness payload must not be empty");
    let mut payload = Vec::with_capacity(len);
    let mut index = 0_u32;
    while payload.len() < len {
        payload.extend_from_slice(&index_bytes(index));
        index = index.wrapping_add(1);
    }
    payload.truncate(len);
    SharedPayloadMessage {
        payload: Bytes::from(payload),
    }
}

/// Encodes `index` as its four little-endian bytes.
///
/// The workspace denies the endian-conversion helpers, so the shift-and-mask
/// form states the byte order directly.
fn index_bytes(index: u32) -> [u8; 4] {
    [
        low_byte(index),
        low_byte(index >> 8),
        low_byte(index >> 16),
        low_byte(index >> 24),
    ]
}

/// Returns the low eight bits of `value`.
fn low_byte(value: u32) -> u8 { u8::try_from(value & 0xff).unwrap_or(0) }

/// Serializes `message` through the production seam and returns the payload.
///
/// The codec is built with enough frame headroom for the payload, because the
/// witness exercises the seam rather than the codec's default limit.
///
/// # Errors
///
/// Returns a description when the serializer rejects the message.
pub(crate) fn encode_through_seam(
    codec: CodecUnderTest,
    message: &SharedPayloadMessage,
) -> Result<Bytes, String> {
    let sized = WitnessCodec::new(codec, message.payload.len());
    sized.encode(&SharedPayloadSerializer, message)
}

/// Wraps an already-cloned payload directly, without the serializer seam.
///
/// This is the control for the address and allocation checks. It takes the
/// payload by value so the caller can take the [`Bytes::clone`] outside an
/// allocation window: a shared clone must not be charged to the control.
pub(crate) fn wrap_directly(codec: CodecUnderTest, payload: Bytes) -> Bytes {
    let sized = WitnessCodec::new(codec, payload.len());
    sized.wrap(payload)
}

/// A witness codec sized for one payload.
///
/// [`FrameCodec`] carries associated frame types, so the two codecs cannot be
/// boxed behind one trait object. This enum holds the single dispatch instead,
/// which keeps both witness paths free of a repeated `match`.
enum WitnessCodec {
    /// The length-delimited codec.
    LengthDelimited(LengthDelimitedFrameCodec),
    /// The fixed-header codec.
    FixedHeader(FixedHeaderFrameCodec),
}

impl WitnessCodec {
    /// Builds the codec behind `codec`, sized for `payload_len` plus headroom.
    fn new(codec: CodecUnderTest, payload_len: usize) -> Self {
        let limit = payload_len.saturating_add(FRAME_LIMIT_HEADROOM);
        match codec {
            CodecUnderTest::LengthDelimited => {
                Self::LengthDelimited(LengthDelimitedFrameCodec::new(limit))
            }
            CodecUnderTest::FixedHeader => Self::FixedHeader(FixedHeaderFrameCodec::new(limit)),
        }
    }

    /// Runs the production seam and returns the frame's payload.
    fn encode<S>(&self, serializer: &S, message: &SharedPayloadMessage) -> Result<Bytes, String>
    where
        S: Serializer + Send + Sync,
        SharedPayloadMessage: EncodeWith<S>,
    {
        match self {
            Self::LengthDelimited(codec) => encode_with_codec(serializer, codec, message),
            Self::FixedHeader(codec) => encode_with_codec(serializer, codec, message),
        }
    }

    /// Wraps `payload` without the serializer seam.
    fn wrap(&self, payload: Bytes) -> Bytes {
        match self {
            Self::LengthDelimited(codec) => wrap_with_codec(codec, payload),
            Self::FixedHeader(codec) => wrap_with_codec(codec, payload),
        }
    }
}

/// Runs the seam with one concrete codec and returns its payload.
fn encode_with_codec<S, F>(
    serializer: &S,
    codec: &F,
    message: &SharedPayloadMessage,
) -> Result<Bytes, String>
where
    S: Serializer + Send + Sync,
    F: FrameCodec,
    SharedPayloadMessage: EncodeWith<S>,
{
    let frame = benchmark_encode_message_frame(serializer, codec, message)
        .map_err(|error| format!("the witness serializer must encode: {error}"))?;
    Ok(F::frame_payload_bytes(&frame))
}

/// Wraps `payload` with one concrete codec and returns the frame's payload.
fn wrap_with_codec<F>(codec: &F, payload: Bytes) -> Bytes
where
    F: FrameCodec,
{
    let frame = codec.wrap_payload(payload);
    F::frame_payload_bytes(&frame)
}

/// Returns the payload buffer's address for identity comparisons.
///
/// The address is never dereferenced. Both the witness and its control use
/// this one helper, so a broken comparison fails the control rather than
/// passing the witness vacuously.
pub(crate) fn payload_address(payload: &Bytes) -> usize { payload.as_ptr() as usize }
