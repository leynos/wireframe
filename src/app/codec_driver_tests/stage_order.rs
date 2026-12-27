//! Stage-order witnesses for the server packet path through `ActorFrameSink`.

use std::{
    error::Error,
    io,
    num::NonZeroUsize,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use bytes::{Bytes, BytesMut};
use pretty_assertions::assert_eq;
use tokio_util::codec::{Decoder, Encoder};

use super::*;
use crate::{
    codec::FrameCodec,
    connection::FrameSink,
    fragment::{FragmentationConfig, decode_fragment_payload},
    hooks::{ConnectionContext, CustomProtocolHooks},
    message::{DecodeWith, EncodeWith},
    serializer::{MessageCompatibilitySerializer, Serializer},
};

/// Marker appended by the recording hook.
const HOOK_MARKER: u8 = 0xa5;
/// Frame budget that splits the chosen envelope into three fragments.
const FRAGMENT_BUDGET: usize = 96;
/// Logical message cap for the fragmented case.
const MESSAGE_CAP: usize = 4096;

/// Lock `mutex`, recovering the guard if an earlier holder panicked.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Serializer that records every call before delegating to bincode.
struct RecordingSerializer {
    /// Shared stage-event list.
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl MessageCompatibilitySerializer for RecordingSerializer {}

impl Serializer for RecordingSerializer {
    fn serialize<M>(&self, value: &M) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>>
    where
        M: EncodeWith<Self>,
    {
        lock(&self.events).push("serialize");
        value.encode_with(self)
    }

    fn deserialize<M>(&self, _bytes: &[u8]) -> Result<(M, usize), Box<dyn Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        Err("the stage-order witness does not decode".into())
    }
}

/// Decoder that never produces a frame; only the write half is exercised.
#[derive(Clone)]
struct UnusedDecoder;

impl Decoder for UnusedDecoder {
    type Item = Bytes;
    type Error = io::Error;

    fn decode(&mut self, _src: &mut BytesMut) -> io::Result<Option<Bytes>> { Ok(None) }
}

/// Encoder that accepts the wrapped frame without touching it.
#[derive(Clone)]
struct UnusedEncoder;

impl Encoder<Bytes> for UnusedEncoder {
    type Error = io::Error;

    fn encode(&mut self, _item: Bytes, _dst: &mut BytesMut) -> io::Result<()> { Ok(()) }
}

/// Codec that records the wrapping stage and keeps the payload unchanged.
#[derive(Clone)]
struct RecordingCodec {
    /// Shared stage-event list.
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl FrameCodec for RecordingCodec {
    type Decoder = UnusedDecoder;
    type Encoder = UnusedEncoder;
    type Frame = Bytes;

    fn decoder(&self) -> Self::Decoder { UnusedDecoder }

    fn encoder(&self) -> Self::Encoder { UnusedEncoder }

    fn frame_payload(frame: &Self::Frame) -> &[u8] { frame.as_ref() }

    fn wrap_payload(&self, payload: Bytes) -> Self::Frame {
        lock(&self.events).push("wrap");
        payload
    }

    fn max_frame_length(&self) -> usize { 1024 }
}

/// Sink that records each accepted frame.
struct RecordingSink {
    /// Shared stage-event list.
    events: Arc<Mutex<Vec<&'static str>>>,
    /// Frames the sink accepted.
    frames: Arc<Mutex<Vec<Bytes>>>,
}

impl futures::Sink<Bytes> for RecordingSink {
    type Error = io::Error;

    fn poll_ready(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn start_send(self: std::pin::Pin<&mut Self>, item: Bytes) -> io::Result<()> {
        let this = self.get_mut();
        lock(&this.events).push("write");
        lock(&this.frames).push(item);
        Ok(())
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// Connected recording stages for one actor sink.
pub(super) struct Harness {
    /// Shared stage-event list.
    events: Arc<Mutex<Vec<&'static str>>>,
    /// Frames observed by the `before_send` hook.
    observed: Arc<Mutex<Vec<Bytes>>>,
    /// Frames accepted by the sink.
    sink_frames: Arc<Mutex<Vec<Bytes>>>,
    /// Serializer stage.
    serializer: RecordingSerializer,
    /// Codec wrapping stage.
    codec: RecordingCodec,
    /// Write sink stage.
    sink: RecordingSink,
    /// Fragmentation and hook pipeline.
    pipeline: FramePipeline<Bytes>,
}

impl Harness {
    /// Build recording stages sharing one event list.
    pub(super) fn new(fragmentation: Option<FragmentationConfig>) -> Self {
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::new(Mutex::new(Vec::new()));
        let sink_frames = Arc::new(Mutex::new(Vec::new()));
        let hook_events = Arc::clone(&events);
        let hook_observed = Arc::clone(&observed);
        let hooks = CustomProtocolHooks {
            before_send: Some(Box::new(
                move |frame: &mut Bytes, _ctx: &mut ConnectionContext| {
                    lock(&hook_events).push("hook");
                    lock(&hook_observed).push(frame.clone());
                    let mut bytes = frame.to_vec();
                    bytes.push(HOOK_MARKER);
                    *frame = Bytes::from(bytes);
                },
            )),
            ..CustomProtocolHooks::default()
        };
        Self {
            events: Arc::clone(&events),
            observed: Arc::clone(&observed),
            sink_frames: Arc::clone(&sink_frames),
            serializer: RecordingSerializer {
                events: Arc::clone(&events),
            },
            codec: RecordingCodec {
                events: Arc::clone(&events),
            },
            sink: RecordingSink {
                events,
                frames: sink_frames,
            },
            pipeline: FramePipeline::with_hooks(fragmentation, hooks.into()),
        }
    }

    /// Send one envelope through an actor sink over the recording stages.
    pub(super) async fn send(
        &mut self,
        envelope: Envelope,
        deadline: Option<tokio::time::Instant>,
    ) -> io::Result<()> {
        let mut sink = ActorFrameSink::new(
            &self.serializer,
            &self.codec,
            &mut self.sink,
            &mut self.pipeline,
        )
        .with_deadline(deadline);
        sink.send_frame(envelope).await
    }

    /// Snapshot the recorded stage events.
    pub(super) fn events(&self) -> Vec<&'static str> { lock(&self.events).clone() }

    /// Snapshot the frames the hook observed.
    pub(super) fn observed(&self) -> Vec<Bytes> { lock(&self.observed).clone() }

    /// Snapshot the frames the sink accepted.
    pub(super) fn sink_frames(&self) -> Vec<Bytes> { lock(&self.sink_frames).clone() }
}

/// Build the fragmentation configuration and its payload cap.
fn fragmentation() -> (FragmentationConfig, usize) {
    let message_cap = NonZeroUsize::new(MESSAGE_CAP).expect("message cap must be non-zero");
    let config = FragmentationConfig::for_frame_budget(
        FRAGMENT_BUDGET,
        message_cap,
        Duration::from_secs(30),
    )
    .expect("frame budget must support fragmentation");
    (config, config.fragment_payload_cap.get())
}

/// Expected stage events for `count` frames.
pub(super) fn expected_events(count: usize) -> Vec<&'static str> {
    ["serialize", "wrap", "hook", "write"].repeat(count)
}

/// Append the hook marker to one frame.
pub(super) fn marked(mut bytes: Vec<u8>) -> Bytes {
    bytes.push(HOOK_MARKER);
    Bytes::from(bytes)
}

/// One envelope runs serialization, wrap, hook and write in order.
#[tokio::test]
async fn one_envelope_runs_serialize_wrap_hook_then_write() {
    let mut harness = Harness::new(None);
    let envelope = Envelope::new(7, Some(9), b"hello".to_vec());
    harness
        .send(envelope.clone(), None)
        .await
        .expect("one envelope should send");

    let serialized = BincodeSerializer
        .serialize(&envelope)
        .expect("the reference serializer should encode the envelope");
    assert_eq!(
        harness.events(),
        expected_events(1),
        "one envelope runs each stage once"
    );
    assert_eq!(
        harness.observed(),
        vec![Bytes::from(serialized.clone())],
        "the hook observes the wrapped frame"
    );
    assert_eq!(
        harness.sink_frames(),
        vec![marked(serialized)],
        "the mutated hook frame reaches the sink"
    );
}

/// Each fragment keeps the full stage order and observes its own hook.
#[tokio::test]
async fn fragmented_envelope_keeps_stage_order_per_fragment() {
    let (config, cap) = fragmentation();
    let mut harness = Harness::new(Some(config));
    let payload = vec![0x5a; cap.saturating_mul(2).saturating_add(1)];
    harness
        .send(Envelope::new(7, Some(9), payload), None)
        .await
        .expect("the fragmented envelope should send");

    assert_eq!(
        harness.events(),
        expected_events(3),
        "each fragment runs each stage once"
    );
    let observed = harness.observed();
    assert_eq!(observed.len(), 3, "one wrapped frame per fragment");
    let mut indices = Vec::new();
    for (index, frame) in observed.iter().enumerate() {
        let (envelope, _) = BincodeSerializer
            .deserialize::<Envelope>(frame)
            .expect("the hook observes the serialized fragment envelope");
        let (header, _) = decode_fragment_payload(envelope.payload_bytes())
            .expect("the fragment payload should decode")
            .expect("a fragmented frame carries a fragment header");
        indices.push(header.fragment_index().get());
        assert_eq!(
            header.is_last_fragment(),
            index + 1 == observed.len(),
            "only the final fragment is marked final"
        );
        assert_eq!(
            harness.sink_frames().get(index),
            Some(&marked(frame.to_vec())),
            "the hook mutation reaches the sink for fragment {index}"
        );
    }
    assert_eq!(indices, vec![0, 1, 2], "fragment indices stay ordered");
}

/// Reply and follow-up envelopes each keep the full stage order.
#[tokio::test]
async fn reply_and_follow_ups_keep_stage_order_each() {
    let mut harness = Harness::new(None);
    let envelopes = vec![
        Envelope::new(7, Some(9), b"reply".to_vec()),
        Envelope::new(7, Some(10), b"first".to_vec()),
        Envelope::new(7, None, b"second".to_vec()),
    ];
    for envelope in &envelopes {
        harness
            .send(envelope.clone(), None)
            .await
            .expect("each envelope should send");
    }

    let expected: Vec<Bytes> = envelopes
        .iter()
        .map(|envelope| {
            Bytes::from(
                BincodeSerializer
                    .serialize(envelope)
                    .expect("the reference serializer should encode the envelope"),
            )
        })
        .collect();
    assert_eq!(
        harness.events(),
        expected_events(envelopes.len()),
        "each envelope runs each stage once"
    );
    assert_eq!(
        harness.observed(),
        expected,
        "each hook observes its wrapped frame"
    );
    assert_eq!(
        harness.sink_frames(),
        expected
            .iter()
            .map(|frame| marked(frame.to_vec()))
            .collect::<Vec<_>>(),
        "each hook mutation reaches the sink for its envelope"
    );
}

/// An expired deadline rejects after the hook and before the write.
#[tokio::test]
async fn expired_deadline_rejects_after_the_hook_and_before_the_write() {
    let mut harness = Harness::new(None);
    let deadline = tokio::time::Instant::now() - Duration::from_secs(1);
    let error = harness
        .send(Envelope::new(7, Some(9), b"late".to_vec()), Some(deadline))
        .await
        .expect_err("a passed deadline must reject the frame");

    assert!(
        error.to_string().contains("graceful deadline passed"),
        "the error should name the expired deadline, got: {error}"
    );
    assert_eq!(
        harness.events(),
        vec!["serialize", "wrap", "hook"],
        "the deadline is checked after the hook"
    );
    assert_eq!(
        harness.observed().len(),
        1,
        "the hook still observes the wrapped frame once before the deadline rejects it"
    );
    assert!(
        harness.sink_frames().is_empty(),
        "no frame may reach the sink after the deadline passed"
    );
}
