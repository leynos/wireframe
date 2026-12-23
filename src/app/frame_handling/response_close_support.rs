//! Fixtures shared by the reply-close test modules.
//!
//! The close-selection tests and the replacement-delivery tests both need an
//! attached close control, an actor whose push queues stay open, and a
//! recording sink. The harness builds that wiring once so a change to close
//! attachment or actor construction has one place to make.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use bytes::Bytes;
use futures::Sink;
use rstest::fixture;
use tokio_util::sync::CancellationToken;

use super::ResponseContext;
use crate::{
    app::{ConnectionView, Envelope, codec_driver::FramePipeline},
    close::CloseControl,
    codec::LengthDelimitedFrameCodec,
    connection::{ConnectionActor, ConnectionChannels, UntrackedActorInit},
    hooks::{ConnectionContext, ErasedProtocolError, ProtocolHooks},
    push::PushQueues,
    serializer::BincodeSerializer,
};

/// The response context and transport the close tests drive.
pub(super) struct CloseHarness {
    /// Close control the actor and the test share.
    pub(super) close_control: Arc<CloseControl>,
    /// Actor that installs and drives the reply.
    pub(super) actor: ConnectionActor<Envelope, ErasedProtocolError, Bytes>,
    /// Sink that records every frame the prepared path writes.
    pub(super) sink: RecordingSink,
    /// Pipeline applying fragmentation, hooks, and metrics.
    pub(super) pipeline: FramePipeline<Bytes>,
    /// Codec wrapping reply payloads.
    pub(super) codec: LengthDelimitedFrameCodec,
    /// Serializer converting envelopes into payloads.
    pub(super) serializer: BincodeSerializer,
    /// View the reply path carries; a detached view is enough for these
    /// delivery-span assertions.
    pub(super) connection: ConnectionView<'static>,
}

impl CloseHarness {
    /// Build an attached actor and its recording transport.
    ///
    /// The queues stay open for the harness's lifetime, so a reply that
    /// pushes a frame is not refused by a closed lane.
    pub(super) fn new(pipeline: FramePipeline<Bytes>) -> Self {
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
        Self {
            close_control,
            actor,
            sink: RecordingSink::default(),
            pipeline,
            codec: LengthDelimitedFrameCodec::new(1024),
            serializer: BincodeSerializer,
            connection: ConnectionView::detached(),
        }
    }

    /// Borrow the harness as the response context delivering one reply.
    pub(super) fn context(
        &mut self,
    ) -> ResponseContext<'_, BincodeSerializer, RecordingSink, LengthDelimitedFrameCodec> {
        ResponseContext {
            serializer: &self.serializer,
            sink: &mut self.sink,
            pipeline: &mut self.pipeline,
            codec: &self.codec,
            actor: &mut self.actor,
            connection: &self.connection,
        }
    }
}

/// A harness whose pipeline has no fragmentation or hooks.
///
/// The pipeline is bound first because `#[fixture]`'s expansion trips the
/// single-expression brace lint on a one-line body.
#[fixture]
pub(super) fn close_harness() -> CloseHarness {
    let pipeline: FramePipeline<Bytes> = FramePipeline::new(None);
    CloseHarness::new(pipeline)
}

/// Sink that records every frame the prepared path writes.
#[derive(Default)]
pub(super) struct RecordingSink {
    /// Frames written, in order.
    pub(super) frames: Vec<Bytes>,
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
