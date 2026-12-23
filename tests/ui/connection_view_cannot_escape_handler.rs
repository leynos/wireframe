//! Reject a handler-scoped view escaping the handler's call.
//!
//! The view lent to a handler borrows the connection state for that call, so it
//! cannot be stored where it would outlive the request.
use std::sync::Arc;

use wireframe::app::{ConnectionView, Envelope, Handler};

/// Keep a view beyond the call that lent it.
fn keep(_view: ConnectionView<'static>) {}

fn main() {
    let _handler: Handler<Envelope> = Arc::new(|_request: &Envelope, connection| {
        Box::pin(async move {
            keep(connection);
        })
    });
}