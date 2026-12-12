//! The close deadline is checked after the protocol hook, before the send.
//!
//! A push batch checks the deadline before it starts a write. The write's
//! first poll then runs the synchronous `before_send` hook, while a server
//! drain can be requested from another task. The deadline and the clock are
//! therefore re-read immediately after the hook and before the transport send:
//! a frame prepared past a deadline that did not exist when the batch started
//! is close output, not an I/O error, and never reaches the sink.

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use futures::Sink;
use tokio_util::sync::CancellationToken;

use super::{super::PushTransport, build_actor};
use crate::{
    app::{
        PushWriteDiagnostics,
        codec_driver::FramePipeline,
        inbound_handler::close_drain::{CloseDeadline, write_accepted_pushes},
    },
    close::{CloseControl, CloseMode, DrainSignal},
    codec::LengthDelimitedFrameCodec,
    hooks::{CustomProtocolHooks, ErasedProtocolError},
    serializer::BincodeSerializer,
};

/// Connection deadline used by cases that are not testing expiry.
const CONNECTION_DEADLINE: Duration = Duration::from_secs(30);
/// How long the hook takes, well past the short deadline used by one case.
const SLOW_HOOK: Duration = Duration::from_millis(50);
/// Deadline that the slow hook crosses.
const SHORT_DEADLINE: Duration = Duration::from_millis(5);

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

/// What the boundary wrote for one close-deadline case.
struct BoundaryResult {
    /// Whether every frame reached the sink.
    sent: bool,
    /// Frames the sink accepted.
    frames: Vec<Bytes>,
}

/// Run the close drain over one queued frame.
///
/// The connection control is already draining under `deadline`, and `drain`
/// is requested by the case or by its hook.
async fn drain_one_frame(
    close: &CloseControl,
    drain: &DrainSignal,
    hooks: CustomProtocolHooks<Bytes, ErasedProtocolError>,
) -> BoundaryResult {
    let shutdown = CancellationToken::new();
    let (mut actor, handle) = build_actor(&shutdown).expect("the actor builds");
    handle
        .push_high_priority(Bytes::from_static(b"farewell"))
        .await
        .expect("the lane accepts one frame");
    let mut sink = RecordingSink::default();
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
    let sent = write_accepted_pushes(
        &mut transport,
        &mut actor,
        &shutdown,
        CloseDeadline::new(close, drain),
    )
    .await
    .expect("a close discard is not a transport error");
    BoundaryResult {
        sent,
        frames: sink.frames,
    }
}

/// A connection draining under `deadline`, attached to its task.
fn draining_connection(deadline: Duration) -> CloseControl {
    let close = CloseControl::new();
    close.attach();
    close
        .request(CloseMode::graceful(deadline))
        .expect("the attached control accepts a close");
    close
}

/// A drain requested by the hook shortens the write's own boundary.
///
/// The connection's deadline is far away when the batch starts; the hook
/// requests a zero server drain. Without the post-hook re-read the stale
/// snapshot would let the ready sink take the frame.
#[tokio::test]
async fn a_drain_requested_during_the_hook_discards_the_frame() {
    let close = draining_connection(CONNECTION_DEADLINE);
    let drain = DrainSignal::default();
    let hook_drain = drain.clone();
    let hooks: CustomProtocolHooks<Bytes, ErasedProtocolError> = CustomProtocolHooks {
        before_send: Some(Box::new(move |_frame, _ctx| {
            hook_drain.request(Duration::ZERO);
        })),
        ..CustomProtocolHooks::default()
    };

    let result = drain_one_frame(&close, &drain, hooks).await;

    assert!(
        !result.sent,
        "the frame prepared past the new drain deadline must be discarded"
    );
    assert!(
        result.frames.is_empty(),
        "a discarded frame must not reach the transport"
    );
}

/// An immediate escalation during the hook discards the remaining frames.
///
/// An abort has no deadline, so the deadline checks alone would let a ready
/// sink take the frame; the post-hook abort check must stop the drain.
#[tokio::test]
async fn an_immediate_escalation_during_the_hook_discards_the_frame() {
    let close = Arc::new(CloseControl::new());
    close.attach();
    close
        .request(CloseMode::graceful(CONNECTION_DEADLINE))
        .expect("the attached control accepts a close");
    let drain = DrainSignal::default();
    let hook_close = Arc::clone(&close);
    let hooks: CustomProtocolHooks<Bytes, ErasedProtocolError> = CustomProtocolHooks {
        before_send: Some(Box::new(move |_frame, _ctx| {
            hook_close
                .request(CloseMode::Immediate)
                .expect("the attached control accepts an abort");
        })),
        ..CustomProtocolHooks::default()
    };

    #[cfg(feature = "metrics")]
    let recorder = metrics_util::debugging::DebuggingRecorder::new();
    #[cfg(feature = "metrics")]
    let snapshotter = recorder.snapshotter();
    let result = {
        #[cfg(feature = "metrics")]
        let _recorder = ::metrics::set_default_local_recorder(&recorder);
        drain_one_frame(&close, &drain, hooks).await
    };

    assert!(
        !result.sent,
        "an abort accepted during the hook must discard the frame"
    );
    assert!(
        result.frames.is_empty(),
        "an aborted drain must not reach the transport"
    );
    #[cfg(feature = "metrics")]
    {
        let rows: Vec<_> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .map(|(key, _, _, value)| (key, value))
            .collect();
        assert!(
            crate::app::inbound_handler::connection_preemption_tests::counter_with_label(
                &rows,
                crate::metrics::PUSH_WRITES_ABANDONED,
                "reason",
                "close_immediate"
            ),
            "the aborted frames must be counted as an immediate close"
        );
    }
}

/// A server drain that was already earlier than the connection bounds the write.
#[tokio::test]
async fn an_earlier_server_deadline_discards_the_frame() {
    let close = draining_connection(CONNECTION_DEADLINE);
    let drain = DrainSignal::default();
    let _ = drain.request(Duration::ZERO);
    let hooks = CustomProtocolHooks::<Bytes, ErasedProtocolError>::default();

    let result = drain_one_frame(&close, &drain, hooks).await;

    assert!(
        !result.sent,
        "the earlier server deadline must stop the write"
    );
    assert!(
        result.frames.is_empty(),
        "a frame past the server deadline must not reach the transport"
    );
}

/// A frame prepared past the connection's own deadline is discarded.
#[tokio::test]
async fn a_frame_prepared_past_the_connection_deadline_is_discarded() {
    let close = draining_connection(SHORT_DEADLINE);
    let drain = DrainSignal::default();
    let hooks: CustomProtocolHooks<Bytes, ErasedProtocolError> = CustomProtocolHooks {
        before_send: Some(Box::new(|_frame, _ctx| {
            std::thread::sleep(SLOW_HOOK);
        })),
        ..CustomProtocolHooks::default()
    };

    let result = drain_one_frame(&close, &drain, hooks).await;

    assert!(!result.sent, "the post-hook check must discard the frame");
    assert!(
        result.frames.is_empty(),
        "a frame prepared past the deadline must not reach the transport"
    );
}

/// A frame prepared before every deadline is still written.
#[tokio::test]
async fn a_frame_prepared_before_the_deadline_is_written() {
    let close = draining_connection(CONNECTION_DEADLINE);
    let drain = DrainSignal::default();
    let ran = Arc::new(AtomicBool::new(false));
    let marker = Arc::clone(&ran);
    let hooks: CustomProtocolHooks<Bytes, ErasedProtocolError> = CustomProtocolHooks {
        before_send: Some(Box::new(move |_frame, _ctx| {
            marker.store(true, Ordering::SeqCst);
        })),
        ..CustomProtocolHooks::default()
    };

    let result = drain_one_frame(&close, &drain, hooks).await;

    assert!(result.sent, "a frame prepared in time must be written");
    assert_eq!(
        result.frames,
        vec![Bytes::from_static(b"farewell")],
        "the prepared frame must reach the transport unchanged"
    );
    assert!(ran.load(Ordering::SeqCst), "the hook must have run");
}
