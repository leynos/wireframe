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
    }
}

/// Expected events for `frames`, followed by one completion.
fn observed(frames: &[(u32, Option<u64>)]) -> Vec<Observed> {
    let mut events: Vec<Observed> = frames
        .iter()
        .map(|(id, correlation_id)| Observed::Frame {
            id: *id,
            correlation_id: *correlation_id,
        })
        .collect();
    events.push(Observed::CommandEnd);
    events
}

/// A single reply is stamped while its follow-ups keep their own identifiers.
#[tokio::test]
async fn single_reply_stamps_the_reply_and_preserves_follow_up_ids() {
    let response = Response::Single(Envelope::new(1, None, vec![9])).with_follow_ups(vec![
        Envelope::new(2, Some(99), vec![1]),
        Envelope::new(3, None, vec![2]),
    ]);

    let result = run_response(response, Some(7)).await;

    assert_eq!(
        result.events,
        observed(&[(1, Some(7)), (2, Some(99)), (3, None)]),
        "the reply is stamped, follow-ups keep their identifiers, and the hook runs last"
    );
}

/// Every frame of a vector reply is stamped; follow-ups are untouched.
#[tokio::test]
async fn vec_reply_stamps_every_reply_frame() {
    let response = Response::Vec(vec![
        Envelope::new(1, None, vec![1]),
        Envelope::new(2, Some(5), vec![2]),
    ])
    .with_follow_ups(vec![Envelope::new(3, Some(99), vec![3])]);

    let result = run_response(response, Some(7)).await;

    assert_eq!(
        result.events,
        observed(&[(1, Some(7)), (2, Some(7)), (3, Some(99))]),
        "both reply frames inherit the request id and the follow-up keeps its own"
    );
}

/// An empty reply writes only its follow-ups and still completes once.
#[tokio::test]
async fn empty_reply_writes_only_its_follow_ups() {
    let response = Response::Empty.with_follow_ups(vec![Envelope::new(4, Some(5), Vec::new())]);

    let result = run_response(response, Some(7)).await;

    assert_eq!(
        result.events,
        observed(&[(4, Some(5))]),
        "follow-ups are written without a reply and the hook runs once"
    );
}

/// A streamed reply writes data, its terminator, follow-ups, then the hook.
#[tokio::test]
async fn stream_reply_writes_data_terminator_and_follow_ups_in_order() {
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![Ok(
        Envelope::new(1, None, vec![1]),
    )]));
    let response =
        Response::Stream(stream).with_follow_ups(vec![Envelope::new(2, Some(99), vec![2])]);

    let result = run_response(response, Some(7)).await;

    assert_eq!(
        result.events,
        observed(&[(1, Some(7)), (9, Some(7)), (2, Some(99))]),
        "the terminator follows the data, follow-ups follow the terminator"
    );
}

/// A multi-packet reply writes its frames, terminator, follow-ups, then the
/// hook.
#[tokio::test]
async fn multi_packet_reply_writes_frames_terminator_and_follow_ups_in_order() {
    let (sender, receiver) = mpsc::channel(1);
    sender
        .send(Envelope::new(1, None, vec![1]))
        .await
        .expect("the channel should accept the frame");
    drop(sender);
    let response =
        Response::MultiPacket(receiver).with_follow_ups(vec![Envelope::new(2, Some(99), vec![2])]);

    let result = run_response(response, Some(7)).await;

    assert_eq!(
        result.events,
        observed(&[(1, Some(7)), (9, Some(7)), (2, Some(99))]),
        "follow-ups follow the multi-packet terminator and precede completion"
    );
}

/// A protocol error discards the follow-ups a streamed reply still owed.
#[tokio::test]
async fn protocol_error_discards_pending_follow_ups() {
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![
        Ok(Envelope::new(1, None, vec![1])),
        Err(WireframeError::Protocol(())),
    ]));
    let response =
        Response::Stream(stream).with_follow_ups(vec![Envelope::new(2, Some(99), vec![2])]);

    let result = run_response(response, Some(7)).await;

    assert_eq!(result.outcome, ResponseOutcome::Failed, "the stream failed");
    assert_eq!(
        result.events,
        observed(&[(1, Some(7))]),
        "a failed reply writes no terminator and no follow-ups"
    );
    assert!(
        result.actor.pending_follow_ups.is_empty(),
        "the discarded follow-ups must not leak into the next response"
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
    assert!(
        actor.pending_follow_ups.is_empty(),
        "the cancelled follow-ups must not leak into the next response"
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

/// Replacing either output source discards the frames it still owed.
#[tokio::test]
async fn replacing_an_output_discards_pending_follow_ups() {
    let mut actor = test_actor(ordering_hooks(Arc::default())).expect("the actor should build");
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::pending());
    actor.pending_follow_ups = vec![Envelope::new(2, None, Vec::new())];

    actor
        .set_response(Some(stream))
        .expect("the response should install");

    assert!(
        actor.pending_follow_ups.is_empty(),
        "a replaced response must discard its follow-ups"
    );

    actor.set_response(None).expect("the response should clear");
    let (_sender, receiver) = mpsc::channel(1);
    actor.pending_follow_ups = vec![Envelope::new(3, None, Vec::new())];

    actor
        .set_multi_packet_with_correlation(Some(receiver), None)
        .expect("the multi-packet output should install");

    assert!(
        actor.pending_follow_ups.is_empty(),
        "a replaced channel must discard its follow-ups"
    );
}
