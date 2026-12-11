//! Envelope shared by the client unsolicited-frame tests.

use bytes::Bytes;
use wireframe::{
    app::{Packet, PacketParts},
    correlation::CorrelatableFrame,
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::TestResult;

/// Envelope used on both sides of the unsolicited-frame tests.
#[derive(bincode::Decode, bincode::Encode, Debug, Clone, PartialEq, Eq)]
pub(crate) struct TestEnvelope {
    /// Message identifier used for routing.
    pub(crate) id: u32,
    /// Optional correlation identifier.
    pub(crate) correlation_id: Option<u64>,
    /// Binary payload.
    pub(crate) payload: Vec<u8>,
}

impl TestEnvelope {
    /// Build an envelope from explicit parts.
    pub(crate) const fn new(id: u32, correlation_id: Option<u64>, payload: Vec<u8>) -> Self {
        Self {
            id,
            correlation_id,
            payload,
        }
    }

    /// Serialize the envelope to payload bytes, without a length prefix.
    pub(crate) fn to_bytes(&self) -> TestResult<Bytes> {
        Ok(Bytes::from(BincodeSerializer.serialize(self)?))
    }
}

impl CorrelatableFrame for TestEnvelope {
    fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    fn set_correlation_id(&mut self, correlation_id: Option<u64>) {
        self.correlation_id = correlation_id;
    }
}

impl Packet for TestEnvelope {
    fn id(&self) -> u32 { self.id }

    fn into_parts(self) -> PacketParts {
        PacketParts::new(self.id, self.correlation_id, self.payload)
    }

    fn from_parts(parts: PacketParts) -> Self {
        Self::new(parts.id(), parts.correlation_id(), parts.into_payload())
    }

    fn is_stream_terminator(&self) -> bool { self.id == 0 }
}
