//! Accept a forwarding callback through `from_fn_boxed`.
//!
//! The callback returns a boxed future bounded by the continuation's lifetime,
//! so awaiting `Next::call` type-checks and the adapter is a transform.
use std::convert::Infallible;

use async_trait::async_trait;
use wireframe::middleware::{
    BoxedMiddlewareFuture,
    Next,
    Service,
    ServiceRequest,
    ServiceResponse,
    Transform,
    from_fn_boxed,
};

/// Service the forwarding callback delegates to.
struct Inner;

#[async_trait]
impl Service for Inner {
    type Error = Infallible;

    async fn call(&self, _req: ServiceRequest<'_>) -> Result<ServiceResponse, Infallible> {
        Ok(ServiceResponse::default())
    }
}

/// Callback that reads the view and forwards through the continuation.
fn forward<'a>(
    request: ServiceRequest<'static>,
    next: Next<'a, Inner>,
) -> BoxedMiddlewareFuture<'a, Infallible> {
    Box::pin(async move {
        let _ = next.connection();
        next.call(request).await
    })
}

/// Require `T` to wrap `Inner` as a transform.
fn require_transform<T: Transform<Inner>>(_middleware: &T) {}

fn main() {
    let middleware = from_fn_boxed(forward);
    require_transform(&middleware);
}