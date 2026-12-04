//! Tests for how middleware observes the connection a request arrived on.
//!
//! A [`Transform`]-built service reads the view straight from its request. A
//! [`from_fn`] callback cannot: its future type is fixed, so it is handed a
//! detached request and finds the view on the continuation instead. These
//! tests pin both halves of that contract, and that forwarding through
//! [`Next`] restores the view for the wrapped service.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::convert::Infallible;

use async_trait::async_trait;
use wireframe::{
    app::ConnectionView,
    middleware::{Next, Service, ServiceRequest, ServiceResponse, Transform, from_fn},
    session::ConnectionId,
};

/// Service that replies with the identifier its request's view reports.
///
/// A detached request yields `0`, which no connection is ever given.
struct ReportConnection;

#[async_trait]
impl Service for ReportConnection {
    type Error = Infallible;

    async fn call(&self, req: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        let id = req
            .connection()
            .connection_id()
            .map_or(0, |connection_id| connection_id.as_u64());
        Ok(ServiceResponse::new(
            id.to_string().into_bytes(),
            req.correlation_id(),
        ))
    }
}

/// Build a request that arrived on connection `id`.
fn request_on(id: u64) -> ServiceRequest<'static> {
    let view = ConnectionView::detached().with_connection_id(ConnectionId::new(id));
    ServiceRequest::new(vec![b'X'], Some(1)).with_connection(view)
}

/// Read the identifier [`ReportConnection`] replied with.
fn reported_id(response: &ServiceResponse) -> Option<u64> {
    std::str::from_utf8(response.frame()).ok()?.parse().ok()
}

#[tokio::test]
async fn a_service_reads_the_connection_from_its_request() {
    let response = ReportConnection
        .call(request_on(7))
        .await
        .expect("the service is infallible");

    assert_eq!(
        reported_id(&response),
        Some(7),
        "the service must see the connection its request arrived on"
    );
}

#[tokio::test]
async fn next_restores_the_connection_on_a_forwarded_request() {
    let view = ConnectionView::detached().with_connection_id(ConnectionId::new(9));
    let next = Next::new(&ReportConnection).with_connection(view);

    let response = next
        .call(ServiceRequest::new(Vec::new(), None))
        .await
        .expect("the service is infallible");

    assert_eq!(
        reported_id(&response),
        Some(9),
        "forwarding through the continuation must attach its connection"
    );
}

#[tokio::test]
async fn next_without_a_connection_leaves_the_request_as_it_is() {
    let next = Next::new(&ReportConnection);

    let response = next
        .call(request_on(4))
        .await
        .expect("the service is infallible");

    assert_eq!(
        reported_id(&response),
        Some(4),
        "a continuation with no view must not detach the request"
    );
}

/// A `from_fn` future may own its request across an `await`.
///
/// The callback discards the continuation and keeps the request, which only
/// type-checks because the adapter hands it a `'static` request.
#[tokio::test]
async fn from_fn_future_may_own_the_request_across_an_await() {
    let middleware = from_fn(
        |request: ServiceRequest<'static>, _next: Next<'_, ReportConnection>| async move {
            tokio::task::yield_now().await;
            let correlation_id = request.correlation_id();
            Ok::<_, Infallible>(ServiceResponse::new(request.into_inner(), correlation_id))
        },
    );
    let service = middleware.transform(ReportConnection).await;

    let response = service
        .call(request_on(3))
        .await
        .expect("the middleware is infallible");

    assert_eq!(
        response.frame(),
        b"X",
        "the callback must answer with the request it kept"
    );
}

/// A `from_fn` callback reads the connection from its continuation.
#[tokio::test]
async fn from_fn_callback_reads_the_connection_from_next() {
    let middleware = from_fn(
        |request: ServiceRequest<'static>, next: Next<'_, ReportConnection>| {
            let seen = next
                .connection()
                .connection_id()
                .map_or(0, |connection_id| connection_id.as_u64());
            let is_detached = request.connection().connection_id().is_none();
            let frame = format!("{seen} detached={is_detached}").into_bytes();
            std::future::ready(Ok::<_, Infallible>(ServiceResponse::new(frame, None)))
        },
    );
    let service = middleware.transform(ReportConnection).await;

    let response = service
        .call(request_on(6))
        .await
        .expect("the middleware is infallible");

    assert_eq!(
        response.frame(),
        b"6 detached=true",
        "the continuation must carry the view and the request must be detached"
    );
}
