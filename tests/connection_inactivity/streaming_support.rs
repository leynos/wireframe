//! Scaffolding shared by the streaming-route inactivity tests.
//!
//! These tests need requests that span several frames, so they install the
//! test assembly protocol and a streaming route beside a buffered one.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use tokio::time::sleep;
use wireframe::{
    app::{Envelope, Handler, StreamingHandler},
    inactivity::InactivityConfig,
    message_assembler::MessageKey,
    request::{RequestBodyStream, RequestParts},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{TestAssembler, first_frame_payload},
};
use wireframe_testing::TestResult;

use crate::inactivity_support::{InactivityApp, PERIOD, ROUTE, wire_frame};

/// Route served by the streaming handler.
pub const STREAMING_ROUTE: u32 = 2;

/// Route no handler is registered for.
pub const UNREGISTERED_ROUTE: u32 = 99;

/// Virtual time at which a whole message is sent.
pub const WHOLE_MESSAGE_AT: Duration = Duration::from_secs(10);

/// How long the delayed handler waits before it answers.
pub const HANDLER_DELAY: Duration = Duration::from_secs(20);

/// Handler that accepts a request and replies with nothing.
pub fn silent_handler() -> Handler<Envelope> { Arc::new(|_env: &Envelope, _| Box::pin(async {})) }

/// Streaming handler that answers after `delay` without reading its body.
///
/// Depending on the test, the request may still be arriving when the reply is
/// produced, or it may already be complete; the tests exercise both.
pub fn early_replier(delay: Duration) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, _body: RequestBodyStream, _| {
        Box::pin(async move {
            sleep(delay).await;
            Some(Bytes::from_static(b"early"))
        })
    })
}

/// Build an application with a streaming route, a buffered route, and a
/// deadline under the default rule.
pub fn app(streaming: StreamingHandler) -> TestResult<InactivityApp> {
    Ok(InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD))
        .with_message_assembler(TestAssembler)
        .streaming_route(STREAMING_ROUTE, streaming)?
        .route(ROUTE, silent_handler())?)
}

/// Encode one frame of the test assembly protocol for `route`.
///
/// `is_last` says whether the frame completes its message.
pub fn assembly_frame(route: u32, key: u64, is_last: bool) -> TestResult<Vec<u8>> {
    let payload = first_frame_payload(MessageKey(key), b"body", is_last, None)?;
    let envelope = Envelope::new(route, Some(7), payload);
    wire_frame(&BincodeSerializer.serialize(&envelope)?)
}
