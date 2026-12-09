//! The close deadline is checked after the protocol hook, before the send.
//!
//! A push batch checks the deadline before it starts a write. The write's
//! first poll then runs the synchronous `before_send` hook, which can consume
//! the rest of the window; the deadline must therefore be checked again
//! immediately after the hook and before the transport send. A frame the hook
//! prepared past the deadline is close output, not an I/O error: it is
//! discarded and never reaches the sink.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use futures::Sink;

use super::super::PushTransport;
use crate::{
    app::{PushWriteDiagnostics, codec_driver::FramePipeline},
    codec::LengthDelimitedFrameCodec,
    hooks::{ConnectionContext, CustomProtocolHooks, ErasedProtocolError},
    serializer::BincodeSerializer,
};

/// How long the hook takes, well past the deadline the discard case uses.
const SLOW_HOOK: Duration = Duration::from_millis(50);
/// Deadline used by the discard case, far shorter than the hook.
const SHORT_DEADLINE: Duration = Duration::from_millis(5);
/// Deadline used by the accepted case, far longer than the hook.
const LONG_DEADLINE: Duration = Duration::from_secs(30);

/// Sink that records every frame the transport accepts.
#[derive(Default)]
struct RecordingSink {
    /// Frames accepted, in write order.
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

/// Write one frame through a hook that sleeps for [`SLOW_HOOK`].
///
/// Returns whether the frame reached the sink.
async fn write_with_slow_hook(deadline: Duration) -> (bool, Vec<Bytes>) {
    let mut sink = RecordingSink::default();
    let hooks: CustomProtocolHooks<Bytes, ErasedProtocolError> = CustomProtocolHooks {
        before_send: Some(Box::new(
            |_frame: &mut Bytes, _ctx: &mut ConnectionContext| {
                std::thread::sleep(SLOW_HOOK);
            },
        )),
        ..CustomProtocolHooks::default()
    };
    let mut pipeline: FramePipeline<Bytes> = FramePipeline::with_hooks(None, hooks.into());
    let serializer = BincodeSerializer;
    let codec = LengthDelimitedFrameCodec::new(1024);
    let mut transport = PushTransport {
        serializer: &serializer,
        codec: &codec,
        sink: &mut sink,
        pipeline: &mut pipeline,
        diagnostics: PushWriteDiagnostics::new(None, None),
    };
    let at = tokio::time::Instant::now() + deadline;
    let sent = transport
        .write_before_close(Bytes::from_static(b"farewell"), Some(at))
        .await
        .expect("a discarded frame is not a transport error");
    (sent, sink.frames)
}

/// A frame whose hook returns after the deadline is discarded, not written.
#[tokio::test]
async fn a_frame_prepared_past_the_close_deadline_is_discarded() {
    let (sent, frames) = write_with_slow_hook(SHORT_DEADLINE).await;

    assert!(
        !sent,
        "the boundary check must report the frame as close output"
    );
    assert!(
        frames.is_empty(),
        "a frame prepared past the deadline must not reach the transport"
    );
}

/// A frame whose hook returns before the deadline is still written.
#[tokio::test]
async fn a_frame_prepared_before_the_close_deadline_is_written() {
    let (sent, frames) = write_with_slow_hook(LONG_DEADLINE).await;

    assert!(sent, "a frame prepared in time must be written");
    assert_eq!(
        frames,
        vec![Bytes::from_static(b"farewell")],
        "the prepared frame must reach the transport unchanged"
    );
}
