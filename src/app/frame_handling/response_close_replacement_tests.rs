//! Replacement middleware keeps the handler's close.
//!
//! Middleware can replace a handler's response, which discards its deferred
//! body. These cases drive `forward_response` through a real middleware
//! service, so the close selection and the delivered reply are exercised on
//! the production path rather than only as a unit.

use std::{convert::Infallible, sync::Arc};

use async_trait::async_trait;
use bytes::Bytes;
use tokio::time::Instant;

use super::{Dispatch, forward_response, response_close_support::CloseHarness};
use crate::{
    app::{Envelope, Packet, ResponseHandler, Route, codec_driver::FramePipeline},
    close::CloseMode,
    hooks::ErasedProtocolError,
    middleware::{HandlerService, Service, ServiceRequest, ServiceResponse},
    response::Response,
};

/// What the middleware saw through the deferred slot while it was pending.
///
/// A real middleware inspects the handler's [`ServiceResponse`] after the
/// route returns and before it replaces the body, which is exactly the window
/// the connection relies on. Reading the recorded close here proves it is
/// already visible at that point, not only at delivery.
#[derive(Default)]
struct SlotObservation {
    /// The close the route's response reported, with its start instant.
    close: std::sync::Mutex<Option<(CloseMode, Instant)>>,
}

impl SlotObservation {
    /// Record the close the route's response currently reports, if any.
    fn record_from(&self, response: &ServiceResponse) {
        let close = response.deferred_close_mode().map(|mode| {
            (
                mode,
                response.deferred_started().unwrap_or_else(Instant::now),
            )
        });
        *self.close.lock().expect("observation lock") = close;
    }

    /// The close the middleware observed while it was pending.
    fn observed(&self) -> Option<(CloseMode, Instant)> {
        *self.close.lock().expect("observation lock")
    }
}

/// Middleware that calls a route and then replaces its response.
///
/// `delay` yields once before replacing, which models middleware that awaits
/// something after the handler has returned. The route's response is inspected
/// just before the replacement is built, so a recorded close is observed while
/// the middleware still holds the exchange.
struct Replacing<S> {
    /// Wrapped route service.
    inner: S,
    /// Whether to yield before returning the replacement.
    delay: bool,
    /// Shared record of what the route's response reported.
    observation: Arc<SlotObservation>,
}

#[async_trait]
impl<S> Service for Replacing<S>
where
    S: Service<Error = Infallible> + Send + Sync,
{
    type Error = Infallible;

    async fn call(&self, request: ServiceRequest) -> Result<ServiceResponse, Self::Error> {
        let handler_reply = self.inner.call(request).await?;
        self.observation.record_from(&handler_reply);
        if self.delay {
            tokio::task::yield_now().await;
        }
        Ok(ServiceResponse::new(vec![b'R'], None))
    }
}

/// Where a handler puts the close relative to its follow-ups.
#[derive(Clone, Copy)]
enum ClosePlacement {
    /// No follow-ups; the bare close the original tests use.
    Bare,
    /// `reply.close_after(mode).with_follow_ups(..)`.
    Inside,
    /// `reply.with_follow_ups(..).close_after(mode)`.
    Outside,
}

/// A route handler that replies, composes its close, and asks for `mode`.
///
/// `Inside` and `Outside` wrap the close in a follow-up composition, so the
/// deferred slot only sees it because `Response::close_mode` traverses the
/// wrapper. `Bare` is the control: the shape the earlier tests already cover.
fn closing_handler(
    mode: CloseMode,
    placement: ClosePlacement,
) -> ResponseHandler<Envelope, ErasedProtocolError> {
    Arc::new(move |request: &Envelope| {
        let id = request.id();
        Box::pin(async move {
            let reply = Response::Single(Envelope::new(id, None, vec![b'H']));
            let follow_up = Envelope::new(id + 1, Some(4), vec![b'F']);
            match placement {
                ClosePlacement::Bare => reply.close_after(mode),
                ClosePlacement::Inside => reply.close_after(mode).with_follow_ups([follow_up]),
                ClosePlacement::Outside => reply.with_follow_ups([follow_up]).close_after(mode),
            }
        })
    })
}

/// What one replacement exchange observed.
struct ReplacementClose {
    /// Frames the sink received.
    frames: Vec<Bytes>,
    /// The drain deadline the actor recorded, if any.
    deadline: Option<Instant>,
    /// Whether any close was requested.
    is_closing: bool,
    /// Whether the loop may dispatch another request.
    dispatch: Dispatch,
    /// The close the middleware saw while it was pending, if any.
    seen_while_pending: Option<(CloseMode, Instant)>,
}

/// Drive one response through a replacing middleware and report what closed.
async fn replacement_close(
    delay: bool,
    mode: CloseMode,
    placement: ClosePlacement,
) -> ReplacementClose {
    let route = HandlerService::<Envelope>::from_owned_route(
        7,
        Route::Response(closing_handler(mode, placement)),
    );
    let observation = Arc::new(SlotObservation::default());
    let service = HandlerService::<Envelope>::from_service(
        7,
        Replacing {
            inner: route,
            delay,
            observation: Arc::clone(&observation),
        },
    );

    let mut harness = CloseHarness::new(FramePipeline::new(None));
    let dispatch = {
        let ctx = harness.context();
        forward_response(Envelope::new(7, Some(3), vec![1]), &service, ctx)
            .await
            .expect("the replacement is delivered")
    };
    ReplacementClose {
        frames: harness.sink.frames,
        deadline: harness.close_control.drain_deadline(),
        is_closing: harness.close_control.is_closing(),
        dispatch,
        seen_while_pending: observation.observed(),
    }
}

/// A replacement keeps the handler's close, whatever its mode and timing.
#[rstest::rstest]
#[case::same_poll_graceful(
    false,
    CloseMode::graceful(std::time::Duration::from_secs(5)),
    ClosePlacement::Bare
)]
#[case::same_poll_immediate(false, CloseMode::Immediate, ClosePlacement::Bare)]
#[case::delayed_graceful(
    true,
    CloseMode::graceful(std::time::Duration::from_secs(5)),
    ClosePlacement::Bare
)]
#[case::delayed_immediate(true, CloseMode::Immediate, ClosePlacement::Bare)]
#[case::follow_up_inside_graceful(
    false,
    CloseMode::graceful(std::time::Duration::from_secs(5)),
    ClosePlacement::Inside
)]
#[case::follow_up_inside_immediate(false, CloseMode::Immediate, ClosePlacement::Inside)]
#[case::follow_up_outside_graceful(
    false,
    CloseMode::graceful(std::time::Duration::from_secs(5)),
    ClosePlacement::Outside
)]
#[case::follow_up_outside_immediate(false, CloseMode::Immediate, ClosePlacement::Outside)]
#[case::pending_follow_up_inside_graceful(
    true,
    CloseMode::graceful(std::time::Duration::from_secs(5)),
    ClosePlacement::Inside
)]
#[case::pending_follow_up_outside_graceful(
    true,
    CloseMode::graceful(std::time::Duration::from_secs(5)),
    ClosePlacement::Outside
)]
#[case::pending_follow_up_inside_immediate(true, CloseMode::Immediate, ClosePlacement::Inside)]
#[case::pending_follow_up_outside_immediate(true, CloseMode::Immediate, ClosePlacement::Outside)]
#[tokio::test]
async fn a_replacement_delivers_and_keeps_the_handlers_close(
    #[case] delay: bool,
    #[case] mode: CloseMode,
    #[case] placement: ClosePlacement,
) {
    let observed = replacement_close(delay, mode, placement).await;
    assert_eq!(observed.frames.len(), 1, "only the replacement is written");
    assert!(
        observed
            .frames
            .first()
            .is_some_and(|frame| frame.contains(&b'R')),
        "the replacement's bytes are delivered"
    );
    assert!(
        observed.is_closing,
        "the handler's close still applies to the replacement"
    );
    let seen_mode = observed.seen_while_pending.map(|(seen, _started)| seen);
    assert_eq!(
        seen_mode,
        Some(mode),
        "the middleware saw the handler's close through the slot while it was pending"
    );
    match mode {
        CloseMode::Graceful { .. } => {
            assert!(
                observed.deadline.is_some(),
                "a graceful close keeps the handler's deadline"
            );
            assert_eq!(
                observed.dispatch,
                Dispatch::Continue,
                "a graceful close returns to the loop so its drain can run"
            );
        }
        CloseMode::Immediate => {
            assert!(
                observed.deadline.is_none(),
                "an immediate close records no deadline"
            );
            assert_eq!(
                observed.dispatch,
                Dispatch::Stop,
                "an immediate reply-close must not dispatch another request"
            );
        }
    }
}
