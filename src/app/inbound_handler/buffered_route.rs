//! Selection of the service that answers one buffered message.
//!
//! A registered route is borrowed from the prepared table. When the
//! identifier has no route and the application registered a fallback, a
//! service is built for this dispatch alone from the fallback handler and the
//! incoming identifier, so the handler still sees the identity the peer sent.
//! Both dispatch paths (live and parked) use this selector, which keeps the
//! precedence rule in one place and leaves their warning-on-miss behaviour
//! identical when no fallback exists.

use std::collections::HashMap;

use super::super::{Packet, ResponseHandler, Route, middleware_types::erase_handler_error};
use crate::middleware::HandlerService;

#[cfg(test)]
#[path = "buffered_route_tests.rs"]
mod tests;

/// The service chosen to answer one buffered message.
pub(super) enum BufferedRoute<'a, E: Packet> {
    /// A service registered for the message identifier.
    Registered(&'a HandlerService<E>),
    /// A service built for this dispatch from the application fallback.
    Fallback(HandlerService<E>),
}

impl<E: Packet> BufferedRoute<'_, E> {
    /// Borrow the service this selection will dispatch through.
    pub(super) const fn service(&self) -> &HandlerService<E> {
        match self {
            Self::Registered(service) => service,
            Self::Fallback(service) => service,
        }
    }

    /// Return whether a registered route answered instead of the fallback.
    #[cfg(test)]
    pub(super) const fn is_registered(&self) -> bool { matches!(self, Self::Registered(_)) }

    /// Report a fallback dispatch with the message's correlation identifier.
    pub(super) fn log_fallback_dispatch(&self, correlation_id: Option<u64>) {
        if let Self::Fallback(service) = self {
            tracing::debug!(
                message_id = service.id(),
                correlation_id = ?correlation_id,
                "dispatching to fallback handler"
            );
        }
    }
}

/// Choose the service for a buffered message, preferring a registered route.
///
/// Returns `None` when the identifier has no route and the application
/// registered no fallback; the caller then keeps its warn-and-drop behaviour.
/// A fallback service is owned because the request's identifier is not known
/// until dispatch time, so no prepared service can exist for it.
pub(super) fn select_buffered_route<'a, E: Packet>(
    routes: &'a HashMap<u32, HandlerService<E>>,
    fallback: Option<&ResponseHandler<E>>,
    incoming_id: u32,
) -> Option<BufferedRoute<'a, E>> {
    if let Some(service) = routes.get(&incoming_id) {
        return Some(BufferedRoute::Registered(service));
    }
    let handler = fallback?.clone();
    Some(BufferedRoute::Fallback(HandlerService::from_owned_route(
        incoming_id,
        Route::Response(erase_handler_error(handler)),
    )))
}
