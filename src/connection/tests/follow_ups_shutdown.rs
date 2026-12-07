//! Output disposal when a response is abandoned.
//!
//! A cancelled drive must drop the stream or close the receiver it was polling,
//! along with any follow-ups the response still owed. These tests observe the
//! drop and the close directly, so a retained output cannot hide behind an
//! otherwise empty event log.

use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

use futures::Stream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{super::test_actor_with_shutdown, EventLog, EventSink, events, ordering_hooks};
use crate::{
    app::Envelope,
    connection::ResponseOutcome,
    response::{FrameStream, Response, WireframeError},
};

/// Sets a flag when dropped, so a test can observe its owner's disposal.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) { self.0.store(true, Ordering::SeqCst); }
}

/// Reply stream that stays pending and owns a drop flag.
struct PendingStream {
    /// Dropped with the stream, setting the shared flag.
    _flag: DropFlag,
}

impl Stream for PendingStream {
    type Item = Result<Envelope, WireframeError<()>>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Pending
    }
}

/// A cancelled streamed response drops its stream and owes no events.
#[tokio::test]
async fn shutdown_drops_the_abandoned_stream() {
    let log: EventLog = Arc::default();
    let shutdown = CancellationToken::new();
    let mut actor = test_actor_with_shutdown(shutdown.clone(), ordering_hooks(Arc::clone(&log)))
        .expect("the actor should build");
    let dropped = Arc::new(AtomicBool::new(false));
    let stream: FrameStream<Envelope, ()> = Box::pin(PendingStream {
        _flag: DropFlag(Arc::clone(&dropped)),
    });
    let response =
        Response::Stream(stream).with_follow_ups(vec![Envelope::new(2, Some(99), vec![1])]);
    let mut sink = EventSink {
        log: Arc::clone(&log),
    };
    shutdown.cancel();

    let outcome = actor
        .install_response(response, Some(7), &mut sink)
        .await
        .expect("an abandoned response is not a transport error");

    assert_eq!(
        outcome,
        ResponseOutcome::Cancelled,
        "shutdown abandons the response"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "the abandoned stream and its follow-ups must be dropped"
    );
    assert!(
        events(&log).is_empty(),
        "a cancelled response writes nothing and runs no hook"
    );
}

/// A cancelled multi-packet response closes its receiver.
#[tokio::test]
async fn shutdown_closes_the_abandoned_multi_packet_receiver() {
    let log: EventLog = Arc::default();
    let shutdown = CancellationToken::new();
    let mut actor = test_actor_with_shutdown(shutdown.clone(), ordering_hooks(Arc::clone(&log)))
        .expect("the actor should build");
    let (sender, receiver) = mpsc::channel(1);
    let response =
        Response::MultiPacket(receiver).with_follow_ups(vec![Envelope::new(2, Some(99), vec![1])]);
    let mut sink = EventSink {
        log: Arc::clone(&log),
    };
    shutdown.cancel();

    let outcome = actor
        .install_response(response, Some(7), &mut sink)
        .await
        .expect("an abandoned response is not a transport error");

    assert_eq!(
        outcome,
        ResponseOutcome::Cancelled,
        "shutdown abandons the response"
    );
    assert!(
        sender.is_closed(),
        "the abandoned receiver and its follow-ups must be dropped"
    );
    assert!(
        events(&log).is_empty(),
        "a cancelled response writes nothing and runs no hook"
    );
}
