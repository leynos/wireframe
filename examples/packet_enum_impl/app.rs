//! Application wiring for the `packet_enum` example.

use std::sync::Arc;

use wireframe::app::{Envelope, Result as AppResult, WireframeApp};

use super::{
    middleware::{DecodeMiddleware, handle_packet},
    serializer::PacketEnumSerializer,
};

/// Route identifier registered for the example's inner frame payload.
pub(crate) const ROUTE_ID: u32 = 1;

/// Application type used by this example's middleware and route wiring.
pub(crate) type App = WireframeApp<PacketEnumSerializer, (), Envelope>;

/// Assemble the example application with decoding middleware before its route.
///
/// # Errors
///
/// Returns an application error if the serializer or route registration is
/// rejected.
pub(crate) fn build_app() -> AppResult<App> {
    let app = App::with_serializer(PacketEnumSerializer::default())?;
    app.wrap(DecodeMiddleware)?
        .route(ROUTE_ID, Arc::new(handle_packet))
}
