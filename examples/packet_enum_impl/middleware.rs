//! Middleware that decodes and inspects the example's inner frame.

use std::{convert::Infallible, future::Future, pin::Pin};

use async_trait::async_trait;
use tracing::{info, warn};
use wireframe::{
    app::{ConnectionView, Envelope},
    middleware::{HandlerService, Service, ServiceRequest, ServiceResponse, Transform},
};

use super::{packet::ExamplePacket, preflight::decode_frame};

/// Middleware that decodes incoming frames and logs packet details.
pub(crate) struct DecodeMiddleware;

/// Service wrapper that handles frame decoding before invoking the inner service.
pub(crate) struct DecodeService<S> {
    /// Inner service invoked after decoding and observing the incoming frame.
    inner: S,
}

impl<S> DecodeService<S> {
    /// Wrap `inner` in the fail-closed decode guard.
    #[must_use]
    pub(crate) const fn new(inner: S) -> Self { Self { inner } }
}

#[async_trait]
impl<S> Service for DecodeService<S>
where
    S: Service<Error = Infallible> + Send + Sync,
{
    type Error = Infallible;

    async fn call(&self, req: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        match decode_frame(req.frame()) {
            Ok((frame, _)) => match frame.packet {
                ExamplePacket::Ping => info!("ping: {:?}", frame.headers),
                // Debug fields keep peer-controlled CR, LF and escape sequences
                // inside one log record, so chat text cannot forge lines (CWE-117).
                ExamplePacket::Chat { user, msg } => {
                    info!(user = ?user, msg = ?msg, "chat message");
                }
                ExamplePacket::Stats(values) => info!("stats: {values:?}"),
            },
            Err(error) => {
                warn!("Failed to decode frame: {error}");
                // Fail closed: an undecodable payload must not reach the
                // handler. The serializer normally rejects it earlier, so this
                // path is defence in depth.
                return Ok(ServiceResponse::new(Vec::new(), req.correlation_id()));
            }
        }

        self.inner.call(req).await
    }
}

#[async_trait]
impl Transform<HandlerService<Envelope>> for DecodeMiddleware {
    type Output = HandlerService<Envelope>;

    async fn transform(&self, service: HandlerService<Envelope>) -> Self::Output {
        let id = service.id();
        HandlerService::from_service(id, DecodeService::new(service))
    }
}

/// Route callback used to acknowledge a packet after middleware inspection.
pub(crate) fn handle_packet<'request>(
    _env: &'request Envelope,
    _connection: ConnectionView<'request>,
) -> Pin<Box<dyn Future<Output = ()> + Send + 'request>> {
    Box::pin(async {
        info!("packet received");
    })
}
