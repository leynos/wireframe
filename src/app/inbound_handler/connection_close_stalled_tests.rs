//! Writer-level coverage for a stalled graceful-drain write.
//!
//! The end-to-end drain/stop test cannot prove that the writer was polled
//! before the stop: the stop ends the whole connection either way. These cases
//! drive `write_accepted_pushes` directly, so the write is provably pending
//! while neither bound has fired and the same future reports its bound.

#![forbid(unsafe_code)]

/// Which bound ends a stalled graceful-drain write.
#[derive(Clone, Copy)]
enum DrainBound {
    /// The server stop token.
    Stop,
    /// The close deadline.
    Deadline,
}

/// Sink that never accepts a frame.
struct StalledSink;

impl futures::Sink<bytes::Bytes> for StalledSink {
    type Error = std::io::Error;

    fn poll_ready(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Pending
    }

    fn start_send(self: std::pin::Pin<&mut Self>, _item: bytes::Bytes) -> Result<(), Self::Error> {
        Ok(())
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Pending
    }

    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// An actor, push handle, and stop token for a stalled-write case.
type StalledRig = (
    crate::connection::ConnectionActor<
        crate::app::Envelope,
        crate::hooks::ErasedProtocolError,
        bytes::Bytes,
    >,
    crate::push::PushHandle<bytes::Bytes>,
    tokio_util::sync::CancellationToken,
);

fn stalled_actor() -> Result<StalledRig, crate::push::PushConfigError> {
    use crate::{
        connection::{ConnectionChannels, UntrackedActorInit},
        hooks::{ConnectionContext, ProtocolHooks},
        push::PushQueues,
    };

    let (queues, handle) = PushQueues::<bytes::Bytes>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()?;
    let shutdown = tokio_util::sync::CancellationToken::new();
    let actor = crate::connection::ConnectionActor::<
        crate::app::Envelope,
        crate::hooks::ErasedProtocolError,
        bytes::Bytes,
    >::new_untracked(UntrackedActorInit {
        channels: ConnectionChannels::new(queues, handle.clone()),
        response: None,
        shutdown: shutdown.clone(),
        hooks: ProtocolHooks::default(),
        ctx: ConnectionContext::default(),
    });
    Ok((actor, handle, shutdown))
}

/// Whether the abandonment counter was recorded under `reason`.
#[cfg(feature = "metrics")]
fn counted_with_reason(snapshotter: &metrics_util::debugging::Snapshotter, reason: &str) -> bool {
    use metrics_util::debugging::DebugValue;

    use crate::metrics::PUSH_WRITES_ABANDONED;

    fn has_reason(key: &metrics_util::CompositeKey, reason: &str) -> bool {
        key.key()
            .labels()
            .any(|label| label.key() == "reason" && label.value() == reason)
    }

    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .any(|(key, _, _, value)| {
            key.key().name() == PUSH_WRITES_ABANDONED
                && has_reason(&key, reason)
                && matches!(value, DebugValue::Counter(n) if n >= 1)
        })
}

/// A stalled drain write ends only at its bound and reports the deadline.
///
/// This is the writer-level checkpoint the end-to-end drain/stop test cannot
/// provide: the write is provably pending while neither bound has fired, and
/// the same future reports abandonment once its bound does. The deadline case
/// also checks that the discarded frame is counted under `close_deadline`.
#[rstest::rstest]
#[case::stop(DrainBound::Stop)]
#[case::deadline(DrainBound::Deadline)]
#[tokio::test]
async fn a_stalled_drain_write_reports_its_bound(#[case] bound: DrainBound) {
    let (mut actor, handle, shutdown) = stalled_actor().expect("the queues build");
    handle
        .push_high_priority(bytes::Bytes::from_static(b"queued"))
        .await
        .expect("the lane has room");

    let mut sink = StalledSink;
    let serializer = crate::serializer::BincodeSerializer;
    let codec = crate::codec::LengthDelimitedFrameCodec::new(1024);
    let mut pipeline = crate::app::codec_driver::FramePipeline::<bytes::Bytes>::new(None);
    let mut transport = super::push_service::PushTransport {
        serializer: &serializer,
        codec: &codec,
        sink: &mut sink,
        pipeline: &mut pipeline,
        diagnostics: crate::app::PushWriteDiagnostics::new(
            actor.connection_id(),
            actor.peer_addr(),
        ),
    };

    let deadline = matches!(bound, DrainBound::Deadline).then(tokio::time::Instant::now);
    let write = super::connection_close::write_accepted_pushes(
        &mut transport,
        &mut actor,
        &shutdown,
        deadline,
    );
    tokio::pin!(write);

    #[cfg(feature = "metrics")]
    let recorder = metrics_util::debugging::DebuggingRecorder::new();
    #[cfg(feature = "metrics")]
    let snapshotter = recorder.snapshotter();

    if matches!(bound, DrainBound::Stop) {
        assert!(
            futures::poll!(write.as_mut()).is_pending(),
            "the drain must stay blocked while its token is uncancelled"
        );
        shutdown.cancel();
    }

    {
        #[cfg(feature = "metrics")]
        let _recorder = ::metrics::set_default_local_recorder(&recorder);
        assert!(
            matches!(
                futures::poll!(write.as_mut()),
                std::task::Poll::Ready(Ok(false))
            ),
            "the bound must abandon the pending write"
        );
    }

    if matches!(bound, DrainBound::Deadline) {
        #[cfg(feature = "metrics")]
        assert!(
            counted_with_reason(&snapshotter, "close_deadline"),
            "the deadline must count its discarded frame"
        );
    }
}

/// Which close preempts the loop in the outer-path case.
#[derive(Clone, Copy)]
enum PreemptionKind {
    /// An expired graceful deadline.
    Deadline,
    /// An immediate close.
    Immediate,
}

/// A preempting close reports queued frames under its actual cause.
///
/// The writer is never polled here: the loop future stays pending, so only the
/// preemption path can report the frame a producer already queued. A deadline
/// is counted as `close_deadline` and warns; an immediate close is counted as
/// `close_immediate` because no deadline passed.
#[rstest::rstest]
#[case::deadline(PreemptionKind::Deadline)]
#[case::immediate(PreemptionKind::Immediate)]
#[tokio::test]
async fn a_preemption_reports_queued_frames_with_its_cause(
    #[case] kind: PreemptionKind,
) -> wireframe_testing::TestResult {
    use std::time::Duration;

    use bytes::Bytes;
    use wireframe_testing::logger;

    use crate::{app::PushWriteDiagnostics, close::CloseMode, push::PushQueues};

    let (queues, handle) = PushQueues::<Bytes>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .map_err(|error| wireframe_testing::TestError::Msg(format!("{error}")))?;
    // The receiver stays alive so the queued frame waits in its lane.
    let _queues = queues;
    let control = handle.close_control();
    control.attach();
    handle
        .push_high_priority(Bytes::from_static(b"queued"))
        .await
        .map_err(|error| wireframe_testing::TestError::Msg(format!("{error}")))?;
    match kind {
        PreemptionKind::Deadline => control.request(CloseMode::graceful(Duration::ZERO)),
        PreemptionKind::Immediate => control.request(CloseMode::Immediate),
    }
    .map_err(|error| wireframe_testing::TestError::Msg(format!("{error}")))?;

    let mut log = logger();
    log.clear();
    #[cfg(feature = "metrics")]
    let recorder = metrics_util::debugging::DebuggingRecorder::new();
    #[cfg(feature = "metrics")]
    let snapshotter = recorder.snapshotter();
    {
        #[cfg(feature = "metrics")]
        let _recorder = ::metrics::set_default_local_recorder(&recorder);
        super::connection_close::run_until_preempted_with(
            std::future::pending::<std::io::Result<()>>(),
            &control,
            &crate::close::DrainSignal::default(),
            PushWriteDiagnostics::new(None, None),
        )
        .await
    }
    .map_err(|error| wireframe_testing::TestError::Msg(format!("{error}")))?;

    let warned = std::iter::from_fn(|| log.pop())
        .any(|record| record.args().to_owned().contains("close deadline passed"));
    match kind {
        PreemptionKind::Deadline => assert!(warned, "a deadline must report its discarded frames"),
        PreemptionKind::Immediate => {
            assert!(
                !warned,
                "an immediate close must not claim a deadline passed"
            );
        }
    }

    #[cfg(feature = "metrics")]
    {
        let expected = match kind {
            PreemptionKind::Deadline => "close_deadline",
            PreemptionKind::Immediate => "close_immediate",
        };
        assert!(
            counted_with_reason(&snapshotter, expected),
            "the preemption must be counted as {expected}"
        );
    }
    Ok(())
}
