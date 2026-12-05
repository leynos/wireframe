//! Follow-up delivery on the prepared response path.
//!
//! The prepared path splits a composed response before installing it on the
//! actor. A completed reply is followed by its optional terminator, then the
//! follow-ups, and only then by the completion hook. These tests pin that
//! order, the untouched follow-up identifiers, and the rule that a failed or
//! cancelled reply writes no follow-ups.

use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use futures::{Sink, StreamExt};
use tokio_util::sync::CancellationToken;

use super::{
    Dispatch,
    EventLog,
    StalledSink,
    build_actor,
    build_actor_with,
    events,
    forward,
    run_forward,
};
use crate::{
    app::Envelope,
    connection::ConnectionActor,
    push::{PushConfigError, PushHandle},
    response::{FrameStream, Response, WireframeError},
    serializer::{BincodeSerializer, Serializer},
};

/// Upper bound on an abandoned write stopping, so a cancellation regression
/// fails the test instead of hanging it.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// Sink that records each accepted frame and can refuse one write.
struct FrameRecordingSink {
    /// Serialized frames accepted by the sink, in write order.
    frames: Arc<Mutex<Vec<Vec<u8>>>>,
    /// Shared event log the parent harness asserts on.
    log: EventLog,
    /// One-based index of the write that is refused, if any.
    fail_from: Option<usize>,
}

impl FrameRecordingSink {
    /// Build a sink that records into `log` and refuses `fail_from` onwards.
    fn new(log: &EventLog, fail_from: Option<usize>) -> Self {
        Self {
            frames: Arc::default(),
            log: Arc::clone(log),
            fail_from,
        }
    }

    /// Copy the frames accepted so far.
    fn frames(&self) -> Vec<Vec<u8>> {
        self.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Sink<Bytes> for FrameRecordingSink {
    type Error = io::Error;

    fn poll_ready(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, item: Bytes) -> Result<(), Self::Error> {
        let this = self.get_mut();
        let write = this
            .frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
            + 1;
        if this.fail_from.is_some_and(|first| write >= first) {
            return Err(io::Error::other("sink refused the follow-up write"));
        }
        super::record(&this.log, "send");
        this.frames
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(item.to_vec());
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
}

/// Serialize an envelope the way the pipeline writes it.
#[expect(
    clippy::expect_used,
    reason = "a test helper cannot encode its fixture, so the test cannot proceed"
)]
fn encoded(envelope: &Envelope) -> Vec<u8> {
    BincodeSerializer
        .serialize(envelope)
        .expect("the envelope should encode")
}

/// Actor, sink, and log shared by the prepared follow-up tests.
struct FollowUpRig {
    /// Actor the response is installed on.
    actor: ConnectionActor<Envelope, (), Bytes>,
    /// Handle keeping the push queues open for the whole test.
    handle: PushHandle<Bytes>,
    /// Sink recording each write.
    sink: FrameRecordingSink,
    /// Shared event log.
    log: EventLog,
}

/// Build a rig whose sink refuses writes from `fail_from` onwards.
#[rstest::fixture]
fn follow_up_rig(
    #[default(None)] fail_from: Option<usize>,
) -> Result<FollowUpRig, PushConfigError> {
    let log = EventLog::default();
    let (actor, handle) = build_actor()?;
    let sink = FrameRecordingSink::new(&log, fail_from);
    Ok(FollowUpRig {
        actor,
        handle,
        sink,
        log,
    })
}

/// A completed stream writes its terminator, then its follow-ups, then runs
/// the hook.
#[rstest::rstest]
#[tokio::test]
async fn terminator_precedes_follow_ups_and_the_completion_hook(
    follow_up_rig: Result<FollowUpRig, PushConfigError>,
) {
    let FollowUpRig {
        mut actor,
        handle: _handle,
        mut sink,
        log,
    } = follow_up_rig.expect("the actor should build");
    let first = Envelope::new(2, Some(99), vec![1]);
    let second = Envelope::new(3, None, vec![2]);
    let stream: FrameStream<Envelope, ()> = futures::stream::empty().boxed();
    let response = Response::Stream(stream).with_follow_ups(vec![first.clone(), second.clone()]);

    let outcome = run_forward(&mut sink, &mut actor, response, &log)
        .await
        .expect("the response should complete");

    assert_eq!(
        outcome,
        Dispatch::Continue,
        "a completed response lets the loop continue"
    );
    assert_eq!(
        events(&log),
        vec!["send", "send", "send", "command_end"],
        "the hook runs once, after the terminator and every follow-up"
    );
    assert_eq!(
        sink.frames(),
        vec![b"END".to_vec(), encoded(&first), encoded(&second)],
        "the terminator is written first, followed by the frames in order"
    );
}

/// A single reply is written before its follow-ups, with the reply stamped.
#[rstest::rstest]
#[tokio::test]
async fn a_single_reply_precedes_its_follow_ups(
    follow_up_rig: Result<FollowUpRig, PushConfigError>,
) {
    let FollowUpRig {
        mut actor,
        handle: _handle,
        mut sink,
        log,
    } = follow_up_rig.expect("the actor should build");
    let follow_up = Envelope::new(2, Some(99), vec![1]);
    let response =
        Response::Single(Envelope::new(1, None, vec![9])).with_follow_ups(vec![follow_up.clone()]);

    let outcome = run_forward(&mut sink, &mut actor, response, &log)
        .await
        .expect("the response should complete");

    assert_eq!(outcome, Dispatch::Continue, "the response completed");
    assert_eq!(
        events(&log),
        vec!["send", "send", "command_end"],
        "the hook runs after both writes"
    );
    assert_eq!(
        sink.frames(),
        vec![
            encoded(&Envelope::new(1, Some(3), vec![9])),
            encoded(&follow_up)
        ],
        "the reply inherits the request correlation and the follow-up keeps its own"
    );
}

/// A failed reply writes no follow-ups and still reports completion.
#[rstest::rstest]
#[tokio::test]
async fn a_failed_reply_skips_its_follow_ups(follow_up_rig: Result<FollowUpRig, PushConfigError>) {
    let FollowUpRig {
        mut actor,
        handle: _handle,
        mut sink,
        log,
    } = follow_up_rig.expect("the actor should build");
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![Err(
        WireframeError::Protocol(()),
    )]));
    let response =
        Response::Stream(stream).with_follow_ups(vec![Envelope::new(2, Some(99), vec![1])]);

    let outcome = run_forward(&mut sink, &mut actor, response, &log)
        .await
        .expect("a protocol error is not a transport error");

    assert_eq!(outcome, Dispatch::Stop, "a failed stream stops dispatch");
    assert_eq!(
        events(&log),
        vec!["handle_error", "command_end"],
        "the error hook runs, then completion; no follow-up write is attempted"
    );
    assert!(
        sink.frames().is_empty(),
        "a failed reply writes neither its terminator nor its follow-ups"
    );
}

/// A follow-up write failure propagates and suppresses the completion hook.
#[rstest::rstest]
#[tokio::test]
async fn a_failed_follow_up_write_suppresses_the_completion_hook(
    #[with(Some(2))] follow_up_rig: Result<FollowUpRig, PushConfigError>,
) {
    let FollowUpRig {
        mut actor,
        handle: _handle,
        mut sink,
        log,
    } = follow_up_rig.expect("the actor should build");
    let stream: FrameStream<Envelope, ()> = futures::stream::empty().boxed();
    let response =
        Response::Stream(stream).with_follow_ups(vec![Envelope::new(2, Some(99), vec![1])]);

    let error = run_forward(&mut sink, &mut actor, response, &log)
        .await
        .expect_err("a refused follow-up write must fail the response");

    assert!(
        error.to_string().contains("refused the follow-up write"),
        "the transport error must be propagated: {error}"
    );
    assert_eq!(
        events(&log),
        vec!["send"],
        "the terminator was written but no completion hook may run"
    );
    assert_eq!(
        sink.frames(),
        vec![b"END".to_vec()],
        "only the terminator reached the sink"
    );
}

/// A cancelled reply writes no follow-ups and runs no hook.
#[tokio::test]
async fn a_cancelled_reply_skips_its_follow_ups() {
    let stalled: FrameStream<Envelope, ()> = Box::pin(futures::stream::pending());
    let response =
        Response::Stream(stalled).with_follow_ups(vec![Envelope::new(2, Some(99), vec![1])]);

    let (log, outcome) = forward(response, false, true)
        .await
        .expect("the actor should build");

    assert_eq!(
        outcome.expect("a cancelled response is not an error"),
        Dispatch::Stop,
        "a cancelled stream stops dispatch"
    );
    assert!(
        events(&log).is_empty(),
        "a cancelled reply writes no terminator, no follow-up, and no hook"
    );
}

/// A follow-up the peer never accepts is abandoned at shutdown, and the
/// completion hook is suppressed.
#[tokio::test]
async fn shutdown_abandons_a_follow_up_the_peer_never_accepts() {
    let log = EventLog::default();
    let shutdown = CancellationToken::new();
    let (mut actor, _handle) = build_actor_with(shutdown.clone()).expect("the actor should build");
    let mut sink = StalledSink {
        log: Arc::clone(&log),
    };

    // An empty reply writes no terminator, so a pending drive proves the
    // follow-up write itself is what stalled.
    let response = Response::Empty.with_follow_ups([Envelope::new(2, Some(99), vec![1])]);
    let outcome = {
        let mut driving = std::pin::pin!(run_forward(&mut sink, &mut actor, response, &log));
        assert!(
            futures::poll!(driving.as_mut()).is_pending(),
            "the follow-up write must stall before shutdown is requested"
        );

        shutdown.cancel();
        tokio::time::timeout(STOP_TIMEOUT, driving)
            .await
            .expect("an abandoned follow-up must stop promptly")
            .expect("an abandoned follow-up is not a transport error")
    };

    assert_eq!(
        outcome,
        Dispatch::Stop,
        "a cancelled follow-up must stop the loop before it serves another frame"
    );
    let observed = events(&log);
    assert!(
        !observed.contains(&"send"),
        "the abandoned follow-up must never reach the sink: {observed:?}"
    );
    assert!(
        !observed.contains(&"command_end"),
        "a cancelled follow-up must not run the completion hook: {observed:?}"
    );
}

/// A follow-up write abandoned by the peer's idle grace also suppresses the
/// completion hook.
#[tokio::test]
async fn peer_idle_grace_abandons_a_follow_up_write() {
    let log = EventLog::default();
    let (mut actor, _handle) = build_actor().expect("the actor should build");
    let peer_closed = CancellationToken::new();
    actor.set_peer_closed(peer_closed.clone());
    actor.set_peer_closed_grace(Duration::ZERO);
    let mut sink = StalledSink {
        log: Arc::clone(&log),
    };

    let response = Response::Empty.with_follow_ups([Envelope::new(2, Some(99), vec![1])]);
    let outcome = {
        let mut driving = std::pin::pin!(run_forward(&mut sink, &mut actor, response, &log));
        assert!(
            futures::poll!(driving.as_mut()).is_pending(),
            "the follow-up write must stall before the peer grace is triggered"
        );

        // The write is now pending, so cancellation exercises the grace bound
        // rather than stopping the drive before it reaches the follow-up.
        peer_closed.cancel();
        tokio::time::timeout(STOP_TIMEOUT, driving)
            .await
            .expect("an abandoned follow-up must stop promptly")
            .expect("an abandoned follow-up is not a transport error")
    };

    assert_eq!(
        outcome,
        Dispatch::Stop,
        "an expired peer grace must stop the loop before it serves another frame"
    );
    let observed = events(&log);
    assert!(
        !observed.contains(&"send"),
        "the abandoned follow-up must never reach the sink: {observed:?}"
    );
    assert!(
        !observed.contains(&"command_end"),
        "a grace-abandoned follow-up must not run the completion hook: {observed:?}"
    );
}
