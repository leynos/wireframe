//! Compile-fail coverage for the `PreparedApp` fallback boundary.
//!
//! A fallback is registered while the application is still a builder.
//! Preparation consumes that builder, so the prepared form exposes no way to
//! install or replace a fallback after route chains have been transformed.
use std::sync::Arc;

use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    response::Response,
    serializer::BincodeSerializer,
};

#[tokio::main]
async fn main() {
    let handler: ResponseHandler<Envelope> = Arc::new(|_, _| {
        Box::pin(async { Response::<Envelope, ()>::Empty })
    });
    let prepared = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("builder")
        .prepare()
        .await
        .expect("prepared");
    let _ = prepared.fallback(handler);
}