//! Paired-server support for the server-streaming end-to-end tests.
//!
//! Each scenario starts a real paired server, guards any producer its handler
//! spawns, and always shuts the pair down before returning or resuming a
//! panic. This module keeps that lifecycle out of the test roots.

use std::{
    panic::{AssertUnwindSafe, resume_unwind},
    sync::Arc,
};

use bytes::Bytes;
use futures::{FutureExt, StreamExt};
use tokio::sync::mpsc;
use wireframe::{
    app::{Envelope, Handler, ResponseHandler, WireframeApp},
    client::ClientError,
    codec::{FrameCodec, LengthDelimitedFrameCodec},
    hooks::{ConnectionContext, WireframeProtocol},
    response::{FrameStream, Response},
    serializer::{BincodeSerializer, Serializer},
};
use wireframe_testing::{
    TestError,
    TestResult,
    client_pair::{WireframePair, spawn_wireframe_pair},
};

use super::{MAX_FRAME_LENGTH, Observations, SPAWNED_ROUTE, STREAM_ROUTE, UNIT_ROUTE};
use crate::stream_types::{CorrelationId, MessageId, Payload, StreamTestEnvelope};

#[path = "server_producers.rs"]
mod producers;

use producers::{ProducerHandles, abort_producers, retain_producer, run_with_producers};

/// Protocol that emits an id-zero terminator and records outbound frames.
struct TerminatingProtocol {
    /// Shared observations updated by the hooks.
    observations: Arc<Observations>,
    /// Correlation identifier the terminator carries.
    terminator_correlation: Option<CorrelationId>,
}

impl TerminatingProtocol {
    /// Build the protocol around a shared observation log.
    ///
    /// The adapter writes the frame the protocol returns unchanged, so
    /// `terminator_correlation` is what reaches the wire. `None` is the
    /// compatibility case: [`ResponseStream`] accepts an unstamped terminator,
    /// but one stamped for a different request is a correlation error.
    ///
    /// [`ResponseStream`]: wireframe::client::ResponseStream
    const fn new(
        observations: Arc<Observations>,
        terminator_correlation: Option<CorrelationId>,
    ) -> Self {
        Self {
            observations,
            terminator_correlation,
        }
    }
}

impl WireframeProtocol for TerminatingProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn before_send(&self, frame: &mut Self::Frame, _ctx: &mut ConnectionContext) {
        self.observations.record_send(frame);
    }

    fn stream_end_frame(&self, _ctx: &mut ConnectionContext) -> Option<Self::Frame> {
        // An unencodable terminator is treated as "no terminator"; the test
        // fixture envelope always encodes.
        terminator_frame(self.terminator_correlation).ok()
    }
}

/// Build the response handler that lazily yields three data frames.
fn streaming_handler() -> ResponseHandler<StreamTestEnvelope> {
    Arc::new(|_request: &StreamTestEnvelope, _| {
        Box::pin(async {
            let stream: FrameStream<Envelope, ()> = Box::pin(async_stream::try_stream! {
                for payload in [1_u8, 2, 3] {
                    yield Envelope::new(2, None, vec![payload]);
                }
            });
            Response::Stream(stream)
        })
    })
}

/// Send `payloads` through a response channel, stopping once the actor drops
/// the receiver.
async fn send_payloads(sender: mpsc::Sender<Envelope>, payloads: impl IntoIterator<Item = u8>) {
    for payload in payloads {
        if sender
            .send(Envelope::new(5, None, vec![payload]))
            .await
            .is_err()
        {
            return;
        }
    }
}

/// Build the response handler that streams frames from a spawned producer.
fn spawned_handler(producers: ProducerHandles) -> ResponseHandler<StreamTestEnvelope> {
    Arc::new(move |_request: &StreamTestEnvelope, _| {
        let handler_producers = ProducerHandles::clone(&producers);
        Box::pin(async move {
            let (sender, response) = Response::with_channel(4);
            let producer = tokio::spawn(send_payloads(sender, [7_u8, 8]));
            retain_producer(&handler_producers, producer);
            response
        })
    })
}

/// Build the unit handler that leaves the request payload unchanged.
fn echo_handler() -> Handler<StreamTestEnvelope> {
    Arc::new(|_request: &StreamTestEnvelope, _| Box::pin(async {}))
}

/// Build the application shared by the streaming scenarios.
fn build_app(
    observations: &Arc<Observations>,
    terminator_correlation: Option<CorrelationId>,
    producers: ProducerHandles,
) -> wireframe::Result<WireframeApp<BincodeSerializer, (), StreamTestEnvelope>> {
    let teardown_observations = Arc::clone(observations);
    WireframeApp::<BincodeSerializer, (), StreamTestEnvelope>::default()
        .route_response(STREAM_ROUTE, streaming_handler())?
        .route_response(SPAWNED_ROUTE, spawned_handler(producers))?
        .route(UNIT_ROUTE, echo_handler())?
        .with_protocol(TerminatingProtocol::new(
            Arc::clone(observations),
            terminator_correlation,
        ))
        .on_connection_setup(|_| async {})?
        .on_connection_teardown(move |()| {
            let teardown_state = Arc::clone(&teardown_observations);
            async move {
                teardown_state
                    .teardowns
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        })
}

/// A paired server, its producers, and an awaited shutdown path.
pub(crate) struct StreamingPair {
    /// Running paired server and its connected client.
    pub(crate) pair: WireframePair,
    /// Guarded producers spawned by the application's handlers.
    producers: ProducerHandles,
}

impl StreamingPair {
    /// Start a paired server sharing `observations` across connections.
    pub(crate) async fn start(
        observations: &Arc<Observations>,
        terminator_correlation: Option<CorrelationId>,
    ) -> TestResult<Self> {
        let producers = ProducerHandles::default();
        let factory_producers = ProducerHandles::clone(&producers);
        let factory_observations = Arc::clone(observations);
        let pair = spawn_wireframe_pair(
            move || {
                build_app(
                    &factory_observations,
                    terminator_correlation,
                    ProducerHandles::clone(&factory_producers),
                )
            },
            |builder| builder.max_frame_length(MAX_FRAME_LENGTH),
        )
        .await?;
        Ok(Self { pair, producers })
    }

    /// Send `request` and collect every data frame before the terminator.
    pub(crate) async fn collect_stream(
        &mut self,
        request: StreamTestEnvelope,
    ) -> TestResult<Vec<StreamTestEnvelope>> {
        let producers = ProducerHandles::clone(&self.producers);
        let pair = &mut self.pair;
        run_with_producers(producers, async move |_producers| {
            collect_stream(pair, request).await
        })
        .await
    }

    /// Send `request` and collect every data frame, plus the terminating error.
    pub(crate) async fn collect_stream_error(
        &mut self,
        request: StreamTestEnvelope,
    ) -> TestResult<(Vec<StreamTestEnvelope>, ClientError)> {
        collect_stream_error(&mut self.pair, request).await
    }

    /// Shut down the pair and abort any producer left by a failed body.
    async fn shutdown(&mut self) -> TestResult {
        let pair_result = self.pair.shutdown().await;
        let producer_result = abort_producers(&self.producers).await;
        pair_result?;
        producer_result
    }
}

/// Run one streaming scenario with awaited cleanup on every exit path.
///
/// The body may shut the pair down itself when it must assert observed
/// teardown after shutdown; shutdown is idempotent, so the outer cleanup is
/// still safe and also runs after an error or panic.
pub(crate) async fn run_streaming_case<R, F>(
    observations: &Arc<Observations>,
    terminator_correlation: Option<CorrelationId>,
    body: F,
) -> TestResult<R>
where
    F: AsyncFnOnce(&mut StreamingPair, &Arc<Observations>) -> TestResult<R>,
{
    let mut case = StreamingPair::start(observations, terminator_correlation).await?;
    let outcome = AssertUnwindSafe(async { body(&mut case, observations).await })
        .catch_unwind()
        .await;
    let cleanup = case.shutdown().await;
    match outcome {
        Ok(Ok(value)) => {
            cleanup?;
            Ok(value)
        }
        Ok(Err(error)) => {
            let _cleanup = cleanup;
            Err(error)
        }
        Err(payload) => {
            let _cleanup = cleanup;
            resume_unwind(payload);
        }
    }
}

/// Send `request` and collect every data frame before the terminator.
async fn collect_stream(
    pair: &mut WireframePair,
    request: StreamTestEnvelope,
) -> TestResult<Vec<StreamTestEnvelope>> {
    let client = pair.client_mut()?;
    let mut stream = client.call_streaming::<StreamTestEnvelope>(request).await?;
    let mut frames = Vec::new();
    while let Some(frame) = stream.next().await {
        frames.push(frame?);
    }
    Ok(frames)
}

/// Send `request` and collect every data frame, plus the terminating error.
async fn collect_stream_error(
    pair: &mut WireframePair,
    request: StreamTestEnvelope,
) -> TestResult<(Vec<StreamTestEnvelope>, ClientError)> {
    let client = pair.client_mut()?;
    let mut stream = client.call_streaming::<StreamTestEnvelope>(request).await?;
    let mut frames = Vec::new();
    loop {
        match stream.next().await {
            Some(Ok(frame)) => frames.push(frame),
            Some(Err(error)) => return Ok((frames, error)),
            None => return Err(TestError::Msg("stream ended before the mismatch".into())),
        }
    }
}

/// Build a request for `route` carrying `correlation`.
pub(crate) fn request_for(route: u32, correlation: Option<CorrelationId>) -> StreamTestEnvelope {
    correlation.map_or_else(
        || StreamTestEnvelope {
            id: MessageId::new(route),
            correlation_id: None,
            payload: Payload::new(Vec::new()),
        },
        |request_correlation| {
            StreamTestEnvelope::data(
                MessageId::new(route),
                request_correlation,
                Payload::new(Vec::new()),
            )
        },
    )
}

/// Serialize the id-zero terminator this protocol emits.
pub(crate) fn terminator_bytes(correlation: Option<CorrelationId>) -> TestResult<Vec<u8>> {
    let terminator = correlation.map_or_else(
        StreamTestEnvelope::terminator_without_correlation,
        StreamTestEnvelope::terminator,
    );
    terminator
        .serialize_to_bytes()
        .map(|bytes| bytes.to_vec())
        .map_err(|error| TestError::Msg(format!("serialize terminator: {error}")))
}

/// Build the exact wire frame the protocol returns as its terminator.
///
/// The adapter writes this frame unchanged, so the recorded bytes and the
/// decoded expectations both derive from this single definition.
fn terminator_frame(
    correlation: Option<CorrelationId>,
) -> Result<Bytes, Box<dyn std::error::Error + Send + Sync>> {
    let payload = terminator_bytes(correlation)?;
    Ok(LengthDelimitedFrameCodec::new(MAX_FRAME_LENGTH).wrap_payload(Bytes::from(payload)))
}

/// Decode a recorded outbound frame into the envelope that produced it.
pub(crate) fn decode_recorded(frame: &[u8]) -> TestResult<Envelope> {
    BincodeSerializer
        .deserialize::<Envelope>(frame)
        .map(|(envelope, _)| envelope)
        .map_err(|error| TestError::Msg(format!("decode recorded frame: {error}")))
}
