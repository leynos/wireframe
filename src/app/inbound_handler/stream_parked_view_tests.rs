//! Both parked dispatch paths hand their consumer the connection view.
//!
//! The integration test in `tests/connection_view/parked.rs` proves the live
//! path, but only after the connection loop happens to park the messages
//! behind a live body. These cases call [`dispatch_parked`] directly with a
//! known view, so each path's use of `DispatchHandles::ctx.connection` is
//! exercised deterministically: the parked buffered route reads the view from
//! `ServiceRequest::connection`, and the parked streaming handler receives it
//! as its argument. The expected identifier and lent state are asserted, so a
//! detached or swapped view fails.

use std::{
    collections::HashMap,
    convert::Infallible,
    io,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use futures::{Sink, StreamExt};
use tokio_util::sync::CancellationToken;

use super::{ParkedMessage, ParkedQueue, dispatch_parked};
use crate::{
    app::{
        BudgetBytes,
        ConnectionView,
        Envelope,
        MemoryBudgets,
        StreamingHandler,
        codec_driver::FramePipeline,
        inbound_handler::{stream_handles::DispatchHandles, stream_types::DispatchContext},
    },
    connection::{ConnectionActor, ConnectionChannels, UntrackedActorInit},
    hooks::{ConnectionContext, ProtocolHooks},
    middleware::{HandlerService, Service, ServiceRequest, ServiceResponse},
    push::PushQueues,
    request::{QueuedBytes, RequestParts},
    serializer::BincodeSerializer,
    session::ConnectionId,
    test_helpers::frame_codec::{TestCodec, TestFrame},
};

/// Route identifier the parked buffered message is addressed to.
const BUFFERED_ROUTE: u32 = 9;
/// Route identifier the parked streaming message is addressed to.
const STREAM_ROUTE: u32 = 10;
/// Identifier the view under test reports.
const CONNECTION: u64 = 7;
/// Setup token the view under test lends.
const TOKEN: u64 = 42;

/// Setup value lent through the view.
struct Session {
    /// Value distinguishing this connection's setup from any other.
    token: u64,
}

/// What a consumer read from the view.
type Seen = Arc<Mutex<Option<(u64, u64)>>>;

/// Record the identifier and setup token a connection view reports.
fn observe(seen: &Seen, connection: &ConnectionView<'_>) {
    let id = connection
        .connection_id()
        .map_or(0, |connection_id| connection_id.as_u64());
    let token = connection
        .state::<Session>()
        .map_or(0, |session| session.token);
    *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some((id, token));
}

/// Buffered service that records the view its request carries.
struct RecordingService {
    /// Values the service read.
    seen: Seen,
}

#[async_trait]
impl Service for RecordingService {
    type Error = Infallible;

    async fn call(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        observe(&self.seen, request.connection());
        Ok(ServiceResponse::new(Vec::new(), None))
    }
}

/// Streaming handler that records the view it receives.
fn recording_stream(seen: Seen) -> StreamingHandler {
    Arc::new(move |_parts, mut body, connection| {
        let reported = Arc::clone(&seen);
        Box::pin(async move {
            while body.next().await.is_some() {}
            observe(&reported, &connection);
            Some(Bytes::from_static(b"ok"))
        })
    })
}

/// A sink that discards every frame, standing in for the transport.
struct DiscardSink;

impl Sink<TestFrame> for DiscardSink {
    type Error = io::Error;

    fn poll_ready(
        self: Pin<&mut Self>,
        _cx: &mut TaskContext<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, _item: TestFrame) -> Result<(), Self::Error> { Ok(()) }

    fn poll_flush(
        self: Pin<&mut Self>,
        _cx: &mut TaskContext<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: Pin<&mut Self>,
        _cx: &mut TaskContext<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
}

/// Budgets generous enough for the parked messages under test.
fn budgets() -> MemoryBudgets {
    let limit =
        BudgetBytes::new(std::num::NonZeroUsize::new(4096).expect("the test budget is non-zero"));
    MemoryBudgets::new(limit, limit, limit)
}

/// Dispatch one message of each parked shape through `handles`.
async fn dispatch_both_shapes(
    handles: &mut DispatchHandles<'_, BincodeSerializer, Envelope, DiscardSink, TestCodec>,
) -> io::Result<()> {
    let parked = ParkedQueue::new();
    dispatch_parked(
        ParkedMessage::Envelope(Envelope::new(BUFFERED_ROUTE, None, Vec::new())),
        &parked,
        handles.reborrow(),
    )
    .await?;
    dispatch_parked(
        ParkedMessage::Stream {
            parts: RequestParts::new(STREAM_ROUTE, None, Vec::new()),
            body: Bytes::from_static(b"body"),
        },
        &parked,
        handles.reborrow(),
    )
    .await
    .map(|_dispatch| ())
}

/// Run both parked paths against a view that names connection 7 with token 42.
async fn dispatch_both() -> ((u64, u64), (u64, u64)) {
    let session = Session { token: TOKEN };
    let view = ConnectionView::detached()
        .with_connection_id(ConnectionId::new(CONNECTION))
        .with_lent_state(Some(&session));
    let buffered_seen: Seen = Arc::new(Mutex::new(None));
    let stream_seen: Seen = Arc::new(Mutex::new(None));

    let mut routes: HashMap<u32, HandlerService<Envelope>> = HashMap::new();
    routes.insert(
        BUFFERED_ROUTE,
        HandlerService::from_service(
            BUFFERED_ROUTE,
            RecordingService {
                seen: Arc::clone(&buffered_seen),
            },
        ),
    );
    let mut streaming_routes: HashMap<u32, StreamingHandler> = HashMap::new();
    streaming_routes.insert(STREAM_ROUTE, recording_stream(Arc::clone(&stream_seen)));

    let serializer = BincodeSerializer;
    let codec = TestCodec::new(1024);
    let ctx = DispatchContext {
        connection: view,
        routes: &routes,
        streaming_routes: &streaming_routes,
        fallback: None,
        serializer: &serializer,
        codec: &codec,
        message_assembler: None,
        effective_budgets: budgets(),
        read_timeout_ms: 0,
    };
    let mut assembly = None;
    let mut pipeline: FramePipeline<TestFrame> = FramePipeline::new(None);
    let mut sink = DiscardSink;
    let (queues, handle) = PushQueues::<TestFrame>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .expect("the test capacities are valid");
    let mut actor = ConnectionActor::new_untracked(UntrackedActorInit {
        channels: ConnectionChannels::new(queues, handle),
        response: None,
        shutdown: CancellationToken::new(),
        hooks: ProtocolHooks::default(),
        ctx: ConnectionContext::default(),
    });
    let close = crate::close::CloseControl::new();
    let mut handles = DispatchHandles {
        assembly: &mut assembly,
        pipeline: &mut pipeline,
        sink: &mut sink,
        actor: &mut actor,
        queued: QueuedBytes::new(),
        ctx: &ctx,
        wait: Duration::from_secs(1),
        close: &close,
    };

    dispatch_both_shapes(&mut handles)
        .await
        .expect("both parked messages dispatch");
    let read = |seen: &Seen| {
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .expect("the consumer read the view")
    };
    (read(&buffered_seen), read(&stream_seen))
}

/// Both parked paths read the view from the handles they are given.
#[tokio::test]
async fn both_parked_paths_hand_their_consumer_the_connection_view() {
    let expected = (CONNECTION, TOKEN);
    let (buffered, streamed) = dispatch_both().await;

    assert_eq!(
        buffered, expected,
        "the parked buffered route must read its own connection view"
    );
    assert_eq!(
        streamed, expected,
        "the parked streaming handler must receive its own connection view"
    );
}
