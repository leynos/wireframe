//! Verifies a native application compiles without a serializer or envelope.
//!
//! The fixture deliberately imports nothing from the serializer, envelope or
//! bincode surface; only `wireframe::adapter` and `wireframe::server` appear.

#![forbid(unsafe_code)]

use std::convert::Infallible;

use bytes::BytesMut;
use wireframe::{
    adapter::{
        AbandonCause,
        ActionSink,
        CloseMode,
        Decoded,
        Disposition,
        FrameLimits,
        NativeAdapter,
        NativeDecoder,
        NativeEncoder,
        NativeFraming,
        NativeHandler,
        NativeRequestContext,
        Operation,
        OutboundSink,
    },
    app::ConnectionView,
    server::{Unbound, WireframeServer},
};

struct ByteFraming;

impl NativeFraming for ByteFraming {
    type Inbound = u8;
    type Outbound = u8;
    type Decoder = ByteDecoder;
    type Encoder = ByteEncoder;

    fn decoder(&self) -> ByteDecoder { ByteDecoder }

    fn encoder(&self) -> ByteEncoder { ByteEncoder }

    fn limits(&self) -> FrameLimits { FrameLimits::default() }
}

struct ByteDecoder;

impl NativeDecoder for ByteDecoder {
    type Frame = u8;
    type Error = Infallible;

    fn decode(&mut self, _src: &mut BytesMut) -> Result<Decoded<u8>, Infallible> {
        Ok(Decoded::NeedMoreBytes)
    }
}

struct ByteEncoder;

impl NativeEncoder for ByteEncoder {
    type Frame = u8;
    type Error = Infallible;

    fn encode(&mut self, _frame: u8, _dst: &mut BytesMut) -> Result<(), Infallible> { Ok(()) }
}

struct ByteAdapter;

impl NativeAdapter for ByteAdapter {
    type Inbound = u8;
    type Outbound = u8;
    type Request = u8;
    type Completion = u8;
    type ReplyContext = ();
    type State = ();
    type Error = Infallible;

    fn open(&self, _connection: &ConnectionView<'_>) {}

    fn classify(
        &self,
        _state: &mut (),
        _frame: u8,
        actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), Infallible> {
        actions.close(CloseMode::Graceful);
        Ok(())
    }

    // @codescene(disable:"Excess Number of Function Arguments") `NativeAdapter::complete` takes
    // the four contract inputs plus `&self`; the signature is prescribed by the approved
    // native adapter contract. (2026-12-24)
    fn complete(
        &self,
        _state: &mut (),
        _operation: Operation<()>,
        _completion: u8,
        _out: &mut OutboundSink<'_, u8>,
    ) -> Result<Disposition, Infallible> {
        Ok(Disposition::Continue)
    }

    fn abandon(&self, _state: &mut (), _operation: Operation<()>, _cause: AbandonCause) {}
}

struct ByteHandler;

impl NativeHandler<ByteAdapter> for ByteHandler {
    fn handle(
        &self,
        request: u8,
        _context: NativeRequestContext<'_>,
    ) -> impl std::future::Future<Output = u8> + Send {
        async move { request }
    }
}

fn main() {
    let app = wireframe::adapter::NativeApp::new(ByteAdapter, ByteFraming, ByteHandler);
    let _: WireframeServer<_, (), Unbound> = WireframeServer::new(move || app.clone());
}
