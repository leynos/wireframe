//! Unit coverage for preempting the connection loop on a close request.
//!
//! The end-to-end behaviour over a real transport is covered by
//! `tests/connection_close.rs`; these cases pin the race this module owns.

use std::{
    future::{Future, pending},
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(feature = "metrics")]
use bytes::Bytes;
#[cfg(feature = "metrics")]
use rstest::rstest;
use tokio::time::Instant;
#[cfg(feature = "metrics")]
use wireframe_testing::{TestError, TestResult};

use super::{super::close_drain::earlier_deadline, run_until_preempted};
use crate::close::{CloseControl, CloseMode, CloseRequest, ClosedGuard, DrainSignal};
#[cfg(feature = "metrics")]
use crate::metrics::{PUSH_WRITES_ABANDONED, close::CLOSE_PREEMPTIONS};
#[cfg(feature = "metrics")]
use crate::{app::PushWriteDiagnostics, push::PushQueues};

/// One metrics sample as the debugging recorder reports it.
#[cfg(feature = "metrics")]
type MetricRows = Vec<(
    metrics_util::CompositeKey,
    metrics_util::debugging::DebugValue,
)>;

/// Drive the late-wake preemption and return the recorder's single snapshot.
///
/// The preemption is polled once to forward the drain, then left unpolled
/// until after the server deadline. An immediate close is accepted in
/// between. When the task resumes both arms are ready, so the drain arm must
/// classify against the phase rather than the one-shot precondition it was
/// created with.
#[cfg(feature = "metrics")]
async fn late_wake_rows() -> TestResult<MetricRows> {
    let (queues, handle) = PushQueues::<Bytes>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .map_err(|error| TestError::Msg(format!("{error}")))?;
    let _queues = queues;
    let control = handle.close_control();
    control.attach();
    handle
        .push_high_priority(Bytes::from_static(b"queued"))
        .await
        .map_err(|error| TestError::Msg(format!("{error}")))?;
    let drain = DrainSignal::default();
    drain.request(Duration::from_millis(100));

    let recorder = metrics_util::debugging::DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    {
        let _recorder = ::metrics::set_default_local_recorder(&recorder);
        let run = super::run_until_preempted_with(
            std::future::pending::<std::io::Result<()>>(),
            &control,
            &drain,
            super::super::preemption::DiscardReporting {
                diagnostics: PushWriteDiagnostics::new(None, None),
                gate: handle.seal_gate(),
            },
        );
        tokio::pin!(run);
        assert!(
            futures::poll!(run.as_mut()).is_pending(),
            "the preemption must wait for one of its bounds"
        );
        // The drain deadline is still ahead when the abort is accepted.
        tokio::time::sleep(Duration::from_millis(50)).await;
        control
            .request(CloseMode::Immediate)
            .map_err(|error| TestError::Msg(format!("the control is attached: {error}")))?;
        // Resume only after the server deadline has passed.
        tokio::time::sleep(Duration::from_millis(100)).await;
        run.await.map_err(|error| {
            TestError::Msg(format!("a close preemption is not an error: {error}"))
        })?;
    }
    Ok(snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .map(|(key, _, _, value)| (key, value))
        .collect())
}

/// Assert that the late wake-up kept the immediate-close attribution.
#[cfg(feature = "metrics")]
fn assert_late_wake_rows(rows: &MetricRows) {
    assert!(
        super::super::connection_preemption_tests::counter_with_label(
            rows,
            PUSH_WRITES_ABANDONED,
            "reason",
            "close_immediate"
        ),
        "an abort accepted first must keep the immediate label"
    );
    assert!(
        !super::super::connection_preemption_tests::counter_with_label(
            rows,
            PUSH_WRITES_ABANDONED,
            "reason",
            "close_deadline"
        ),
        "the passed server deadline must not take the attribution"
    );
    assert!(
        super::super::connection_preemption_tests::counter_with_label(
            rows,
            CLOSE_PREEMPTIONS,
            "cause",
            "close_request"
        ),
        "the preemption must be counted as a close request"
    );
}

/// An abort accepted before the server deadline wins after a late wake-up.
#[cfg(feature = "metrics")]
#[tokio::test(start_paused = true)]
async fn a_late_wake_up_keeps_immediate_close_attribution() -> TestResult {
    let rows = late_wake_rows().await?;
    assert_late_wake_rows(&rows);
    Ok(())
}

/// A server drain earlier than the connection's own close bounds the drain.
///
/// The connection control keeps its later deadline when an earlier server
/// drain is forwarded, so the write boundary must take the earlier of the two.
#[test]
fn the_earlier_close_deadline_bounds_the_drain() {
    let now = Instant::now();
    let own = now + Duration::from_secs(30);
    let server = now + Duration::from_secs(5);

    assert_eq!(earlier_deadline(Some(own), Some(server)), Some(server));
    assert_eq!(earlier_deadline(Some(own), None), Some(own));
    assert_eq!(earlier_deadline(None, Some(server)), Some(server));
    assert_eq!(earlier_deadline(None, None), None);
}

/// Sets its flag when dropped, proving the loop future was released.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) { self.0.store(true, Ordering::Release); }
}

/// A loop that never returns and records when it is dropped.
///
/// The flag is owned by the future from the moment it is built, so dropping a
/// loop that was never polled is recorded too.
fn stalled_loop(dropped: Arc<AtomicBool>) -> impl Future<Output = io::Result<()>> {
    let flag = DropFlag(dropped);
    async move {
        let _held = flag;
        pending().await
    }
}

/// Report, as a loop's first poll would, whether a close is already recorded.
fn require_close_recorded(control: &CloseControl) -> io::Result<()> {
    if control.is_closing() {
        Ok(())
    } else {
        Err(io::Error::other(
            "the loop ran before the drain was forwarded",
        ))
    }
}

/// Build a control with its connection task attached.
fn attached() -> (Arc<CloseControl>, ClosedGuard) {
    let control = Arc::new(CloseControl::new());
    let guard = ClosedGuard::attach(Arc::clone(&control));
    (control, guard)
}

#[rstest]
#[case::clean(true)]
#[case::failed(false)]
#[tokio::test]
async fn a_loop_that_returns_reports_its_own_result(#[case] is_clean: bool) {
    let (control, _guard) = attached();
    let run = async move {
        if is_clean {
            Ok(())
        } else {
            Err(io::Error::other("transport failed"))
        }
    };

    let outcome = run_until_preempted(run, &control, &DrainSignal::default()).await;

    assert_eq!(
        outcome.is_ok(),
        is_clean,
        "the loop's own result is returned unchanged"
    );
}

#[tokio::test]
async fn an_accepted_immediate_close_gives_the_loop_no_further_poll() {
    let (control, _guard) = attached();
    let polled = Arc::new(AtomicBool::new(false));
    assert_eq!(
        control.request(CloseMode::Immediate),
        Ok(CloseRequest::Accepted),
        "the immediate close is recorded before the loop is polled"
    );
    let run = {
        let was_polled = Arc::clone(&polled);
        async move {
            // A poll here stands for a blocked write resuming after the close.
            was_polled.store(true, Ordering::Release);
            Err::<(), io::Error>(io::Error::other("transport failed"))
        }
    };

    let outcome = run_until_preempted(run, &control, &DrainSignal::default()).await;

    assert!(outcome.is_ok(), "a requested close is not an error");
    assert!(
        !polled.load(Ordering::Acquire),
        "no work may run once an immediate close has been accepted"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_drain_is_forwarded_before_the_loop_is_polled() {
    let (control, _guard) = attached();
    let drain = DrainSignal::default();
    drain.request(Duration::from_secs(30));
    let observed = Arc::clone(&control);
    // Evaluated on the loop's first poll, not when the future is built.
    let run = async move { require_close_recorded(&observed) };

    let outcome = run_until_preempted(run, &control, &drain).await;

    assert!(
        outcome.is_ok(),
        "the step that follows a drain request must find the close recorded"
    );
}

#[tokio::test]
async fn an_immediate_close_drops_a_stalled_loop() {
    let (control, _guard) = attached();
    let dropped = Arc::new(AtomicBool::new(false));
    assert_eq!(
        control.request(CloseMode::Immediate),
        Ok(CloseRequest::Accepted),
        "the immediate close is recorded"
    );

    let outcome = run_until_preempted(
        stalled_loop(Arc::clone(&dropped)),
        &control,
        &DrainSignal::default(),
    )
    .await;

    assert!(outcome.is_ok(), "a requested close is not an error");
    assert!(
        dropped.load(Ordering::Acquire),
        "the stalled loop must be dropped, cancelling its work"
    );
}

#[tokio::test(start_paused = true)]
async fn a_graceful_close_drops_a_stalled_loop_at_its_deadline() {
    const DEADLINE: Duration = Duration::from_secs(7);
    let (control, _guard) = attached();
    let dropped = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    assert_eq!(
        control.request(CloseMode::graceful(DEADLINE)),
        Ok(CloseRequest::Accepted),
        "the graceful close is recorded"
    );

    let outcome = run_until_preempted(
        stalled_loop(Arc::clone(&dropped)),
        &control,
        &DrainSignal::default(),
    )
    .await;

    assert!(outcome.is_ok(), "an expired graceful close is not an error");
    assert_eq!(
        started.elapsed(),
        DEADLINE,
        "the loop keeps the whole deadline before it is dropped"
    );
    assert!(
        dropped.load(Ordering::Acquire),
        "the stalled loop must be dropped once the deadline passes"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_drain_becomes_a_graceful_close_bounded_by_its_deadline() {
    const DEADLINE: Duration = Duration::from_secs(4);
    let (control, _guard) = attached();
    let drain = DrainSignal::default();
    let dropped = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    drain.request(DEADLINE);

    let outcome = run_until_preempted(stalled_loop(Arc::clone(&dropped)), &control, &drain).await;

    assert!(outcome.is_ok(), "a server drain is not an error");
    assert_eq!(
        control.drain_deadline(),
        Some(started + DEADLINE),
        "the drain is forwarded to the connection as a graceful close"
    );
    assert_eq!(
        started.elapsed(),
        DEADLINE,
        "the server's deadline bounds a connection that cannot finish"
    );
    assert!(
        dropped.load(Ordering::Acquire),
        "the stalled loop must be dropped once the server's deadline passes"
    );
}

#[tokio::test(start_paused = true)]
async fn a_server_drain_bounds_a_connection_already_draining_for_longer() {
    const OWN_DEADLINE: Duration = Duration::from_secs(600);
    const SERVER_DEADLINE: Duration = Duration::from_secs(2);
    let (control, _guard) = attached();
    let drain = DrainSignal::default();
    let started = Instant::now();
    assert_eq!(
        control.request(CloseMode::graceful(OWN_DEADLINE)),
        Ok(CloseRequest::Accepted),
        "the connection starts its own, longer close"
    );
    drain.request(SERVER_DEADLINE);

    let outcome = run_until_preempted(
        stalled_loop(Arc::new(AtomicBool::new(false))),
        &control,
        &drain,
    )
    .await;

    assert!(outcome.is_ok(), "a server drain is not an error");
    assert_eq!(
        started.elapsed(),
        SERVER_DEADLINE,
        "the server's deadline applies even though the connection kept its own"
    );
}
