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

/// What the middleware saw while it held the exchange open.
///
/// The middleware reads two things after the route returns and before it
/// replaces the body: the close recorded on the route's [`ServiceResponse`],
/// and the actor's drain deadline. Both are recorded before the middleware
/// parks, and the test opens the gate only after they appear here, so the
/// deadline is proven to exist while middleware is still running rather than
/// at delivery.
#[derive(Default)]
struct SlotObservation {
    /// The close the route's response reported, with its start instant.
    close: std::sync::Mutex<Option<(CloseMode, Instant)>>,
    /// The actor's drain deadline read mid-exchange.
    deadline: std::sync::Mutex<Option<Instant>>,
    /// Whether the middleware has recorded both readings and is parked.
    parked: std::sync::atomic::AtomicBool,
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

    /// Record the actor's drain deadline.
    fn record_deadline(&self, deadline: Option<Instant>) {
        *self.deadline.lock().expect("deadline lock") = deadline;
    }

    /// Mark the middleware as parked, so the drive may open the gate.
    fn mark_parked(&self) {
        self.parked
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// The close the middleware observed mid-exchange.
    fn observed(&self) -> Option<(CloseMode, Instant)> {
        *self.close.lock().expect("observation lock")
    }

    /// The drain deadline the middleware observed mid-exchange.
    fn deadline_while_pending(&self) -> Option<Instant> {
        *self.deadline.lock().expect("deadline lock")
    }

    /// Whether the middleware has recorded its readings and parked.
    fn is_parked(&self) -> bool { self.parked.load(std::sync::atomic::Ordering::Acquire) }
}

/// Gate the middleware parks on so the test can inspect the live connection.
///
/// Every gate a test hands out is opened before the drive returns, so the
/// exchange always completes; only the timing of the replacement varies.
#[derive(Default)]
struct PendingGate {
    /// Whether the parked middleware may continue.
    open: std::sync::Mutex<bool>,
    /// Wakes the parked middleware when the test opens the gate.
    notify: tokio::sync::Notify,
}

impl PendingGate {
    /// Park until the test opens the gate.
    async fn wait(&self) {
        loop {
            if *self.open.lock().expect("gate lock") {
                return;
            }
            self.notify.notified().await;
        }
    }

    /// Open the gate so the pending middleware can finish.
    fn open(&self) {
        *self.open.lock().expect("gate lock") = true;
        self.notify.notify_one();
    }
}

/// Middleware that calls a route and then replaces its response.
///
/// `pending` records what the live connection shows and parks on a gate,
/// which models middleware awaiting a slow step while the handler's close is
/// already published. Without `pending` the middleware yields once.
struct Replacing<S> {
    /// Wrapped route service.
    inner: S,
    /// Whether to record and park on the gate before replacing.
    pending: bool,
    /// The gate a pending middleware waits on.
    gate: Arc<PendingGate>,
    /// Close control the connection shares with the actor.
    control: Arc<crate::close::CloseControl>,
    /// Shared record of what the middleware observed.
    observation: Arc<SlotObservation>,
}

#[async_trait]
impl<S> Service for Replacing<S>
where
    S: Service<Error = Infallible> + Send + Sync,
{
    type Error = Infallible;

    async fn call(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        let handler_reply = self.inner.call(request).await?;
        self.observation.record_from(&handler_reply);
        if self.pending {
            // The connection's select observes the filled slot only when this
            // middleware suspends, so yield until the actor reports the
            // deadline it will drain by, then park. An immediate close never
            // records one; the bounded loop ends with whatever was read.
            for _ in 0..128 {
                tokio::task::yield_now().await;
                if let Some(deadline) = self.control.drain_deadline() {
                    self.observation.record_deadline(Some(deadline));
                    break;
                }
            }
            self.observation.mark_parked();
            self.gate.wait().await;
        } else {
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
    Arc::new(move |request: &Envelope, _| {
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
    /// The drain deadline the middleware saw while it was pending, if any.
    deadline_while_pending: Option<Instant>,
}

/// Drive one response through a replacing middleware and report what closed.
async fn replacement_close(
    pending: bool,
    mode: CloseMode,
    placement: ClosePlacement,
) -> ReplacementClose {
    let route = HandlerService::<Envelope>::from_owned_route(
        7,
        Route::Response(closing_handler(mode, placement)),
    );
    let observation = Arc::new(SlotObservation::default());
    let gate = Arc::new(PendingGate::default());
    let mut harness = CloseHarness::new(FramePipeline::new(None));
    let control = Arc::clone(&harness.close_control);
    let service = HandlerService::<Envelope>::from_service(
        7,
        Replacing {
            inner: route,
            pending,
            gate: Arc::clone(&gate),
            control: Arc::clone(&control),
            observation: Arc::clone(&observation),
        },
    );

    // A pending middleware parks on its gate; once it has recorded what the
    // live connection shows, the gate is opened so the drive always completes.
    let dispatch = {
        let future = async {
            let ctx = harness.context();
            forward_response(Envelope::new(7, Some(3), vec![1]), &service, ctx).await
        };
        let mut drive = std::pin::pin!(future);
        if pending {
            tokio::select! {
                biased;
                result = &mut drive => result,
                () = wait_until_observed(&observation) => {
                    gate.open();
                    drive.await
                }
            }
        } else {
            drive.await
        }
        .expect("the replacement is delivered")
    };
    ReplacementClose {
        frames: std::mem::take(&mut harness.sink.frames),
        deadline: control.drain_deadline(),
        is_closing: control.is_closing(),
        dispatch,
        seen_while_pending: observation.observed(),
        deadline_while_pending: observation.deadline_while_pending(),
    }
}

/// Wait until the pending middleware has recorded its readings and parked.
///
/// The drive opens the gate only after this returns, so the deadline the test
/// asserts on was read while the middleware was genuinely mid-exchange rather
/// than after the connection had already delivered the reply.
async fn wait_until_observed(observation: &SlotObservation) {
    while !observation.is_parked() {
        tokio::task::yield_now().await;
    }
}

/// A replacement keeps the handler's close, whatever its mode and timing.
#[rstest::rstest]
#[case::yielding_graceful(
    false,
    CloseMode::graceful(std::time::Duration::from_secs(5)),
    ClosePlacement::Bare
)]
#[case::yielding_immediate(false, CloseMode::Immediate, ClosePlacement::Bare)]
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
    #[case] pending: bool,
    #[case] mode: CloseMode,
    #[case] placement: ClosePlacement,
) {
    let observed = replacement_close(pending, mode, placement).await;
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
    // Only a parked middleware reads the actor's deadline mid-exchange. When it
    // did, the value it saw is the deadline the connection later drained by, so
    // the close was published while middleware was still running rather than at
    // delivery.
    let pending_deadline = if pending {
        observed.deadline_while_pending
    } else {
        None
    };
    match mode {
        CloseMode::Graceful { .. } => {
            assert!(
                observed.deadline.is_some(),
                "a graceful close keeps the handler's deadline"
            );
            if pending {
                assert_eq!(
                    pending_deadline, observed.deadline,
                    "the deadline the middleware saw mid-exchange is the one the actor drained by"
                );
            }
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
                pending_deadline, None,
                "an immediate close records no deadline while middleware is pending either"
            );
            assert_eq!(
                observed.dispatch,
                Dispatch::Stop,
                "an immediate reply-close must not dispatch another request"
            );
        }
    }
}
