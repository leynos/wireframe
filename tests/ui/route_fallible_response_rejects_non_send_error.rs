//! A protocol error raised by a handler must be `Send + Sync`.
//!
//! The application carries the error on a connection task that holds shared
//! references to its response state across suspension points, so a
//! thread-bound error such as one holding an `Rc` cannot be registered.
use std::{rc::Rc, sync::Arc};

use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    response::Response,
    serializer::BincodeSerializer,
};

/// Error that is `Debug + 'static` but neither `Send` nor `Sync`.
#[derive(Debug)]
struct ThreadBound(Rc<str>);

fn main() {
    let handler: ResponseHandler<Envelope, ThreadBound> =
        Arc::new(|_request: &Envelope, _| Box::pin(async { Response::Empty }));
    let _app = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("the application should build")
        .route_fallible_response(7, handler);
}
