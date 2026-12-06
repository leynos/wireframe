//! Close deadlines a handler publishes to the connection before it returns.
//!
//! The connection records a handler's close as soon as its response is built,
//! whether a push write is in flight or post-handler middleware is still
//! awaiting, so the deadline can bound both.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, atomic::AtomicBool},
    task::{Context, Poll},
};

use tokio::{sync::oneshot, time::Instant};

use super::{
    super::response_pushes::run_handler_with_pushes,
    BlockedRigFixture,
    DeferredHandler,
    HANDLER_RESPONSE,
    blocked_rig,
    no_close,
};
use crate::{
    app::Envelope,
    close::{CloseControl, CloseMode},
    middleware::DeferredSlot,
    response::Response,
};

/// A handler response asking for a graceful close.
const CLOSE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// The deadline a handler asks for starts when it returns, not when a blocked
/// push write finishes.
///
/// The handler resolves while its push write is still waiting for the peer, so
/// the close must already be recorded: the connection loop bounds the write by
/// that deadline, and starting it only after the write would let a peer that
/// stopped reading hold the connection open past the handler's limit.
#[rstest::rstest]
#[tokio::test]
async fn a_handler_close_is_recorded_while_its_push_write_is_blocked(
    blocked_rig: BlockedRigFixture,
) {
    let (mut rig, release) = blocked_rig.expect("the rig's queues build");
    let control = Arc::new(CloseControl::new());
    control.attach();
    rig.actor.set_close_control(Arc::clone(&control));
    let finished = Arc::new(AtomicBool::new(false));
    let call = DeferredHandler::new(Arc::clone(&finished));

    let (response, finished_at) = {
        let mut ctx = rig.context();
        let running = run_handler_with_pushes(
            &mut ctx,
            call,
            |_: &&'static str| Some(CloseMode::graceful(CLOSE_DEADLINE)),
            None,
        );
        tokio::pin!(running);
        assert!(
            futures::poll!(running.as_mut()).is_pending(),
            "the write must still be waiting for the peer"
        );
        assert!(
            control.drain_deadline().is_some(),
            "the handler's close must be recorded before the write finishes"
        );

        let released_at = Instant::now();
        release
            .send(())
            .expect("the handler run still holds the release channel");
        let (response, finished_at) = running
            .await
            .expect("the release lets the write finish")
            .expect("the handler produced its response");
        assert!(
            finished_at <= released_at,
            "the close deadline must start when the handler returned"
        );
        (response, finished_at)
    };

    assert_eq!(response, HANDLER_RESPONSE);
    assert!(
        finished_at <= Instant::now(),
        "the recorded completion precedes the assertion"
    );
    assert_eq!(
        rig.sink.written.len(),
        1,
        "the queued push must reach the transport"
    );
}

/// A handler whose response is published before the chain returns.
///
/// Models post-handler middleware: the route handler has built its close-after
/// response, but the chain is still awaiting something else. The slot is
/// filled on the first poll, so the connection can read the close while this
/// future stays pending.
struct PublishingHandler {
    /// Slot the route service would publish through.
    slot: DeferredSlot,
    /// Fires when the remaining middleware finishes.
    release: oneshot::Receiver<()>,
    /// Whether the response has been published.
    published: bool,
    /// Whether the middleware has been released.
    released: bool,
}

impl Future for PublishingHandler {
    type Output = &'static str;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if !self.published {
            self.published = true;
            self.slot.publish(
                Response::Single(Envelope::new(7, None, vec![7]))
                    .close_after(CloseMode::graceful(CLOSE_DEADLINE)),
            );
        }
        if !self.released {
            match Pin::new(&mut self.release).poll(cx) {
                Poll::Ready(Ok(()) | Err(_)) => self.released = true,
                Poll::Pending => return Poll::Pending,
            }
        }
        Poll::Ready(HANDLER_RESPONSE)
    }
}

/// A handler that publishes an immediate close, then a graceful one.
///
/// Models middleware that calls the route twice: the first call asks for an
/// immediate close, which records no deadline, and the second asks for a
/// graceful one while the middleware remains pending.
struct ImmediateThenGraceful {
    /// Slot both calls publish through.
    slot: DeferredSlot,
    /// Fires when the second call should publish.
    publish_graceful: oneshot::Receiver<()>,
    /// Fires when the middleware finishes.
    release: oneshot::Receiver<()>,
    /// Publication stage the future has reached.
    stage: u8,
    /// Whether the middleware has been released.
    released: bool,
}

impl Future for ImmediateThenGraceful {
    type Output = &'static str;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.stage == 0 {
            self.stage = 1;
            self.slot.publish(
                Response::Single(Envelope::new(7, None, vec![1])).close_after(CloseMode::Immediate),
            );
        }
        if self.stage == 1 {
            match Pin::new(&mut self.publish_graceful).poll(cx) {
                Poll::Ready(Ok(()) | Err(_)) => self.stage = 2,
                Poll::Pending => return Poll::Pending,
            }
        }
        if self.stage == 2 {
            self.stage = 3;
            self.slot.publish(
                Response::Single(Envelope::new(7, None, vec![2]))
                    .close_after(CloseMode::graceful(CLOSE_DEADLINE)),
            );
        }
        if !self.released {
            match Pin::new(&mut self.release).poll(cx) {
                Poll::Ready(Ok(()) | Err(_)) => self.released = true,
                Poll::Pending => return Poll::Pending,
            }
        }
        Poll::Ready(HANDLER_RESPONSE)
    }
}

/// An immediate close does not hide a later graceful deadline.
///
/// The first call records no deadline, so the watch must continue; when the
/// second call publishes a graceful close, its deadline must be recorded even
/// though middleware is still pending. Otherwise the connection could outlive
/// the deadline the second call stated.
#[rstest::rstest]
#[tokio::test]
async fn an_immediate_close_does_not_hide_a_later_graceful_deadline(
    blocked_rig: BlockedRigFixture,
) {
    let (mut rig, release_sink) = blocked_rig.expect("the rig's queues build");
    let control = Arc::new(CloseControl::new());
    control.attach();
    rig.actor.set_close_control(Arc::clone(&control));
    let slot = DeferredSlot::new();
    let (publish_graceful, publish_graceful_rx) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let call = ImmediateThenGraceful {
        slot: slot.clone(),
        publish_graceful: publish_graceful_rx,
        release: released,
        stage: 0,
        released: false,
    };

    let response = {
        let mut ctx = rig.context();
        let running = run_handler_with_pushes(&mut ctx, call, no_close, Some(slot));
        tokio::pin!(running);
        assert!(
            futures::poll!(running.as_mut()).is_pending(),
            "the middleware must still be running"
        );
        assert!(
            control.drain_deadline().is_none(),
            "an immediate close records no deadline"
        );

        publish_graceful
            .send(())
            .expect("the run still holds the publish channel");
        assert!(
            futures::poll!(running.as_mut()).is_pending(),
            "the middleware must still be pending after the second call"
        );
        assert!(
            control.drain_deadline().is_some(),
            "the second call's graceful deadline must bound the pending middleware"
        );

        release
            .send(())
            .expect("the run still holds the release channel");
        release_sink
            .send(())
            .expect("the rig still holds the sink release");
        running
            .await
            .expect("the release lets the run finish")
            .expect("the handler produced its response")
    };

    assert_eq!(response.0, HANDLER_RESPONSE);
}

/// A route handler's close deadline bounds post-handler middleware.
///
/// The handler has built its close-after response, but middleware is still
/// awaiting. The deadline must already be recorded, so the connection loop can
/// preempt that middleware when it passes.
#[rstest::rstest]
#[tokio::test]
async fn a_handler_close_is_recorded_before_post_handler_middleware_returns(
    blocked_rig: BlockedRigFixture,
) {
    let (mut rig, release_sink) = blocked_rig.expect("the rig's queues build");
    let control = Arc::new(CloseControl::new());
    control.attach();
    rig.actor.set_close_control(Arc::clone(&control));
    let slot = DeferredSlot::new();
    let (release, released) = oneshot::channel();
    let call = PublishingHandler {
        slot: slot.clone(),
        release: released,
        published: false,
        released: false,
    };

    let response = {
        let mut ctx = rig.context();
        let running = run_handler_with_pushes(&mut ctx, call, no_close, Some(slot));
        tokio::pin!(running);
        assert!(
            futures::poll!(running.as_mut()).is_pending(),
            "the middleware must still be running"
        );
        assert!(
            control.drain_deadline().is_some(),
            "the handler's close must be recorded while middleware is pending"
        );

        release
            .send(())
            .expect("the run still holds the release channel");
        release_sink
            .send(())
            .expect("the rig still holds the sink release");
        running
            .await
            .expect("the release lets the run finish")
            .expect("the handler produced its response")
    };

    assert_eq!(response.0, HANDLER_RESPONSE);
}
