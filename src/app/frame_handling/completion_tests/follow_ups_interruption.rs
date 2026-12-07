//! Abandoned follow-up writes on the prepared path.
//!
//! A follow-up the peer never accepts is abandoned at shutdown or once the
//! peer's idle grace expires; either way no frame reaches the sink and the
//! completion hook does not run.

use std::{sync::Arc, time::Duration};

use tokio_util::sync::CancellationToken;

use super::{
    super::{Dispatch, EventLog, StalledSink, build_actor, build_actor_with, events, run_forward},
    STOP_TIMEOUT,
};
use crate::{app::Envelope, response::Response};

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
