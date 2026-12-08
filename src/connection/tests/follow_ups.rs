//! Follow-up delivery for the directly driven connection actor.
//!
//! A [`Response::WithFollowUps`] composition is split before installation.
//! These tests pin the resulting wire order: the reply, the actor's terminator
//! when the reply streamed, the follow-ups, and finally the completion hook.
//! They also pin that the request correlation is stamped onto the reply while
//! every follow-up keeps the identifier its handler supplied.

use std::{
    future::Future,
    io,
    sync::{Arc, Mutex, PoisonError},
};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{counting_hooks, test_actor, test_actor_with_shutdown};
use crate::{
    app::Envelope,
    connection::{ConnectionActor, FrameSink, PushSink, ResponseOutcome},
    hooks::{CustomProtocolHooks, ProtocolHooks},
    response::{FrameStream, Response, WireframeError},
};

/// One observable event, in the order the actor produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Observed {
    /// An envelope reached the sink, with the identifier it carried.
    Frame {
        /// Envelope identifier.
        id: u32,
        /// Correlation identifier the frame carried.
        correlation_id: Option<u64>,
        /// Payload bytes the frame carried.
        payload: Vec<u8>,
    },
    /// The completion hook ran.
    CommandEnd,
}

/// Shared ordered record of [`Observed`] events.
type EventLog = Arc<Mutex<Vec<Observed>>>;

/// Append one event to the shared log.
fn record(log: &EventLog, event: Observed) {
    log.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(event);
}

/// Snapshot the events recorded so far.
fn events(log: &EventLog) -> Vec<Observed> {
    log.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Sink that records every frame it accepts.
struct EventSink {
    /// Shared log each accepted frame appends to.
    log: EventLog,
}

impl EventSink {
    /// Record one emitted frame with the identifier it carried.
    fn record_frame(&mut self, frame: &Envelope) {
        record(
            &self.log,
            Observed::Frame {
                id: frame.id,
                correlation_id: frame.correlation_id,
                payload: frame.payload_bytes().to_vec(),
            },
        );
    }
}

impl FrameSink<Envelope> for EventSink {
    fn send_frame(&mut self, frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        self.record_frame(&frame);
        std::future::ready(Ok(()))
    }
}

impl PushSink<Envelope> for EventSink {
    fn send_push(&mut self, frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        self.record_frame(&frame);
        std::future::ready(Ok(()))
    }
}

/// Hooks recording completion and supplying a fixed terminator envelope.
fn ordering_hooks(log: EventLog) -> ProtocolHooks<Envelope, ()> {
    CustomProtocolHooks {
        on_command_end: Some(Box::new(move |_ctx| {
            record(&log, Observed::CommandEnd);
        })),
        stream_end: Some(Box::new(|_ctx| Some(Envelope::new(9, None, Vec::new())))),
        ..CustomProtocolHooks::default()
    }
    .into()
}

/// One installed response: what it wrote, how it ended, and the final actor.
struct InstalledResponse {
    /// Events in production order.
    events: Vec<Observed>,
    /// How the response finished.
    outcome: ResponseOutcome,
    /// The actor after the response completed.
    actor: ConnectionActor<Envelope, ()>,
    /// Recorder shared with the actor, so a follow-on response can be observed.
    log: EventLog,
}

/// Install `response` on a fresh actor and record what it wrote.
#[expect(
    clippy::expect_used,
    reason = "a test helper cannot build its fixture actor, so the test cannot proceed"
)]
async fn run_response(
    response: Response<Envelope, ()>,
    correlation_id: Option<u64>,
) -> InstalledResponse {
    let log: EventLog = Arc::default();
    let mut actor = test_actor(ordering_hooks(Arc::clone(&log))).expect("the actor should build");
    let mut sink = EventSink {
        log: Arc::clone(&log),
    };
    let outcome = actor
        .install_response(response, correlation_id, &mut sink)
        .await
        .expect("the composed response should install");
    InstalledResponse {
        events: events(&log),
        outcome,
        actor,
        log,
    }
}

/// Expected events for `frames`, followed by one completion.
fn observed(frames: &[(u32, Option<u64>, &[u8])]) -> Vec<Observed> {
    let mut events: Vec<Observed> = frames
        .iter()
        .map(|(id, correlation_id, payload)| Observed::Frame {
            id: *id,
            correlation_id: *correlation_id,
            payload: payload.to_vec(),
        })
        .collect();
    events.push(Observed::CommandEnd);
    events
}

/// Reply shape whose order relative to the follow-ups is under test.
#[derive(Clone, Copy)]
enum ReplyShape {
    /// One frame.
    Single,
    /// Several frames.
    Vec,
    /// No reply frames.
    Empty,
    /// A streamed reply, which owes a protocol terminator.
    Stream,
    /// A channel-driven reply, which owes a protocol terminator.
    MultiPacket,
}

/// Build `shape` as a reply and compose `follow_ups` after it.
#[expect(
    clippy::expect_used,
    reason = "a test helper cannot seed its channel, so the test cannot proceed"
)]
async fn compose(shape: ReplyShape, follow_ups: Vec<Envelope>) -> Response<Envelope, ()> {
    let reply = match shape {
        ReplyShape::Single => Response::Single(Envelope::new(1, None, vec![9])),
        ReplyShape::Vec => Response::Vec(vec![
            Envelope::new(1, None, vec![1]),
            Envelope::new(2, Some(5), vec![2]),
        ]),
        ReplyShape::Empty => Response::Empty,
        ReplyShape::Stream => {
            let frames: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![Ok(
                Envelope::new(1, None, vec![1]),
            )]));
            Response::Stream(frames)
        }
        ReplyShape::MultiPacket => {
            let (sender, receiver) = mpsc::channel(1);
            sender
                .send(Envelope::new(1, None, vec![1]))
                .await
                .expect("the channel should accept the frame");
            drop(sender);
            Response::MultiPacket(receiver)
        }
    };
    reply.with_follow_ups(follow_ups)
}

/// Every reply shape stamps its own frames and writes its follow-ups after
/// them, before completion, in the order the handler supplied.
#[rstest::rstest]
#[case::single(
    ReplyShape::Single,
    vec![Envelope::new(2, Some(99), vec![1]), Envelope::new(3, None, vec![2])],
    vec![(1, Some(7), &[9u8][..]), (2, Some(99), &[1][..]), (3, None, &[2][..])]
)]
#[case::vector(
    ReplyShape::Vec,
    vec![Envelope::new(3, Some(99), vec![3])],
    vec![(1, Some(7), &[1u8][..]), (2, Some(7), &[2][..]), (3, Some(99), &[3][..])]
)]
#[case::empty(
    ReplyShape::Empty,
    vec![Envelope::new(4, Some(5), Vec::new())],
    vec![(4, Some(5), &[][..])]
)]
#[case::stream(
    ReplyShape::Stream,
    vec![Envelope::new(2, Some(99), vec![2])],
    vec![(1, Some(7), &[1u8][..]), (9, Some(7), &[][..]), (2, Some(99), &[2][..])]
)]
#[case::multi_packet(
    ReplyShape::MultiPacket,
    vec![Envelope::new(2, Some(99), vec![2])],
    vec![(1, Some(7), &[1u8][..]), (9, Some(7), &[][..]), (2, Some(99), &[2][..])]
)]
#[tokio::test]
async fn a_completed_reply_writes_its_follow_ups_in_order(
    #[case] shape: ReplyShape,
    #[case] follow_ups: Vec<Envelope>,
    #[case] expected: Vec<(u32, Option<u64>, &'static [u8])>,
) {
    let response = compose(shape, follow_ups).await;

    let result = run_response(response, Some(7)).await;

    assert_eq!(
        result.events,
        observed(&expected),
        "reply frames are stamped, follow-ups keep their identifiers, and the hook runs last"
    );
}

#[path = "follow_ups_shutdown.rs"]
mod abandoned;
#[path = "follow_ups_property.rs"]
mod property;

/// A protocol error discards the follow-ups a streamed reply still owed: the
/// next response on the same actor writes only its own frames.
#[tokio::test]
async fn protocol_error_discards_pending_follow_ups() {
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![
        Ok(Envelope::new(1, None, vec![1])),
        Err(WireframeError::Protocol(())),
    ]));
    let response =
        Response::Stream(stream).with_follow_ups(vec![Envelope::new(2, Some(99), vec![2])]);

    let mut result = run_response(response, Some(7)).await;

    assert_eq!(result.outcome, ResponseOutcome::Failed, "the stream failed");
    assert_eq!(
        result.events,
        observed(&[(1, Some(7), &[1u8][..])]),
        "a failed reply writes no terminator and no follow-ups"
    );

    let mut sink = EventSink {
        log: Arc::clone(&result.log),
    };
    result
        .actor
        .install_response(
            Response::Single(Envelope::new(4, None, vec![9])),
            Some(7),
            &mut sink,
        )
        .await
        .expect("the next response should install");

    let mut expected = observed(&[(1, Some(7), &[1u8][..])]);
    expected.extend(observed(&[(4, Some(7), &[9u8][..])]));
    assert_eq!(
        events(&result.log),
        expected,
        "the failed response's follow-ups must not leak into the next response"
    );
}

/// A reply abandoned by shutdown discards its follow-ups and its hook.
#[tokio::test]
async fn shutdown_discards_pending_follow_ups() {
    let log: EventLog = Arc::default();
    let shutdown = CancellationToken::new();
    let mut actor = test_actor_with_shutdown(shutdown.clone(), ordering_hooks(Arc::clone(&log)))
        .expect("the actor should build");
    let mut sink = EventSink {
        log: Arc::clone(&log),
    };
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::pending());
    let response =
        Response::Stream(stream).with_follow_ups(vec![Envelope::new(2, Some(99), vec![2])]);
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
        events(&log).is_empty(),
        "a cancelled response writes nothing and runs no hook"
    );
}

/// Completion still runs once even when the composition has no follow-ups.
#[tokio::test]
async fn a_composition_without_follow_ups_behaves_like_its_reply() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut actor = test_actor(counting_hooks(Arc::clone(&calls))).expect("the actor should build");
    let mut sink = Vec::new();

    actor
        .install_response(
            Response::Single(Envelope::new(1, None, vec![9])).with_follow_ups(Vec::new()),
            Some(7),
            &mut sink,
        )
        .await
        .expect("the composed response should install");

    assert_eq!(sink.len(), 1, "only the reply is written");
    assert_eq!(
        sink.first().map(|frame| frame.correlation_id),
        Some(Some(7)),
        "the reply is still stamped"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the completion hook runs once"
    );
}

/// Replacing an output discards the frames it still owed: the next response
/// writes only its own frames.
#[tokio::test]
async fn replacing_an_output_discards_its_follow_ups() {
    let log: EventLog = Arc::default();
    let mut actor = test_actor(ordering_hooks(Arc::clone(&log))).expect("the actor should build");
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::pending());
    actor
        .set_response_with_follow_ups(stream, vec![Envelope::new(2, Some(99), vec![1])])
        .expect("the streaming output should install");
    actor.set_response(None).expect("the response should clear");

    let mut sink = EventSink {
        log: Arc::clone(&log),
    };
    actor
        .install_response(
            Response::Single(Envelope::new(4, None, vec![9])),
            Some(7),
            &mut sink,
        )
        .await
        .expect("the next response should install");

    assert_eq!(
        events(&log),
        observed(&[(4, Some(7), &[9u8][..])]),
        "a replaced output's follow-ups must never be written"
    );
}
