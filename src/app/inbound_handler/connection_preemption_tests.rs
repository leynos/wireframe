//! Close preemption reporting, at the loop and producer boundaries.
//!
//! These cases drive `run_until_preempted_with` directly, so a close that
//! drops the connection loop is observably the only reporter of the frames a
//! producer had already queued. The parked-producer case additionally proves
//! that a producer paused before the seal gate cannot enqueue after the
//! preemption snapshot.

#![forbid(unsafe_code)]

use std::{
    sync::{Arc, Mutex, PoisonError, mpsc},
    time::Duration,
};

use bytes::Bytes;
use wireframe_testing::{TestError, TestResult};

#[cfg(feature = "metrics")]
use super::connection_close_stalled_tests::counted_with_reason;
use crate::{
    app::PushWriteDiagnostics,
    close::{CloseControl, CloseError, CloseMode, CloseRequest, DrainSignal},
    push::{PushError, PushPolicy, PushPriority, PushQueues},
};

/// Which close preempts the loop.
#[derive(Clone, Copy)]
enum PreemptionKind {
    /// An expired graceful deadline.
    Deadline,
    /// An immediate close.
    Immediate,
}

impl PreemptionKind {
    /// Request this kind of close on an attached control.
    fn request(self, control: &CloseControl) -> Result<CloseRequest, CloseError> {
        match self {
            Self::Deadline => control.request(CloseMode::graceful(Duration::ZERO)),
            Self::Immediate => control.request(CloseMode::Immediate),
        }
    }
}

/// Preempt a pending loop, reporting on the frames the close discards.
async fn preempt_pending(
    control: &CloseControl,
    gate: Arc<crate::push::queues::seal::SealGate>,
) -> TestResult {
    super::connection_close::run_until_preempted_with(
        std::future::pending::<std::io::Result<()>>(),
        control,
        &DrainSignal::default(),
        super::connection_close::DiscardReporting {
            diagnostics: PushWriteDiagnostics::new(None, None),
            gate,
        },
    )
    .await
    .map_err(|error| TestError::Msg(format!("a close preemption is not an error: {error}")))
}

/// A preempting close reports queued frames under its actual cause.
///
/// The writer is never polled here: the loop future stays pending, so only the
/// preemption path can report the frame a producer already queued. A deadline
/// is counted as `close_deadline`; an immediate close is counted as
/// `close_immediate` because no deadline passed. Each case also asserts that
/// the other cause was not recorded.
#[rstest::rstest]
#[case::deadline(PreemptionKind::Deadline)]
#[case::immediate(PreemptionKind::Immediate)]
#[tokio::test]
async fn a_preemption_reports_queued_frames_with_its_cause(
    #[case] kind: PreemptionKind,
) -> TestResult {
    let (queues, handle) = PushQueues::<Bytes>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .map_err(|error| TestError::Msg(format!("{error}")))?;
    // The receiver stays alive so the queued frame waits in its lane.
    let _queues = queues;
    let control = handle.close_control();
    control.attach();
    handle
        .push_high_priority(Bytes::from_static(b"queued"))
        .await
        .map_err(|error| TestError::Msg(format!("{error}")))?;
    kind.request(&control)
        .map_err(|error| TestError::Msg(format!("{error}")))?;

    #[cfg(feature = "metrics")]
    let recorder = metrics_util::debugging::DebuggingRecorder::new();
    #[cfg(feature = "metrics")]
    let snapshotter = recorder.snapshotter();
    {
        #[cfg(feature = "metrics")]
        let _recorder = ::metrics::set_default_local_recorder(&recorder);
        preempt_pending(&control, handle.seal_gate()).await?;
    }

    #[cfg(feature = "metrics")]
    {
        let (expected, unexpected) = match kind {
            PreemptionKind::Deadline => ("close_deadline", "close_immediate"),
            PreemptionKind::Immediate => ("close_immediate", "close_deadline"),
        };
        assert!(
            counted_with_reason(&snapshotter, expected),
            "the preemption must be counted as {expected}"
        );
        assert!(
            !counted_with_reason(&snapshotter, unexpected),
            "a preemption must not be counted as {unexpected}"
        );
    }
    Ok(())
}

/// A producer parked before the gate is refused after a preempting close.
///
/// The producer reserves capacity and pauses before the seal gate; the close
/// preempts and takes its snapshot under that same gate; when released, the
/// producer re-checks under the gate and must refuse rather than increment and
/// send after the snapshot.
#[rstest::rstest]
#[case::deadline(PreemptionKind::Deadline)]
#[case::immediate(PreemptionKind::Immediate)]
#[test]
fn a_producer_parked_before_the_gate_is_refused_after_preemption(
    #[case] kind: PreemptionKind,
) -> TestResult {
    let (queues, handle) = PushQueues::<Bytes>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .map_err(|error| TestError::Msg(format!("{error}")))?;
    let _queues = queues;
    let control = handle.close_control();
    control.attach();
    let gate = handle.seal_gate();

    let (reserved_tx, reserved_rx) = mpsc::channel();
    let (proceed_tx, proceed_rx) = mpsc::channel();
    let proceed = Mutex::new(proceed_rx);
    handle.set_test_hook(Some(Arc::new(move |point: &'static str| {
        if point == "try_reserved" {
            reserved_tx.send(()).ok();
            proceed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .recv()
                .unwrap_or(());
        }
    })));

    let (result_tx, result_rx) = mpsc::channel();
    std::thread::scope(|scope| -> Result<(), TestError> {
        let producer = &handle;
        scope.spawn(move || {
            let pushed = producer.try_push(
                Bytes::from_static(b"late"),
                PushPriority::High,
                PushPolicy::ReturnErrorIfFull,
            );
            result_tx.send(pushed).ok();
        });
        reserved_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer reserves before the gate");
        kind.request(&control).expect("the control is attached");
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds")
            .block_on(preempt_pending(&control, Arc::clone(&gate)))?;
        proceed_tx.send(()).ok();
        let pushed = result_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the producer resumes");
        if pushed != Err(PushError::Closed) {
            return Err(TestError::Msg(
                "a producer past its check must refuse after the preemption".into(),
            ));
        }
        Ok(())
    })?;
    if control.take_undelivered() != 0 {
        return Err(TestError::Msg(
            "no frame may be reported as discarded when none was accepted".into(),
        ));
    }
    Ok(())
}
