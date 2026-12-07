//! The close a delivered reply applies, including after a replacement.
//!
//! Middleware can replace a handler's response, which discards its deferred
//! body. The handler's close must still apply, with the deadline it stated.
//! The last cases drive `forward_response` through a middleware service, so
//! the selection is exercised on the real path, not only as a unit.

use std::{
    convert::Infallible,
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use async_trait::async_trait;
use bytes::Bytes;
use futures::Sink;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{
    ResponseContext,
    forward_response,
    response::effective_reply_close,
    response_close::ReplyClose,
};
use crate::{
    app::{Envelope, Packet, ResponseHandler, Route, codec_driver::FramePipeline},
    close::{CloseControl, CloseMode},
    codec::LengthDelimitedFrameCodec,
    connection::{ConnectionActor, ConnectionChannels, UntrackedActorInit},
    hooks::{ConnectionContext, ErasedProtocolError, ProtocolHooks},
    middleware::{HandlerService, Service, ServiceRequest, ServiceResponse},
    push::PushQueues,
    response::Response,
    serializer::BincodeSerializer,
};

/// The close a delivered reply asks for wins over the handler's.
#[test]
fn a_delivered_close_wins() {
    let started = Instant::now();
    let finished = started + std::time::Duration::from_secs(1);
    let handler = Some((
        CloseMode::Immediate,
        started + std::time::Duration::from_secs(9),
    ));
    let close = effective_reply_close(
        Some(CloseMode::graceful(std::time::Duration::from_secs(5))),
        handler,
        Some(started),
        finished,
    );
    assert_eq!(
        close.mode(),
        Some(CloseMode::graceful(std::time::Duration::from_secs(5)))
    );
    assert_eq!(close.started(), started);
}

/// A replacement keeps the handler's close, whatever mode it asked for.
#[rstest::rstest]
#[case::immediate(CloseMode::Immediate)]
#[case::graceful(CloseMode::graceful(std::time::Duration::from_secs(5)))]
fn a_replacement_keeps_the_handlers_close(#[case] mode: CloseMode) {
    let started = Instant::now();
    let finished = started + std::time::Duration::from_secs(1);
    let close = effective_reply_close(None, Some((mode, started)), Some(started), finished);
    assert_eq!(close.mode(), Some(mode));
    assert_eq!(close.started(), started);
}

/// With no close anywhere, delivery is plain and starts at the chain's end.
#[test]
fn no_close_uses_the_completion_instant() {
    let finished = Instant::now();
    let close = effective_reply_close(None, None, None, finished);
    assert_eq!(close.mode(), None);
    assert_eq!(close.started(), finished);
}

#[test]
fn the_helper_is_constructible_from_a_delivered_mode() {
    let close = ReplyClose::new(None, Instant::now());
    assert_eq!(close.mode(), None);
}

/// Sink that records every frame the prepared path writes.
#[derive(Default)]
struct RecordingSink {
    /// Frames written, in order.
    frames: Vec<Bytes>,
}

impl Sink<Bytes> for RecordingSink {
    type Error = io::Error;

    fn poll_ready(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, item: Bytes) -> Result<(), Self::Error> {
        self.get_mut().frames.push(item);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
}

/// Middleware that calls a route and then replaces its response.
///
/// `delay` yields once before replacing, which models middleware that awaits
/// something after the handler has returned.
struct Replacing<S> {
    /// Wrapped route service.
    inner: S,
    /// Whether to yield before returning the replacement.
    delay: bool,
}

#[async_trait]
impl<S> Service for Replacing<S>
where
    S: Service<Error = Infallible> + Send + Sync,
{
    type Error = Infallible;

    async fn call(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        let _handler_reply = self.inner.call(request).await?;
        if self.delay {
            tokio::task::yield_now().await;
        }
        Ok(ServiceResponse::new(vec![b'R'], None))
    }
}

/// A route handler that replies and asks for `mode`.
fn closing_handler(mode: CloseMode) -> ResponseHandler<Envelope, ErasedProtocolError> {
    Arc::new(move |request: &Envelope, _| {
        let id = request.id();
        Box::pin(
            async move { Response::Single(Envelope::new(id, None, vec![b'H'])).close_after(mode) },
        )
    })
}

/// What one replacement exchange observed.
struct ReplacementClose {
    /// Frames the sink received.
    frames: Vec<Bytes>,
    /// The drain deadline the actor recorded, if any.
    deadline: Option<Instant>,
    /// Whether any close was requested.
    is_closing: bool,
}

/// Drive one response through a replacing middleware and report what closed.
async fn replacement_close(delay: bool, mode: CloseMode) -> ReplacementClose {
    let close_control = Arc::new(CloseControl::new());
    close_control.attach();
    let (queues, handle) = PushQueues::<Bytes>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .expect("the queues build");
    let mut actor = ConnectionActor::<Envelope, ErasedProtocolError, Bytes>::new_untracked(
        UntrackedActorInit {
            channels: ConnectionChannels::new(queues, handle),
            response: None,
            shutdown: CancellationToken::new(),
            hooks: ProtocolHooks::default(),
            ctx: ConnectionContext::default(),
        },
    );
    actor.set_close_control(Arc::clone(&close_control));

    let route =
        HandlerService::<Envelope>::from_owned_route(7, Route::Response(closing_handler(mode)));
    let service = HandlerService::<Envelope>::from_service(
        7,
        Replacing {
            inner: route,
            delay,
        },
    );

    let mut sink = RecordingSink::default();
    let mut pipeline: FramePipeline<Bytes> = FramePipeline::new(None);
    let codec = LengthDelimitedFrameCodec::new(1024);
    let serializer = BincodeSerializer;
    let ctx = ResponseContext {
        serializer: &serializer,
        sink: &mut sink,
        pipeline: &mut pipeline,
        codec: &codec,
        actor: &mut actor,
        connection: &crate::app::ConnectionView::detached(),
    };
    forward_response(Envelope::new(7, Some(3), vec![1]), &service, ctx)
        .await
        .expect("the replacement is delivered");
    ReplacementClose {
        frames: sink.frames,
        deadline: close_control.drain_deadline(),
        is_closing: close_control.is_closing(),
    }
}

/// A replacement keeps the handler's close, whatever its mode and timing.
#[rstest::rstest]
#[case::same_poll_graceful(false, CloseMode::graceful(std::time::Duration::from_secs(5)))]
#[case::same_poll_immediate(false, CloseMode::Immediate)]
#[case::delayed_graceful(true, CloseMode::graceful(std::time::Duration::from_secs(5)))]
#[case::delayed_immediate(true, CloseMode::Immediate)]
#[tokio::test]
async fn a_replacement_delivers_and_keeps_the_handlers_close(
    #[case] delay: bool,
    #[case] mode: CloseMode,
) {
    let observed = replacement_close(delay, mode).await;
    assert_eq!(observed.frames.len(), 1, "only the replacement is written");
    assert!(
        observed
            .frames
            .first()
            .is_some_and(|frame| frame.contains(&b'R')),
        "the replacement's bytes are delivered"
    );
    assert!(
        observed.is_closing,
        "the handler's close still applies to the replacement"
    );
    match mode {
        CloseMode::Graceful { .. } => assert!(
            observed.deadline.is_some(),
            "a graceful close keeps the handler's deadline"
        ),
        CloseMode::Immediate => assert!(
            observed.deadline.is_none(),
            "an immediate close records no deadline"
        ),
    }
}
