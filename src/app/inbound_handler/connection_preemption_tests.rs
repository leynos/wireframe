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
    /// A server drain whose deadline is earlier than the connection's close.
    ServerDrain,
    /// A server drain tying the connection's own graceful deadline.
    ServerDrainTie,
    /// An immediate close accepted before the server drain deadline.
    ImmediateBeforeDrain,
}

impl PreemptionKind {
    /// Record the close this case is preempted by.
    fn arm(self, control: &CloseControl, drain: &DrainSignal) -> Result<CloseRequest, CloseError> {
        match self {
            Self::Deadline => control.request(CloseMode::graceful(Duration::ZERO)),
            Self::Immediate => control.request(CloseMode::Immediate),
            Self::ServerDrain => {
                // The connection's own deadline is far away; only the server
                // drain's earlier one can preempt the loop.
                control.request(CloseMode::graceful(Duration::from_secs(60)))?;
                drain.request(Duration::ZERO);
                Ok(CloseRequest::Accepted)
            }
            Self::ServerDrainTie => {
                // Both deadlines expire together; the server drain must win
                // the tie and carry its own attribution.
                let window = Duration::from_millis(50);
                control.request(CloseMode::graceful(window))?;
                drain.request(window);
                Ok(CloseRequest::Accepted)
            }
            Self::ImmediateBeforeDrain => {
                // The abort is accepted before the server deadline; both
                // futures are ready at the next poll.
                drain.request(Duration::ZERO);
                control.request(CloseMode::Immediate)
            }
        }
    }
}

/// Preempt a pending loop, reporting on the frames the close discards.
async fn preempt_pending(
    control: &CloseControl,
    drain: &DrainSignal,
    gate: Arc<crate::push::queues::seal::SealGate>,
) -> TestResult {
    super::connection_close::run_until_preempted_with(
        std::future::pending::<std::io::Result<()>>(),
        control,
        drain,
        super::preemption::DiscardReporting {
            diagnostics: PushWriteDiagnostics::new(None, None),
            gate,
        },
    )
    .await
    .map_err(|error| TestError::Msg(format!("a close preemption is not an error: {error}")))
}

/// Releases a parked producer when dropped.
///
/// A failing assertion must not leave the scoped thread waiting for a signal
/// the test never sends, so the guard releases the producer on both the
/// success and the failure path.
struct ReleaseOnDrop(Option<mpsc::Sender<()>>);

impl ReleaseOnDrop {
    /// Send the release signal, if it has not been sent yet.
    fn release(&mut self) {
        if let Some(tx) = self.0.take() {
            tx.send(()).ok();
        }
    }
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) { self.release(); }
}

/// Run the preemption on its own thread and wait for it under a bound.
///
/// A stuck gate must not also pin the producer, so the wait is bounded and a
/// timeout releases the producer before the caller joins the scope. The thread
/// owns its control, drain, and gate clones and finishes even if the caller
/// stops waiting.
/// The inputs one bounded preemption needs.
struct PreemptInputs<'a> {
    /// Close control the loop observes.
    control: &'a Arc<CloseControl>,
    /// Server drain signal for this connection.
    drain: &'a DrainSignal,
    /// Gate the preemption snapshot takes.
    gate: Arc<crate::push::queues::seal::SealGate>,
    /// Which close preempts the loop.
    kind: PreemptionKind,
}

fn preempt_bounded(
    inputs: PreemptInputs<'_>,
    release: &mut ReleaseOnDrop,
) -> Result<(), TestError> {
    let PreemptInputs {
        control,
        drain,
        gate,
        kind,
    } = inputs;
    kind.arm(control, drain)
        .map_err(|error| TestError::Msg(format!("the control is attached: {error}")))?;
    let owned_control = Arc::clone(control);
    let owned_drain = drain.clone();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let outcome = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| TestError::Msg(format!("the test runtime builds: {error}")))
            .and_then(|runtime| {
                runtime.block_on(preempt_pending(&owned_control, &owned_drain, gate))
            });
        done_tx.send(outcome).ok();
    });
    let preempted = done_rx.recv_timeout(Duration::from_secs(5));
    release.release();
    preempted.unwrap_or_else(|_| {
        Err(TestError::Msg(
            "the preemption did not complete within its bound".into(),
        ))
    })
}

/// A preempting close reports queued frames under its actual cause.
///
/// The writer is never polled here: the loop future stays pending, so only the
/// preemption path can report the frame a producer already queued. A deadline
/// is counted as `close_deadline`, including a server drain that preempts
/// ahead of a later connection deadline; an immediate close is counted as
/// `close_immediate` because no deadline passed. Each case also asserts that
/// the other cause was not recorded.
#[rstest::rstest]
#[case::deadline(PreemptionKind::Deadline)]
#[case::immediate(PreemptionKind::Immediate)]
#[case::server_drain(PreemptionKind::ServerDrain)]
#[case::server_drain_tie(PreemptionKind::ServerDrainTie)]
#[case::immediate_before_drain(PreemptionKind::ImmediateBeforeDrain)]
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
    let drain = DrainSignal::default();
    kind.arm(&control, &drain)
        .map_err(|error| TestError::Msg(format!("{error}")))?;

    #[cfg(feature = "metrics")]
    let recorder = metrics_util::debugging::DebuggingRecorder::new();
    #[cfg(feature = "metrics")]
    let snapshotter = recorder.snapshotter();
    {
        #[cfg(feature = "metrics")]
        let _recorder = ::metrics::set_default_local_recorder(&recorder);
        preempt_pending(&control, &drain, handle.seal_gate()).await?;
    }

    #[cfg(feature = "metrics")]
    {
        // One snapshot feeds every assertion: `snapshot()` drains the recorder,
        // so a second reading would be empty.
        let rows: Vec<_> = snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .map(|(key, _, _, value)| (key, value))
            .collect();
        let (expected, unexpected, cause) = match kind {
            PreemptionKind::Immediate | PreemptionKind::ImmediateBeforeDrain => {
                ("close_immediate", "close_deadline", "close_request")
            }
            PreemptionKind::Deadline => ("close_deadline", "close_immediate", "close_request"),
            PreemptionKind::ServerDrain | PreemptionKind::ServerDrainTie => {
                ("close_deadline", "close_immediate", "server_drain")
            }
        };
        use crate::metrics::{PUSH_WRITES_ABANDONED, close::CLOSE_PREEMPTIONS};

        assert!(
            counter_with_label(&rows, PUSH_WRITES_ABANDONED, "reason", expected),
            "the preemption must be counted as {expected}"
        );
        assert!(
            !counter_with_label(&rows, PUSH_WRITES_ABANDONED, "reason", unexpected),
            "a preemption must not be counted as {unexpected}"
        );
        assert!(
            counter_with_label(&rows, CLOSE_PREEMPTIONS, "cause", cause),
            "the preemption must be counted with cause {cause}"
        );
    }
    Ok(())
}

/// Whether the snapshot rows hold a counter for one labelled metric.
#[cfg(feature = "metrics")]
fn counter_with_label(
    rows: &[(
        metrics_util::CompositeKey,
        metrics_util::debugging::DebugValue,
    )],
    metric: &str,
    label_key: &str,
    label_value: &str,
) -> bool {
    use metrics_util::debugging::DebugValue;

    rows.iter().any(|(key, value)| {
        key.key().name() == metric
            && key
                .key()
                .labels()
                .any(|label| label.key() == label_key && label.value() == label_value)
            && matches!(value, DebugValue::Counter(n) if *n >= 1)
    })
}

/// A producer parked before the gate is refused after a preempting close.
///
/// The producer reserves capacity and pauses before the seal gate; the close
/// preempts and takes its snapshot under that same gate; when released, the
/// producer re-checks under the gate and must refuse rather than increment and
/// send after the snapshot. The server-drain case covers a preemption whose
/// deadline is earlier than the connection's own still-open one.
#[rstest::rstest]
#[case::deadline(PreemptionKind::Deadline)]
#[case::immediate(PreemptionKind::Immediate)]
#[case::server_drain(PreemptionKind::ServerDrain)]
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
    let drain = DrainSignal::default();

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
        let mut release = ReleaseOnDrop(Some(proceed_tx));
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
        preempt_bounded(
            PreemptInputs {
                control: &control,
                drain: &drain,
                gate: Arc::clone(&gate),
                kind,
            },
            &mut release,
        )?;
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
