//! Serializer that validates route-1 payloads while decoding their envelopes.
//!
//! Validating at the serializer boundary makes a malformed inner packet a
//! decode failure, so it reaches the connection's malformed-input tracker
//! instead of being logged again on every request. Other routes keep the
//! bundled bincode behaviour, because this example only defines one route.
//!
//! Validation runs once per codec frame and assumes the example has no
//! fragmentation or message assembly. A protocol that splits one logical
//! message across frames needs to validate the reassembled payload instead,
//! because a single frame may hold only part of a valid inner frame.

use std::error::Error;

use bincode::error::DecodeError;
use wireframe::{
    app::{Envelope, Packet},
    frame::{FrameMetadata, metadata::ParseFailureDisposition},
    message::{DecodeWith, DeserializeContext, EncodeWith},
    serializer::{BincodeSerializer, Serializer},
};

use super::{app::ROUTE_ID, preflight::preflight_frame};

/// Bincode serializer that preflights route-1 application payloads.
///
/// This deliberately does not implement `MessageCompatibilitySerializer`: its
/// blanket `EncodeWith`/`DecodeWith` adapters would overlap the concrete
/// [`Envelope`] adapters below.
#[derive(Default)]
pub(crate) struct PacketEnumSerializer(
    /// Bundled serializer providing the envelope wire format.
    BincodeSerializer,
);

impl Serializer for PacketEnumSerializer {
    fn serialize<M>(&self, value: &M) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>>
    where
        M: EncodeWith<Self>,
    {
        value.encode_with(self)
    }

    fn deserialize<M>(&self, bytes: &[u8]) -> Result<(M, usize), Box<dyn Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        M::decode_with(self, bytes, &DeserializeContext::empty())
    }

    fn should_deserialize_after_parse(&self) -> bool { self.0.should_deserialize_after_parse() }
}

impl EncodeWith<PacketEnumSerializer> for Envelope {
    fn encode_with(
        &self,
        serializer: &PacketEnumSerializer,
    ) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>> {
        self.encode_with(&serializer.0)
    }
}

impl DecodeWith<PacketEnumSerializer> for Envelope {
    fn decode_with(
        serializer: &PacketEnumSerializer,
        bytes: &[u8],
        context: &DeserializeContext<'_>,
    ) -> Result<(Self, usize), Box<dyn Error + Send + Sync>> {
        let (envelope, consumed) = Self::decode_with(&serializer.0, bytes, context)?;
        validate_route_payload(&envelope).map_err(boxed_decode_error)?;
        Ok((envelope, consumed))
    }
}

impl FrameMetadata for PacketEnumSerializer {
    type Frame = Envelope;
    type Error = DecodeError;

    fn parse(&self, src: &[u8]) -> Result<(Self::Frame, usize), Self::Error> {
        let (envelope, consumed) = self.0.parse(src)?;
        validate_route_payload(&envelope)?;
        Ok((envelope, consumed))
    }

    fn parse_failure_disposition(&self, error: &Self::Error) -> ParseFailureDisposition {
        match error {
            DecodeError::LimitExceeded => ParseFailureDisposition::Terminal,
            _ => ParseFailureDisposition::Fallback,
        }
    }
}

/// Validate the inner payload of an envelope addressed to the example route.
///
/// Validation uses the allocation-free preflight rather than a throwaway
/// `Frame` decode. The preflight mirrors every check the full decoder makes,
/// including bincode's `Stats` container claim against [`MAX_FRAME_LENGTH`],
/// so the middleware still sees only payloads the bounded decoder accepts.
///
/// `parse` rejections fall back to `deserialize`, so malformed input repeats
/// the bounded envelope decode. The default 1 KiB codec limit and the
/// allocation-free preflight keep that repeat work proportional to the frame.
///
/// [`MAX_FRAME_LENGTH`]: wireframe::codec::MAX_FRAME_LENGTH
fn validate_route_payload(envelope: &Envelope) -> Result<(), DecodeError> {
    if envelope.id() == ROUTE_ID {
        preflight_frame(envelope.payload_bytes())?;
    }
    Ok(())
}

/// Box a decode error for the [`DecodeWith`] adapter boundary.
fn boxed_decode_error(error: DecodeError) -> Box<dyn Error + Send + Sync> { Box::new(error) }
