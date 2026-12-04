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

impl FrameSink<Envelope> for EventSink {
    fn send_frame(&mut self, frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        record(
            &self.log,
            Observed::Frame {
                id: frame.id,
                correlation_id: frame.correlation_id,
            },
        );
        std::future::ready(Ok(()))
    }
}

impl PushSink<Envelope> for EventSink {
    fn send_push(&mut self, frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        record(
            &self.log,
            Observed::Frame {
                id: frame.id,
                correlation_id: frame.correlation_id,
            },
        );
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

/// Build an actor using `hooks` and a sink writing into the same log.
fn actor_and_sink(
    hooks: ProtocolHooks<Envelope, ()>,
    log: &EventLog,
) -> (ConnectionActor<Envelope, ()>, EventSink) {
    let actor = test_actor(hooks).expect("the actor should build");
    (
        actor,
        EventSink {
            log: Arc::clone(log),
        },
    )
}

/// A single reply is stamped while its follow-ups keep their own identifiers.
#[tokio::test]
async fn single_reply_stamps_the_reply_and_preserves_follow_up_ids() {
    let log: EventLog = Arc::default();
    let (mut actor, mut sink) = actor_and_sink(ordering_hooks(Arc::clone(&log)), &log);
    let response = Response::Single(Envelope::new(1, None, vec![9])).with_follow_ups(vec![
        Envelope::new(2, Some(99), vec![1]),
        Envelope::new(3, None, vec![2]),
    ]);

    actor
        .install_response(response, Some(7), &mut sink)
        .await
        .expect("the composed response should install");

    assert_eq!(
        events(&log),
        vec![
            Observed::Frame {
                id: 1,
                correlation_id: Some(7)
            },
            Observed::Frame {
                id: 2,
                correlation_id: Some(99)
            },
            Observed::Frame {
                id: 3,
                correlation_id: None
            },
            Observed::CommandEnd,
        ],
        "the reply is stamped, follow-ups keep their identifiers, and the hook runs last"
    );
}

/// Every frame of a vector reply is stamped; follow-ups are untouched.
#[tokio::test]
async fn vec_reply_stamps_every_reply_frame() {
    let log: EventLog = Arc::default();
    let (mut actor, mut sink) = actor_and_sink(ordering_hooks(Arc::clone(&log)), &log);
    let response = Response::Vec(vec![
        Envelope::new(1, None, vec![1]),
        Envelope::new(2, Some(5), vec![2]),
    ])
    .with_follow_ups(vec![Envelope::new(3, Some(99), vec![3])]);

    actor
        .install_response(response, Some(7), &mut sink)
        .await
        .expect("the composed response should install");

    assert_eq!(
        events(&log),
        vec![
            Observed::Frame {
                id: 1,
                correlation_id: Some(7)
            },
            Observed::Frame {
                id: 2,
                correlation_id: Some(7)
            },
            Observed::Frame {
                id: 3,
                correlation_id: Some(99)
            },
            Observed::CommandEnd,
        ],
        "both reply frames inherit the request id and the follow-up keeps its own"
    );
}

/// An empty reply writes only its follow-ups and still completes once.
#[tokio::test]
async fn empty_reply_writes_only_its_follow_ups() {
    let log: EventLog = Arc::default();
    let (mut actor, mut sink) = actor_and_sink(ordering_hooks(Arc::clone(&log)), &log);
    let response = Response::Empty.with_follow_ups(vec![Envelope::new(4, Some(5), Vec::new())]);

    actor
        .install_response(response, Some(7), &mut sink)
        .await
        .expect("the composed response should install");

    assert_eq!(
        events(&log),
        vec![
            Observed::Frame {
                id: 4,
                correlation_id: Some(5)
            },
            Observed::CommandEnd,
        ],
        "follow-ups are written without a reply and the hook runs once"
    );
}

/// A streamed reply writes data, its terminator, follow-ups, then the hook.
#[tokio::test]
async fn stream_reply_writes_data_terminator_and_follow_ups_in_order() {
    let log: EventLog = Arc::default();
    let (mut actor, mut sink) = actor_and_sink(ordering_hooks(Arc::clone(&log)), &log);
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![Ok(
        Envelope::new(1, None, vec![1]),
    )]));
    let response =
        Response::Stream(stream).with_follow_ups(vec![Envelope::new(2, Some(99), vec![2])]);

    actor
        .install_response(response, Some(7), &mut sink)
        .await
        .expect("the composed response should install");

    assert_eq!(
        events(&log),
        vec![
            Observed::Frame {
                id: 1,
                correlation_id: Some(7)
            },
            Observed::Frame {
                id: 9,
                correlation_id: Some(7)
            },
            Observed::Frame {
                id: 2,
                correlation_id: Some(99)
            },
            Observed::CommandEnd,
        ],
        "the terminator follows the data, follow-ups follow the terminator"
    );
}

/// A multi-packet reply writes its frames, terminator, follow-ups, then the
/// hook.
#[tokio::test]
async fn multi_packet_reply_writes_frames_terminator_and_follow_ups_in_order() {
    let log: EventLog = Arc::default();
    let (mut actor, mut sink) = actor_and_sink(ordering_hooks(Arc::clone(&log)), &log);
    let (sender, receiver) = mpsc::channel(1);
    sender
        .send(Envelope::new(1, None, vec![1]))
        .await
        .expect("the channel should accept the frame");
    drop(sender);
    let response =
        Response::MultiPacket(receiver).with_follow_ups(vec![Envelope::new(2, Some(99), vec![2])]);

    actor
        .install_response(response, Some(7), &mut sink)
        .await
        .expect("the composed response should install");

    assert_eq!(
        events(&log),
        vec![
            Observed::Frame {
                id: 1,
                correlation_id: Some(7)
            },
            Observed::Frame {
                id: 9,
                correlation_id: Some(7)
            },
            Observed::Frame {
                id: 2,
                correlation_id: Some(99)
            },
            Observed::CommandEnd,
        ],
        "follow-ups follow the multi-packet terminator and precede completion"
    );
}

/// A protocol error discards the follow-ups a streamed reply still owed.
#[tokio::test]
async fn protocol_error_discards_pending_follow_ups() {
    let log: EventLog = Arc::default();
    let (mut actor, mut sink) = actor_and_sink(ordering_hooks(Arc::clone(&log)), &log);
    let stream: FrameStream<Envelope, ()> = Box::pin(futures::stream::iter(vec![
        Ok(Envelope::new(1, None, vec![1])),
        Err(WireframeError::Protocol(())),
    ]));
    let response =
        Response::Stream(stream).with_follow_ups(vec![Envelope::new(2, Some(99), vec![2])]);

    let outcome = actor
        .install_response(response, Some(7), &mut sink)
        .await
        .expect("a protocol error is not a transport error");

    assert_eq!(outcome, ResponseOutcome::Failed, "the stream failed");
    assert_eq!(
        events(&log),
        vec![
            Observed::Frame {
                id: 1,
                correlation_id: Some(7)
            },
            Observed::CommandEnd,
        ],
        "a failed reply writes no terminator and no follow-ups"
    );
    assert!(
        actor.pending_follow_ups.is_empty(),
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
