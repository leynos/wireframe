//! A reply that asks for its connection to be closed.
//!
//! The actor delivers the wrapped reply exactly as it would on its own and
//! records the close only once that delivery has ended: never while the reply
//! is still being written. A reply the transport accepted and one a stop
//! abandoned both end with the close requested, because the handler asked for
//! the connection to end either way; a transport error ends the connection by
//! itself, so nothing is recorded on top of it. A standalone actor has no
//! connection task to close, so there the reply is all that happens and the
//! unrecordable close is returned to the caller.

use std::{future::Future, io, sync::Arc, time::Duration};

use rstest::{fixture, rstest};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::{test_actor, test_actor_with_shutdown};
use crate::{
    app::Envelope,
    close::{CloseControl, CloseError, CloseMode, ClosedGuard},
    connection::{ConnectionActor, FrameSink, PushSink, ResponseOutcome},
    hooks::ProtocolHooks,
    response::Response,
};

/// Sink that records how many frames it was given.
#[derive(Default)]
struct CountingSink {
    /// Number of frames written so far.
    written: usize,
}

impl FrameSink<Envelope> for CountingSink {
    // Counting cannot block, so the future is returned ready rather than
    // declared `async`; a needless `async` is rejected by the project lints.
    fn send_frame(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        self.written += 1;
        std::future::ready(Ok(()))
    }
}

impl PushSink<Envelope> for CountingSink {
    fn send_push(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        self.written += 1;
        std::future::ready(Ok(()))
    }
}

/// Sink that rejects every write, modelling a lost peer.
struct FailingSink;

impl FrameSink<Envelope> for FailingSink {
    // The failure is immediate, so no `async` state machine is needed.
    fn send_frame(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Err(io::Error::other("peer lost")))
    }
}

impl PushSink<Envelope> for FailingSink {
    fn send_push(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Err(io::Error::other("peer lost")))
    }
}

/// Sink whose writes stay pending until the test releases them.
struct GatedSink {
    /// Released by the test to let a pending write finish.
    gate: Arc<Notify>,
}

impl FrameSink<Envelope> for GatedSink {
    fn send_frame(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        let gate = Arc::clone(&self.gate);
        async move {
            gate.notified().await;
            Ok(())
        }
    }
}

impl PushSink<Envelope> for GatedSink {
    fn send_push(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        let gate = Arc::clone(&self.gate);
        async move {
            gate.notified().await;
            Ok(())
        }
    }
}

/// A one-frame reply that closes its connection with `mode`.
fn closing_reply(mode: CloseMode) -> Response<Envelope, ()> {
    Response::Single(Envelope::new(1, None, vec![1])).close_after(mode)
}

#[tokio::test]
async fn a_standalone_actor_delivers_the_reply_and_closes_nothing() {
    let mut actor = test_actor(ProtocolHooks::default()).expect("actor should build");
    let mut sink = CountingSink::default();

    let outcome = actor
        .install_response(closing_reply(CloseMode::Immediate), None, &mut sink)
        .await
        .expect("the reply should be delivered");

    assert_eq!(
        outcome,
        ResponseOutcome::Completed,
        "the wrapped reply completes as it would on its own"
    );
    assert_eq!(sink.written, 1, "exactly the wrapped reply is written");
    assert!(
        !actor.is_closing(),
        "a standalone actor has no connection to close"
    );
}

/// A standalone actor reports a reply close it cannot record.
///
/// The caller owns the connection lifetime, so the refusal must be visible to
/// it rather than only appearing in a debug log.
#[test]
fn a_standalone_actor_reports_an_unrecordable_reply_close() {
    let actor = test_actor(ProtocolHooks::default()).expect("actor should build");

    assert_eq!(
        actor.close_after_reply(Some(CloseMode::graceful(Duration::from_secs(1)))),
        Err(CloseError::Unattached),
        "the caller must see that no connection could record the close"
    );
    assert_eq!(
        actor.close_after_reply_started(Some((
            CloseMode::graceful(Duration::from_secs(1)),
            tokio::time::Instant::now(),
        ))),
        Err(CloseError::Unattached),
        "a close recorded before middleware returns is reported the same way"
    );
}

/// An actor serving a connection whose close control the test can read.
pub(super) struct Served {
    /// Close control installed on the actor.
    control: Arc<CloseControl>,
    /// Token whose cancellation stops the actor's writes.
    shutdown: CancellationToken,
    /// Actor under test.
    actor: ConnectionActor<Envelope, ()>,
    /// Keeps the control attached for the whole test.
    _guard: ClosedGuard,
}

/// A served actor, or the reason its push queues could not be built.
pub(super) type ServedResult = Result<Served, crate::push::PushConfigError>;

/// Build an actor with an attached close control installed.
#[fixture]
pub(super) fn served() -> ServedResult {
    let control = Arc::new(CloseControl::new());
    let guard = ClosedGuard::attach(Arc::clone(&control));
    let shutdown = CancellationToken::new();
    let mut actor = test_actor_with_shutdown(shutdown.clone(), ProtocolHooks::default())?;
    actor.set_close_control(Arc::clone(&control));
    Ok(Served {
        control,
        shutdown,
        actor,
        _guard: guard,
    })
}

#[rstest]
#[case::graceful(CloseMode::graceful(Duration::from_secs(60)), true)]
#[case::immediate(CloseMode::Immediate, false)]
#[tokio::test]
async fn a_served_connection_is_closed_once_the_reply_is_written(
    #[from(served)] built: ServedResult,
    #[case] mode: CloseMode,
    #[case] is_draining: bool,
) {
    let mut served = built.expect("actor should build");
    let mut sink = CountingSink::default();
    assert!(
        !served.actor.is_closing(),
        "nothing has asked for a close yet"
    );

    let outcome = served
        .actor
        .install_response(closing_reply(mode), None, &mut sink)
        .await
        .expect("the reply should be delivered");

    assert_eq!(
        outcome,
        ResponseOutcome::Completed,
        "the wrapped reply completes as it would on its own"
    );
    assert_eq!(sink.written, 1, "the reply is written before the close");
    assert!(
        served.actor.is_closing(),
        "the reply's close has been requested"
    );
    assert_eq!(
        served.control.drain_deadline().is_some(),
        is_draining,
        "the close uses the mode the reply asked for"
    );
}

#[rstest]
#[tokio::test]
async fn the_close_is_not_requested_while_the_reply_write_is_pending(
    #[from(served)] built: ServedResult,
) {
    let mut served = built.expect("actor should build");
    let gate = Arc::new(Notify::new());
    let mut sink = GatedSink {
        gate: Arc::clone(&gate),
    };

    {
        let mut delivering = std::pin::pin!(served.actor.install_response(
            closing_reply(CloseMode::Immediate),
            None,
            &mut sink
        ));
        assert!(
            futures::poll!(delivering.as_mut()).is_pending(),
            "the reply write should be waiting on the gate"
        );
        assert!(
            !served.control.is_closing(),
            "the close must not be requested before the reply is written"
        );

        gate.notify_one();
        delivering
            .await
            .expect("the reply should be delivered once the write is released");
    }

    assert!(
        served.control.is_closing(),
        "the close is requested once the reply has been written"
    );
}

#[rstest]
#[tokio::test]
async fn a_reply_abandoned_by_a_stop_still_requests_the_close(#[from(served)] built: ServedResult) {
    let mut served = built.expect("actor should build");
    // The gate is never released, so only the stop can end the write.
    let mut sink = GatedSink {
        gate: Arc::new(Notify::new()),
    };
    served.shutdown.cancel();

    let outcome = served
        .actor
        .install_response(closing_reply(CloseMode::Immediate), None, &mut sink)
        .await
        .expect("an abandoned write is not a transport error");

    assert_eq!(
        outcome,
        ResponseOutcome::Cancelled,
        "the stop abandons a write that cannot make progress"
    );
    assert!(
        served.control.is_closing(),
        "the handler asked for the connection to end, so the close stands"
    );
}

#[rstest]
#[tokio::test]
async fn a_reply_that_cannot_be_written_requests_no_close(#[from(served)] built: ServedResult) {
    let mut served = built.expect("actor should build");
    served
        .actor
        .install_response(closing_reply(CloseMode::Immediate), None, &mut FailingSink)
        .await
        .expect_err("a failed write must be reported");

    assert!(
        !served.actor.is_closing(),
        "the transport error ends the connection; no close is recorded on top of it"
    );
}

#[path = "close_after_composed.rs"]
mod composed;
