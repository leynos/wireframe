//! Reject a `from_fn` callback that forwards through the continuation.
//!
//! Awaiting `Next::call` borrows the continuation, so the callback's future
//! type varies with the connection lifetime. `from_fn` requires one future
//! type for every call; a forwarding callback uses `from_fn_boxed` instead.
use std::convert::Infallible;

use async_trait::async_trait;
use wireframe::middleware::{
    Next,
    Service,
    ServiceRequest,
    ServiceResponse,
    Transform,
    from_fn,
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
async fn forward(
    request: ServiceRequest<'static>,
    next: Next<'_, Inner>,
) -> Result<ServiceResponse, Infallible> {
    let _ = next.connection();
    next.call(request).await
}

/// Require `T` to wrap `Inner` as a transform.
fn require_transform<T: Transform<Inner>>(_middleware: &T) {}

fn main() {
    let middleware = from_fn(forward);
    require_transform(&middleware);
}