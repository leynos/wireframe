//! Unit and property coverage for the connection close control.

use std::{sync::Arc, time::Duration};

use futures::FutureExt;
use proptest::prelude::*;
use rstest::rstest;
use tokio::time::{Instant, timeout};

use super::{CloseControl, ClosedGuard};
use crate::close::{CloseError, CloseMode, CloseOutcome, CloseRequest};

/// Deadline long enough that no test waits for it by accident.
const LONG: Duration = Duration::from_secs(3600);

/// Bound for a wait that must complete on its own.
const STEP_WAIT: Duration = Duration::from_secs(5);

/// Build a control and the guard of the connection task observing it.
fn attached() -> (Arc<CloseControl>, ClosedGuard) {
    let control = Arc::new(CloseControl::new());
    let guard = ClosedGuard::attach(Arc::clone(&control));
    (control, guard)
}

/// Record a close, then wait for the connection to end.
///
/// Production requesters record once through `PushHandle` or
/// `SessionRegistry`; the control itself only offers the two steps, which these
/// cases compose here.
async fn close_and_wait(
    control: &CloseControl,
    mode: CloseMode,
) -> Result<CloseOutcome, CloseError> {
    if control.request(mode)? == CloseRequest::AlreadyClosed {
        return Ok(CloseOutcome::AlreadyClosed);
    }
    Ok(control.wait_closed().await)
}

#[rstest]
#[case::graceful(CloseMode::graceful(LONG))]
#[case::immediate(CloseMode::Immediate)]
fn an_unattached_control_refuses_a_request(#[case] mode: CloseMode) {
    let control = CloseControl::new();

    assert_eq!(
        control.request(mode),
        Err(CloseError::Unattached),
        "no connection task could carry the close out"
    );
    assert!(
        !control.is_closing(),
        "a refused request must not start a close"
    );
}

#[test]
fn the_first_graceful_request_is_accepted_and_later_ones_change_nothing() {
    let (control, _guard) = attached();

    assert_eq!(
        control.request(CloseMode::graceful(LONG)),
        Ok(CloseRequest::Accepted),
        "the first request starts the close"
    );
    let deadline = control.drain_deadline();
    assert!(deadline.is_some(), "a graceful close records its deadline");

    assert_eq!(
        control.request(CloseMode::graceful(Duration::ZERO)),
        Ok(CloseRequest::AlreadyClosing),
        "a second graceful request is reported, not applied"
    );
    assert_eq!(
        control.drain_deadline(),
        deadline,
        "a later graceful request must not move the deadline"
    );
}

#[test]
fn an_immediate_request_escalates_a_graceful_close() {
    let (control, _guard) = attached();
    assert_eq!(
        control.request(CloseMode::graceful(LONG)),
        Ok(CloseRequest::Accepted),
        "the graceful request starts the close"
    );

    assert_eq!(
        control.request(CloseMode::Immediate),
        Ok(CloseRequest::Accepted),
        "escalating changes what the connection will do"
    );
    assert_eq!(
        control.drain_deadline(),
        None,
        "an escalated close is no longer draining"
    );
    assert!(control.is_closing(), "the connection is still closing");
    assert_eq!(
        control.request(CloseMode::Immediate),
        Ok(CloseRequest::AlreadyClosing),
        "a repeated immediate request changes nothing"
    );
    assert_eq!(
        control.request(CloseMode::graceful(LONG)),
        Ok(CloseRequest::AlreadyClosing),
        "an immediate close is never downgraded"
    );
}

#[rstest]
#[case::graceful(CloseMode::graceful(LONG))]
#[case::immediate(CloseMode::Immediate)]
#[tokio::test]
async fn closing_an_ended_connection_is_a_reported_no_op(#[case] mode: CloseMode) {
    let (control, guard) = attached();
    drop(guard);

    assert_eq!(
        control.request(mode),
        Ok(CloseRequest::AlreadyClosed),
        "a request against an ended connection is reported"
    );
    assert_eq!(
        close_and_wait(&control, mode).await,
        Ok(CloseOutcome::AlreadyClosed),
        "waiting on an ended connection returns at once"
    );
    assert!(!control.is_closing(), "an ended connection is not closing");
}

#[rstest]
#[case::flushed(true, CloseOutcome::Flushed)]
#[case::abandoned(false, CloseOutcome::Abandoned)]
#[tokio::test]
async fn a_waiting_caller_learns_how_the_connection_ended(
    #[case] flushed: bool,
    #[case] expected: CloseOutcome,
) {
    let (control, guard) = attached();
    let waiter = tokio::spawn({
        let waiting = Arc::clone(&control);
        async move { close_and_wait(&waiting, CloseMode::graceful(LONG)).await }
    });
    // The waiter records its request before the connection task ends.
    timeout(STEP_WAIT, control.drain_requested())
        .await
        .expect("the waiter's close request was never recorded");

    if flushed {
        control.record_flushed();
    }
    drop(guard);

    let outcome = timeout(STEP_WAIT, waiter)
        .await
        .expect("the waiter was never released by the connection's ending")
        .expect("close waiter should not panic");
    assert_eq!(
        outcome,
        Ok(expected),
        "the ending is published when the connection task stops"
    );
}

#[tokio::test]
async fn an_immediate_request_preempts_at_once() {
    let (control, _guard) = attached();
    assert!(
        control.preempted().now_or_never().is_none(),
        "an open connection is not preempted"
    );

    assert_eq!(
        control.request(CloseMode::Immediate),
        Ok(CloseRequest::Accepted),
        "the immediate request is recorded"
    );

    assert!(
        control.preempted().now_or_never().is_some(),
        "an immediate close cancels the connection's work without waiting"
    );
}

#[tokio::test(start_paused = true)]
async fn a_graceful_request_preempts_only_at_its_deadline() {
    const DEADLINE: Duration = Duration::from_secs(5);
    let (control, _guard) = attached();
    let started = Instant::now();
    assert_eq!(
        control.request(CloseMode::graceful(DEADLINE)),
        Ok(CloseRequest::Accepted),
        "the graceful request is recorded"
    );
    assert!(
        control.preempted().now_or_never().is_none(),
        "a graceful close keeps its deadline before it is preempted"
    );

    control.preempted().await;

    assert_eq!(
        started.elapsed(),
        DEADLINE,
        "the paused clock advances exactly to the deadline"
    );
}

/// A deadline the clock cannot hold, or can only just hold, is clamped.
///
/// The second case is representable as an instant but leaves the timer no
/// room for its own rounding, so sleeping on it unclamped could overflow.
#[rstest]
#[case::unrepresentable(Duration::MAX)]
#[case::near_the_clock_limit(Duration::from_secs(u64::MAX >> 2))]
#[tokio::test(start_paused = true)]
async fn an_excessive_deadline_is_clamped_instead_of_panicking(#[case] deadline: Duration) {
    /// The clamp, restated so the test does not depend on the constant.
    const THIRTY_YEARS: Duration = Duration::from_hours(24 * 365 * 30);
    let (control, _guard) = attached();
    let requested = Instant::now();

    assert_eq!(
        control.request(CloseMode::graceful(deadline)),
        Ok(CloseRequest::Accepted),
        "an excessive deadline is still a valid request"
    );

    assert_eq!(
        control.drain_deadline(),
        Some(requested + THIRTY_YEARS),
        "the deadline is clamped to a timer-safe maximum"
    );
    // Polling arms the timer, which is where an unclamped deadline overflowed.
    assert!(
        control.preempted().now_or_never().is_none(),
        "a clamped deadline lies in the future"
    );
}

/// One operation applied to a control in a generated sequence.
#[derive(Clone, Copy, Debug)]
enum Op {
    /// The connection task starts observing the control.
    Attach,
    /// A graceful close is requested.
    Graceful,
    /// An immediate close is requested.
    Immediate,
    /// The connection task ends.
    Finish,
}

/// Mirror of the control's phase, used as the model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Model {
    /// No connection task observes the control.
    Unattached,
    /// The connection is serving its peer.
    Open,
    /// A graceful close is draining.
    Draining,
    /// An immediate close was requested.
    Aborting,
    /// The connection task has ended.
    Closed,
}

impl Model {
    /// Apply a request, returning what the control must report.
    fn request(&mut self, is_immediate: bool) -> Result<CloseRequest, CloseError> {
        match (*self, is_immediate) {
            (Self::Unattached, _) => Err(CloseError::Unattached),
            (Self::Closed, _) => Ok(CloseRequest::AlreadyClosed),
            (Self::Open, false) => {
                *self = Self::Draining;
                Ok(CloseRequest::Accepted)
            }
            (Self::Open | Self::Draining, true) => {
                *self = Self::Aborting;
                Ok(CloseRequest::Accepted)
            }
            (Self::Draining, false) | (Self::Aborting, _) => Ok(CloseRequest::AlreadyClosing),
        }
    }

    /// Record that a connection task attached.
    fn attach(&mut self) {
        if *self == Self::Unattached {
            *self = Self::Open;
        }
    }
}

/// Generate close-control operations in arbitrary order.
fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Attach),
        Just(Op::Graceful),
        Just(Op::Immediate),
        Just(Op::Finish),
    ]
}

proptest! {
    /// Every request is answered as the phase model predicts, whatever order
    /// attachment, requests, and the connection's ending arrive in, and the
    /// control never leaves `Closed` once it has entered it.
    #[test]
    fn requests_follow_the_phase_model(ops in proptest::collection::vec(op(), 0..24)) {
        let control = CloseControl::new();
        let mut model = Model::Unattached;
        for step in ops {
            match step {
                Op::Attach => {
                    control.attach();
                    model.attach();
                }
                Op::Graceful => prop_assert_eq!(
                    control.request(CloseMode::graceful(LONG)),
                    model.request(false)
                ),
                Op::Immediate => prop_assert_eq!(
                    control.request(CloseMode::Immediate),
                    model.request(true)
                ),
                Op::Finish => {
                    control.finish();
                    model = Model::Closed;
                }
            }
            prop_assert_eq!(
                control.is_closing(),
                matches!(model, Model::Draining | Model::Aborting)
            );
            prop_assert_eq!(control.drain_deadline().is_some(), model == Model::Draining);
        }
    }
}

/// The read-only close queries leave the phase unchanged.
///
/// A query is used from producer checks and diagnostics; none may start a
/// close, move a deadline, or alter what a later producer observes.
#[test]
fn close_queries_do_not_change_the_phase() {
    let control = CloseControl::new();
    control.attach();
    let far_future = Instant::now() + std::time::Duration::from_secs(60);

    assert!(!control.is_closing());
    assert_eq!(control.drain_deadline(), None);
    assert!(!control.refuses_new_pushes_at(far_future));

    assert_eq!(
        control.request(CloseMode::graceful(std::time::Duration::from_secs(5))),
        Ok(CloseRequest::Accepted)
    );
    let deadline = control.drain_deadline();
    assert!(control.is_closing());
    assert_eq!(
        control.drain_deadline(),
        deadline,
        "reading the deadline must not move it"
    );
    assert!(
        !control.refuses_new_pushes_at(Instant::now()),
        "a draining connection still admits pushes before its deadline"
    );
    assert_eq!(
        control.drain_deadline(),
        deadline,
        "a producer check must not alter the deadline"
    );
}

/// A request decided at an explicit instant starts its deadline there.
#[test]
fn request_at_uses_the_given_instant() {
    let control = CloseControl::new();
    control.attach();
    let now = Instant::now();
    let window = std::time::Duration::from_secs(5);

    assert_eq!(
        control.request_at(CloseMode::graceful(window), now),
        Ok(CloseRequest::Accepted)
    );
    assert_eq!(
        control.drain_deadline(),
        Some(now + window),
        "the graceful deadline must start from the supplied instant"
    );
}

/// A close that ends between the request and the wait still reports its ending.
///
/// The caller recorded its request first; the guard dropping in between must
/// not turn the outcome into `AlreadyClosed`.
#[tokio::test]
async fn a_close_that_ends_between_request_and_wait_reports_its_outcome() {
    let (control, guard) = attached();
    assert_eq!(
        control.request(CloseMode::graceful(LONG)),
        Ok(CloseRequest::Accepted)
    );
    control.record_flushed();
    drop(guard);

    assert_eq!(
        control.wait_closed().await,
        CloseOutcome::Flushed,
        "the recorded request must observe the connection's ending"
    );
}
