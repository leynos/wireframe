//! Tests for frame metadata parsing using custom serializers.
//!
//! They ensure parse callbacks run before deserialization and errors fall back correctly.
#![cfg(not(loom))]
#![forbid(unsafe_code)]
#![recursion_limit = "256"]

// The connection pipeline's future nests deeply enough that the pinned nightly
// used for the dylint gate overflows the default query-depth limit while
// computing the layout of the async test bodies. The compiler recommends a
// higher limit for this crate.

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use wireframe::{
    app::{Envelope, Packet},
    frame::FrameMetadata,
    message::DeserializeContext,
    serializer::{BincodeSerializer, MessageCompatibilitySerializer, Serializer},
};
use wireframe_testing::{TestResult, TestSerializer, drive_with_bincode};

#[path = "common/context_capturing_serializer.rs"]
mod context_capturing_serializer;

use context_capturing_serializer::{CapturedDeserializeContext, ContextCapturingSerializer};

type TestApp<S = BincodeSerializer> = wireframe::app::WireframeApp<S, (), Envelope>;

fn mock_wireframe_app_with_serializer<S>(
    serializer: S,
) -> Result<TestApp<S>, wireframe::WireframeError>
where
    S: TestSerializer + Default,
{
    wireframe::app::WireframeApp::<S, (), Envelope>::with_serializer(serializer)?
        .route(1, Arc::new(|_, _| Box::pin(async {})))
}

macro_rules! impl_test_serializer_boilerplate {
    ($serializer:ty, $counter:tt) => {
        fn serialize<M>(
            &self,
            value: &M,
        ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>>
        where
            M: wireframe::message::EncodeWith<$serializer>,
        {
            value.encode_with(self)
        }

        fn deserialize<M>(
            &self,
            bytes: &[u8],
        ) -> Result<(M, usize), Box<dyn std::error::Error + Send + Sync>>
        where
            M: wireframe::message::DecodeWith<$serializer>,
        {
            self.$counter.fetch_add(1, Ordering::Relaxed);
            M::decode_with(self, bytes, &DeserializeContext::empty())
        }
    };
}

#[derive(Default)]
struct CountingSerializer(Arc<AtomicUsize>, Arc<AtomicUsize>);

impl MessageCompatibilitySerializer for CountingSerializer {}

impl Serializer for CountingSerializer {
    impl_test_serializer_boilerplate!(CountingSerializer, 1);

    fn deserialize_with_context<M>(
        &self,
        bytes: &[u8],
        context: &DeserializeContext<'_>,
    ) -> Result<(M, usize), Box<dyn std::error::Error + Send + Sync>>
    where
        M: wireframe::message::DecodeWith<Self>,
    {
        self.1.fetch_add(1, Ordering::Relaxed);
        if context.message_id.is_none() {
            return Err("expected message_id in deserialize context".into());
        }
        M::decode_with(self, bytes, context)
    }
}

impl FrameMetadata for CountingSerializer {
    type Frame = Envelope;
    type Error = bincode::error::DecodeError;

    fn parse(&self, src: &[u8]) -> Result<(Self::Frame, usize), Self::Error> {
        self.0.fetch_add(1, Ordering::Relaxed);
        BincodeSerializer.parse(src)
    }
}

#[tokio::test]
async fn metadata_parser_invoked_before_deserialize() -> TestResult<()> {
    let counter = Arc::new(AtomicUsize::new(0));
    let deserialize_calls = Arc::new(AtomicUsize::new(0));
    let serializer = CountingSerializer(counter.clone(), deserialize_calls.clone());
    let app = mock_wireframe_app_with_serializer(serializer)?;

    let env = Envelope::new(1, Some(0), vec![42]);

    let out = drive_with_bincode(app, env).await?;
    if out.is_empty() {
        return Err("no frames emitted".into());
    }
    let parse_calls = counter.load(Ordering::Relaxed);
    if parse_calls != 1 {
        return Err(format!("expected 1 parse call, got {parse_calls}").into());
    }
    let actual_deserialize_calls = deserialize_calls.load(Ordering::Relaxed);
    if actual_deserialize_calls != 1 {
        return Err(format!(
            "expected 1 deserialize call with context, got {actual_deserialize_calls}"
        )
        .into());
    }
    Ok(())
}

#[derive(Default)]
struct FailedMetadata<const FALLBACK: bool>(Arc<AtomicUsize>, Arc<AtomicUsize>);

type FallbackSerializer = FailedMetadata<true>;

impl<const F: bool> MessageCompatibilitySerializer for FailedMetadata<F> {}

impl<const F: bool> Serializer for FailedMetadata<F> {
    // The default contextual method delegates to deserialize, so either path is counted.
    impl_test_serializer_boilerplate!(Self, 1);
}

impl<const F: bool> FailedMetadata<F> {
    fn reject(&self) -> Result<(Envelope, usize), bincode::error::DecodeError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Err(bincode::error::DecodeError::Other("metadata unavailable"))
    }
}

impl FrameMetadata for FailedMetadata<false> {
    type Frame = Envelope;
    type Error = bincode::error::DecodeError;

    fn parse(&self, _src: &[u8]) -> Result<(Self::Frame, usize), Self::Error> { self.reject() }
}

impl FrameMetadata for FallbackSerializer {
    type Frame = Envelope;
    type Error = bincode::error::DecodeError;

    fn parse(&self, _src: &[u8]) -> Result<(Self::Frame, usize), Self::Error> { self.reject() }

    fn parse_failure_disposition(
        &self,
        _error: &Self::Error,
    ) -> wireframe::frame::metadata::ParseFailureDisposition {
        wireframe::frame::metadata::ParseFailureDisposition::Fallback
    }
}

#[tokio::test]
async fn falls_back_to_deserialize_after_parse_error() -> TestResult<()> {
    let parse_calls = Arc::new(AtomicUsize::new(0));
    let decode_calls = Arc::new(AtomicUsize::new(0));
    let serializer = FailedMetadata::<true>(parse_calls.clone(), decode_calls.clone());
    let app = mock_wireframe_app_with_serializer(serializer)?;

    let env = Envelope::new(1, Some(0), vec![7]);

    let out = drive_with_bincode(app, env).await?;
    if out.is_empty() {
        return Err("no frames emitted".into());
    }
    verify_calls(&parse_calls, &decode_calls, (1, 1))
}

fn verify_calls(
    parses: &AtomicUsize,
    decodes: &AtomicUsize,
    expected: (usize, usize),
) -> TestResult<()> {
    let actual = (
        parses.load(Ordering::Relaxed),
        decodes.load(Ordering::Relaxed),
    );
    if actual != expected {
        return Err(format!("expected (parses, decodes) {expected:?}, got {actual:?}").into());
    }
    Ok(())
}

#[tokio::test]
async fn metadata_is_forwarded_to_deserialize_context() -> TestResult<()> {
    let context_state = Arc::new(Mutex::new(None::<CapturedDeserializeContext>));
    let serializer = ContextCapturingSerializer::new(context_state.clone());
    let app = mock_wireframe_app_with_serializer(serializer)?;

    let envelope = Envelope::new(1, Some(77), vec![1, 2, 3, 4]);
    let expected_parts = envelope.clone().into_parts();
    let output = drive_with_bincode(app, envelope.clone()).await?;
    if output.is_empty() {
        return Err("no frames emitted".into());
    }

    let captured = (*context_state
        .lock()
        .map_err(|_| "mutex poisoned while locking context_state")?)
    .ok_or("expected captured deserialize context")?;

    let expected_message_id = Some(expected_parts.id());
    if captured.message_id != expected_message_id {
        return Err(format!(
            "message id mismatch: expected {expected_message_id:?}, got {:?}",
            captured.message_id
        )
        .into());
    }
    let expected_correlation_id = expected_parts.correlation_id();
    if captured.correlation_id != expected_correlation_id {
        return Err(format!(
            "correlation id mismatch: expected {expected_correlation_id:?}, got {:?}",
            captured.correlation_id
        )
        .into());
    }
    if captured.frame_metadata_len != captured.metadata_bytes_consumed {
        return Err(format!(
            "metadata bytes consumed should match captured frame metadata slice length: metadata \
             length {:?}, bytes consumed {:?}",
            captured.frame_metadata_len, captured.metadata_bytes_consumed
        )
        .into());
    }
    Ok(())
}

#[tokio::test]
async fn metadata_failure_stops_the_connection_without_fallback() -> TestResult<()> {
    // Metadata rejection ends this frame. The connection closes after ten
    // consecutive decode failures, leaving the eleventh frame unprocessed.
    const FAILURE_LIMIT: usize = 10;
    let serializer = FailedMetadata::<false>::default();
    let parses = serializer.0.clone();
    let decodes = serializer.1.clone();
    let app = mock_wireframe_app_with_serializer(serializer)?;
    let payload = bincode::encode_to_vec(
        Envelope::new(1, Some(0), vec![7]),
        bincode::config::standard(),
    )?;
    let frames = vec![payload; FAILURE_LIMIT + 1];
    let Err(error) = wireframe_testing::drive_with_payloads(app, frames).await else {
        return Err("the failure limit must close the connection without an echo".into());
    };
    if error.kind() != std::io::ErrorKind::InvalidData
        || error.to_string() != "too many deserialization failures"
    {
        return Err(error.into());
    }
    verify_calls(&parses, &decodes, (FAILURE_LIMIT, 0))
}
