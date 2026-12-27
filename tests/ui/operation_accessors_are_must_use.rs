//! Discarding an `Operation` or `NativeRequestContext` accessor must be rejected.
//!
//! Both types are built by the driver only, so a downstream adapter and handler
//! are the only reachable callers. Their value-returning accessors are
//! `#[must_use]`, so discarding any of them must warn.
#![deny(unused_must_use)]

use std::convert::Infallible;

use wireframe::{
    adapter::{
        AbandonCause,
        ActionSink,
        Disposition,
        NativeAdapter,
        NativeHandler,
        NativeRequestContext,
        Operation,
        OutboundSink,
    },
    app::ConnectionView,
};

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
        _actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), Infallible> {
        Ok(())
    }

    // @codescene(disable:"Excess Number of Function Arguments") `NativeAdapter::complete` takes
    // the four contract inputs plus `&self`; the signature is prescribed by the approved
    // native adapter contract. (2026-12-26)
    fn complete(
        &self,
        _state: &mut (),
        operation: Operation<()>,
        _completion: u8,
        _out: &mut OutboundSink<'_, u8>,
    ) -> Result<Disposition, Infallible> {
        operation.ticket();
        operation.context();
        operation.into_parts();
        Ok(Disposition::Continue)
    }

    fn abandon(&self, _state: &mut (), _operation: Operation<()>, _cause: AbandonCause) {}
}

struct ByteHandler;

impl NativeHandler<ByteAdapter> for ByteHandler {
    fn handle(
        &self,
        request: u8,
        context: NativeRequestContext<'_>,
    ) -> impl std::future::Future<Output = u8> + Send {
        context.connection();
        context.ticket();
        async move { request }
    }
}

fn main() { let _ = (ByteAdapter, ByteHandler); }
