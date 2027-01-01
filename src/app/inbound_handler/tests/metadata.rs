//! Tests for metadata parse failure disposition and envelope decoding.

use std::sync::atomic::{AtomicUsize, Ordering};

use rstest::rstest;

use crate::{
    app::{Envelope, inbound_handler::dispatch},
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith, Message},
    serializer::{BincodeSerializer, MessageCompatibilitySerializer, Serializer},
};

/// Metadata parse outcomes exercised by inbound dispatch tests.
#[derive(Clone, Copy, Debug)]
enum MetadataMode {
    Complete,
    Prefix,
    Fallback,
    Terminal,
}

impl MetadataMode {
    fn parse(self, bytes: &[u8]) -> Result<(Envelope, usize), bincode::error::DecodeError> {
        match self {
            Self::Complete => BincodeSerializer.parse(bytes),
            Self::Prefix => BincodeSerializer
                .parse(bytes)
                .map(|(envelope, _)| (envelope, 1)),
            Self::Fallback => Err(bincode::error::DecodeError::Other("metadata unavailable")),
            Self::Terminal => Err(bincode::error::DecodeError::LimitExceeded),
        }
    }
}

/// Counts full decoding while allowing each metadata parse outcome to be selected.
struct FrameDecodeSerializer<const USE_DEFAULT: bool = false> {
    mode: MetadataMode,
    deserialize_calls: AtomicUsize,
}

impl<const D: bool> FrameDecodeSerializer<D> {
    /// Create a serializer for one metadata parse outcome.
    const fn new(mode: MetadataMode) -> Self {
        Self {
            mode,
            deserialize_calls: AtomicUsize::new(0),
        }
    }

    /// Return the number of full envelope deserializations performed.
    fn deserialize_calls(&self) -> usize { self.deserialize_calls.load(Ordering::Relaxed) }
}

impl<const D: bool> MessageCompatibilitySerializer for FrameDecodeSerializer<D> {}

impl<const D: bool> Serializer for FrameDecodeSerializer<D> {
    fn serialize<M>(&self, value: &M) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>>
    where
        M: EncodeWith<Self>,
    {
        value.encode_with(self)
    }

    fn deserialize<M>(
        &self,
        bytes: &[u8],
    ) -> Result<(M, usize), Box<dyn std::error::Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        self.deserialize_calls.fetch_add(1, Ordering::Relaxed);
        M::decode_with(self, bytes, &crate::message::DeserializeContext::empty())
    }

    fn should_deserialize_after_parse(&self) -> bool { matches!(self.mode, MetadataMode::Prefix) }
}

impl FrameMetadata for FrameDecodeSerializer<true> {
    type Frame = Envelope;
    type Error = bincode::error::DecodeError;

    fn parse(&self, bytes: &[u8]) -> Result<(Envelope, usize), Self::Error> {
        self.mode.parse(bytes)
    }
}

impl FrameMetadata for FrameDecodeSerializer {
    type Frame = Envelope;
    type Error = bincode::error::DecodeError;

    fn parse(&self, bytes: &[u8]) -> Result<(Envelope, usize), Self::Error> {
        self.mode.parse(bytes)
    }

    fn parse_failure_disposition(
        &self,
        error: &Self::Error,
    ) -> crate::frame::metadata::ParseFailureDisposition {
        BincodeSerializer.parse_failure_disposition(error)
    }
}

#[rstest]
#[case::complete_frame(0)]
#[case::trailing_bytes(2)]
fn single_envelope_frames_require_full_consumption(
    #[values(MetadataMode::Complete, MetadataMode::Prefix, MetadataMode::Fallback)]
    mode: MetadataMode,
    #[case] trailing: usize,
) {
    let envelope = Envelope::new(1, None, vec![42]);
    let mut bytes = envelope.to_bytes().expect("encode envelope");
    bytes.extend(std::iter::repeat_n(0, trailing));
    let serializer = FrameDecodeSerializer::<false>::new(mode);
    let result = dispatch::parse_envelope(&serializer, &bytes);
    if trailing == 0 {
        let (decoded, consumed) =
            result.expect("complete envelope must decode through every branch");
        assert_eq!(decoded.payload_bytes(), &[42]);
        assert_eq!(consumed, bytes.len());
    } else {
        let error = result.expect_err("trailing bytes must fail through every branch");
        assert!(error.to_string().contains("trailing bytes after envelope"));
    }
}

#[test]
fn terminal_parse_failure_does_not_fall_back_to_deserialization() {
    let envelope = Envelope::new(1, None, vec![42]);
    let bytes = envelope.to_bytes().expect("encode envelope");
    let serializer = FrameDecodeSerializer::<false>::new(MetadataMode::Terminal);

    let error = dispatch::parse_envelope(&serializer, &bytes)
        .expect_err("terminal metadata errors must stop dispatch");

    assert!(matches!(
        error.downcast_ref::<bincode::error::DecodeError>(),
        Some(bincode::error::DecodeError::LimitExceeded)
    ));
    assert_eq!(serializer.deserialize_calls(), 0);
}

#[test]
fn permitted_parse_failure_falls_back_exactly_once() {
    let envelope = Envelope::new(1, None, vec![42]);
    let bytes = envelope.to_bytes().expect("encode envelope");
    let serializer = FrameDecodeSerializer::<false>::new(MetadataMode::Fallback);

    let (decoded, consumed) = dispatch::parse_envelope(&serializer, &bytes)
        .expect("an opted-in metadata error must fall back to full decoding");

    assert_eq!(decoded.payload_bytes(), &[42]);
    assert_eq!(consumed, bytes.len());
    assert_eq!(serializer.deserialize_calls(), 1);
}

#[rstest]
#[case::ordinary_error(MetadataMode::Fallback)]
#[case::limit(MetadataMode::Terminal)]
fn default_disposition_preserves_parse_errors(#[case] mode: MetadataMode) {
    let bytes = Envelope::new(1, None, vec![42])
        .to_bytes()
        .expect("valid envelope");
    let serializer = FrameDecodeSerializer::<true>::new(mode);
    let error = dispatch::parse_envelope(&serializer, &bytes).expect_err("no fallback by default");
    assert!(matches!(
        (mode, error.downcast_ref::<bincode::error::DecodeError>()),
        (
            MetadataMode::Fallback,
            Some(bincode::error::DecodeError::Other("metadata unavailable"))
        ) | (
            MetadataMode::Terminal,
            Some(bincode::error::DecodeError::LimitExceeded)
        )
    ));
    assert_eq!(serializer.deserialize_calls(), 0);
}
