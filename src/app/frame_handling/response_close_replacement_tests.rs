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

/// Middleware that calls a route and then replaces its response.
///
/// `delay` yields once before replacing, which models middleware that awaits
/// something after the handler has returned.
struct Replacing<S> {
    /// Wrapped route service.
    inner: S,
    /// Whether to yield before returning the replacement.
    delay: bool,
}

#[async_trait]
impl<S> Service for Replacing<S>
where
    S: Service<Error = Infallible> + Send + Sync,
{
    type Error = Infallible;

    async fn call(&self, request: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        let _handler_reply = self.inner.call(request).await?;
        if self.delay {
            tokio::task::yield_now().await;
        }
        Ok(ServiceResponse::new(vec![b'R'], None))
    }
}

/// A route handler that replies and asks for `mode`.
fn closing_handler(mode: CloseMode) -> ResponseHandler<Envelope, ErasedProtocolError> {
    Arc::new(move |request: &Envelope, _| {
        let id = request.id();
        Box::pin(
            async move { Response::Single(Envelope::new(id, None, vec![b'H'])).close_after(mode) },
        )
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
}

/// Drive one response through a replacing middleware and report what closed.
async fn replacement_close(delay: bool, mode: CloseMode) -> ReplacementClose {
    let route =
        HandlerService::<Envelope>::from_owned_route(7, Route::Response(closing_handler(mode)));
    let service = HandlerService::<Envelope>::from_service(
        7,
        Replacing {
            inner: route,
            delay,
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
    }
}

/// A replacement keeps the handler's close, whatever its mode and timing.
#[rstest::rstest]
#[case::same_poll_graceful(false, CloseMode::graceful(std::time::Duration::from_secs(5)))]
#[case::same_poll_immediate(false, CloseMode::Immediate)]
#[case::delayed_graceful(true, CloseMode::graceful(std::time::Duration::from_secs(5)))]
#[case::delayed_immediate(true, CloseMode::Immediate)]
#[tokio::test]
async fn a_replacement_delivers_and_keeps_the_handlers_close(
    #[case] delay: bool,
    #[case] mode: CloseMode,
) {
    let observed = replacement_close(delay, mode).await;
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
