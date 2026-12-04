//! A reply that asks for its connection to be closed.
//!
//! The actor delivers the wrapped reply exactly as it would on its own and
//! records the close only once that reply has been written. A standalone
//! actor has no connection task to close, so there the reply is all that
//! happens.

use std::{future::Future, io, sync::Arc, time::Duration};

use rstest::rstest;
use tokio::sync::Notify;

use super::test_actor;
use crate::{
    app::Envelope,
    close::{CloseControl, CloseMode, ClosedGuard},
    connection::{FrameSink, PushSink, ResponseOutcome},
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

#[rstest]
#[case::graceful(CloseMode::graceful(Duration::from_secs(60)), true)]
#[case::immediate(CloseMode::Immediate, false)]
#[tokio::test]
async fn a_served_connection_is_closed_once_the_reply_is_written(
    #[case] mode: CloseMode,
    #[case] is_draining: bool,
) {
    let control = Arc::new(CloseControl::new());
    let _guard = ClosedGuard::attach(Arc::clone(&control));
    let mut actor = test_actor(ProtocolHooks::default()).expect("actor should build");
    actor.set_close_control(Arc::clone(&control));
    let mut sink = CountingSink::default();
    assert!(!actor.is_closing(), "nothing has asked for a close yet");

    let outcome = actor
        .install_response(closing_reply(mode), None, &mut sink)
        .await
        .expect("the reply should be delivered");

    assert_eq!(
        outcome,
        ResponseOutcome::Completed,
        "the wrapped reply completes as it would on its own"
    );
    assert_eq!(sink.written, 1, "the reply is written before the close");
    assert!(actor.is_closing(), "the reply's close has been requested");
    assert_eq!(
        control.drain_deadline().is_some(),
        is_draining,
        "the close uses the mode the reply asked for"
    );
}

#[tokio::test]
async fn the_close_is_not_requested_while_the_reply_write_is_pending() {
    let control = Arc::new(CloseControl::new());
    let _guard = ClosedGuard::attach(Arc::clone(&control));
    let mut actor = test_actor(ProtocolHooks::default()).expect("actor should build");
    actor.set_close_control(Arc::clone(&control));
    let gate = Arc::new(Notify::new());
    let mut sink = GatedSink {
        gate: Arc::clone(&gate),
    };

    {
        let mut delivering = std::pin::pin!(actor.install_response(
            closing_reply(CloseMode::Immediate),
            None,
            &mut sink
        ));
        assert!(
            futures::poll!(delivering.as_mut()).is_pending(),
            "the reply write should be waiting on the gate"
        );
        assert!(
            !control.is_closing(),
            "the close must not be requested before the reply is written"
        );

        gate.notify_one();
        delivering
            .await
            .expect("the reply should be delivered once the write is released");
    }

    assert!(
        control.is_closing(),
        "the close is requested once the reply has been written"
    );
}

#[tokio::test]
async fn a_reply_that_cannot_be_written_requests_no_close() {
    let control = Arc::new(CloseControl::new());
    let _guard = ClosedGuard::attach(Arc::clone(&control));
    let mut actor = test_actor(ProtocolHooks::default()).expect("actor should build");
    actor.set_close_control(Arc::clone(&control));

    actor
        .install_response(closing_reply(CloseMode::Immediate), None, &mut FailingSink)
        .await
        .expect_err("a failed write must be reported");

    assert!(
        !actor.is_closing(),
        "the transport error ends the connection; no close is recorded on top of it"
    );
}
