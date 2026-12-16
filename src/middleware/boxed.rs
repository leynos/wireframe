//! Middleware from callbacks that return boxed futures.
//!
//! [`from_fn`](super::from_fn) requires its callback to name one future type
//! for every call, so the future cannot borrow the [`Next`] continuation. A
//! callback that forwards with [`Next::call`] must borrow it, and its future
//! type therefore varies with the connection's lifetime. [`from_fn_boxed`]
//! accepts such a callback by bounding the future it returns with that
//! lifetime; the callback pays for it by boxing the future.
//!
//! As with [`from_fn`](super::from_fn), the request handed to the callback is
//! detached from its connection and the continuation carries the view, so
//! forwarding re-attaches it.

use std::{future::Future, pin::Pin};

use async_trait::async_trait;

use super::{Next, Service, ServiceRequest, ServiceResponse, Transform};
use crate::app::ConnectionView;

/// Future a [`from_fn_boxed`] callback returns.
///
/// The lifetime is the continuation's, so the future may borrow the [`Next`]
/// it forwards to.
pub type BoxedMiddlewareFuture<'a, E> =
    Pin<Box<dyn Future<Output = Result<ServiceResponse, E>> + Send + 'a>>;

/// Middleware built from a boxed-future callback.
///
/// Created by [`from_fn_boxed`]; the callback runs once per request.
pub struct FromFnBoxed<F> {
    /// User callback invoked once for each request.
    f: F,
}

impl<F> FromFnBoxed<F> {
    /// Construct middleware from the provided callback.
    pub const fn new(f: F) -> Self { Self { f } }
}

/// Create middleware from a callback that returns a boxed future.
///
/// Use this adapter instead of [`from_fn`](super::from_fn) when the callback
/// awaits [`Next::call`]: the continuation is borrowed across that await, so
/// the callback's future cannot be one fixed type for every call. A named
/// function with an explicit lifetime is the clearest way to write it.
///
/// # Examples
///
/// ```
/// use std::convert::Infallible;
///
/// use async_trait::async_trait;
/// use wireframe::middleware::{
///     BoxedMiddlewareFuture,
///     Next,
///     Service,
///     ServiceRequest,
///     ServiceResponse,
///     Transform,
///     from_fn_boxed,
/// };
///
/// struct Inner;
///
/// #[async_trait]
/// impl Service for Inner {
///     type Error = Infallible;
///
///     async fn call(&self, _req: ServiceRequest<'_>) -> Result<ServiceResponse, Infallible> {
///         Ok(ServiceResponse::default())
///     }
/// }
///
/// fn forward<'a>(
///     request: ServiceRequest<'static>,
///     next: Next<'a, Inner>,
/// ) -> BoxedMiddlewareFuture<'a, Infallible> {
///     Box::pin(async move { next.call(request).await })
/// }
///
/// let middleware = from_fn_boxed(forward);
/// # futures::executor::block_on(async {
/// #     let _service = middleware.transform(Inner).await;
/// # });
/// ```
pub const fn from_fn_boxed<F>(f: F) -> FromFnBoxed<F> { FromFnBoxed::new(f) }

/// Service wrapper that applies a boxed-future middleware callback.
///
/// Created by [`FromFnBoxed::transform`], this type owns the wrapped service
/// and the callback value.
pub struct BoxedFnService<S, F> {
    /// Wrapped service invoked by the continuation.
    service: S,
    /// Callback invoked for each request.
    f: F,
}

#[async_trait]
impl<S, F> Service for BoxedFnService<S, F>
where
    S: Service + 'static,
    F: for<'a> Fn(ServiceRequest<'static>, Next<'a, S>) -> BoxedMiddlewareFuture<'a, S::Error>
        + Send
        + Sync
        + 'static,
{
    type Error = S::Error;

    async fn call(&self, req: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        // The request is detached so the callback may own it; the continuation
        // carries the view back to the wrapped service, which `Next::call`
        // re-attaches on the forwarded request.
        let connection = req.connection().clone();
        let next = Next::new(&self.service).with_connection(connection);
        (self.f)(req.with_connection(ConnectionView::detached()), next).await
    }
}

#[async_trait]
impl<S, F> Transform<S> for FromFnBoxed<F>
where
    S: Service + 'static,
    F: for<'a> Fn(ServiceRequest<'static>, Next<'a, S>) -> BoxedMiddlewareFuture<'a, S::Error>
        + Send
        + Sync
        + Clone
        + 'static,
{
    type Output = BoxedFnService<S, F>;

    async fn transform(&self, service: S) -> Self::Output {
        BoxedFnService {
            service,
            f: self.f.clone(),
        }
    }
}
