//! A fallback handler may read its request after an `await`.
//!
//! The handler future is tied to the borrowed request, so a fallback can
//! inspect the incoming identifier, correlation identifier, and payload once
//! an asynchronous operation has completed without copying them first.
use std::sync::Arc;

use wireframe::{
    app::{Envelope, Packet, ResponseHandler, WireframeApp},
    correlation::CorrelatableFrame,
    response::Response,
    serializer::BincodeSerializer,
};

/// Answer with the request's identity after yielding once.
async fn answer_after_yield(request: &Envelope) -> Response<Envelope, ()> {
    tokio::task::yield_now().await;
    Response::Single(Envelope::new(
        request.id(),
        request.correlation_id(),
        request.payload_bytes().to_vec(),
    ))
}

fn main() {
    let handler: ResponseHandler<Envelope> =
        Arc::new(|request: &Envelope, _| Box::pin(answer_after_yield(request)));
    let _app = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("the application should build")
        .fallback(handler);
}