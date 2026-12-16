//! A protocol with a non-unit `ProtocolError` installs and its routes register.
//!
//! `WireframeApp::with_protocol` accepts any `'static` protocol error, and
//! `route_fallible_response` accepts a handler that raises that type. An
//! inline `route_response` handler that names no error type must keep
//! compiling beside them, because `route_response` fixes the error to `()`.
use std::{io, sync::Arc};

use bytes::Bytes;
use wireframe::{
    WireframeError,
    app::{Envelope, Packet, ResponseHandler, WireframeApp},
    hooks::{ConnectionContext, WireframeProtocol},
    response::{FrameStream, Response},
    serializer::BincodeSerializer,
};

/// Protocol whose error type is not `()`.
struct IoProtocol;

impl WireframeProtocol for IoProtocol {
    type Frame = Bytes;
    type ProtocolError = io::Error;

    fn handle_error(&self, error: io::Error, _ctx: &mut ConnectionContext) { drop(error); }
}

/// Handler whose stream fails with the protocol's own error type.
fn failing() -> ResponseHandler<Envelope, io::Error> {
    Arc::new(|_request: &Envelope, _| {
        Box::pin(async {
            let frames: FrameStream<Envelope, io::Error> = Box::pin(futures::stream::iter(vec![
                Err(WireframeError::Protocol(io::Error::other("query cancelled"))),
            ]));
            Response::Stream(frames)
        })
    })
}

fn main() {
    let _app = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("the application should build")
        .route_fallible_response(1, failing())
        .expect("the typed route should register")
        .route_response(
            2,
            Arc::new(|request: &Envelope, _| {
                Box::pin(async move { Response::Single(Envelope::new(request.id(), None, vec![1])) })
            }),
        )
        .expect("the inline route should register")
        .with_protocol(IoProtocol);
}
