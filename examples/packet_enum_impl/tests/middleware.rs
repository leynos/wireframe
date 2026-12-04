//! Coverage for the middleware's fail-closed decode branch.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use wireframe::middleware::{Service, ServiceRequest, ServiceResponse};

use super::{CORRELATION_ID, encode_inner, huge_header_count_payload};
use crate::packet_enum_impl::{
    middleware::DecodeService,
    packet::{ExamplePacket, Frame},
};

/// Inner service that records whether the middleware forwarded a request.
struct RecordingService {
    /// Set when the inner service is invoked.
    called: Arc<AtomicBool>,
}

#[async_trait]
impl Service for RecordingService {
    type Error = std::convert::Infallible;

    async fn call(&self, _req: ServiceRequest<'_>) -> Result<ServiceResponse, Self::Error> {
        self.called.store(true, Ordering::SeqCst);
        Ok(ServiceResponse::default())
    }
}

#[tokio::test]
async fn malformed_frames_do_not_reach_the_inner_service() {
    let called = Arc::new(AtomicBool::new(false));
    let service = DecodeService::new(RecordingService {
        called: Arc::clone(&called),
    });
    let request = ServiceRequest::new(huge_header_count_payload(), Some(CORRELATION_ID));

    let response = service
        .call(request)
        .await
        .expect("middleware is infallible");

    assert!(
        !called.load(Ordering::SeqCst),
        "an undecodable payload must not reach the inner service"
    );
    assert!(
        response.frame().is_empty(),
        "the fail-closed response payload must stay empty"
    );
    assert_eq!(
        response.correlation_id(),
        Some(CORRELATION_ID),
        "the fail-closed response must preserve the correlation id"
    );
}

#[tokio::test]
async fn valid_frames_reach_the_inner_service() {
    let called = Arc::new(AtomicBool::new(false));
    let service = DecodeService::new(RecordingService {
        called: Arc::clone(&called),
    });
    let payload = encode_inner(&Frame {
        headers: HashMap::new(),
        packet: ExamplePacket::Ping,
    });
    let request = ServiceRequest::new(payload, None);

    let response = service
        .call(request)
        .await
        .expect("middleware is infallible");

    assert!(
        called.load(Ordering::SeqCst),
        "a valid payload must reach the inner service"
    );
    assert!(
        response.frame().is_empty(),
        "the recording service returns an empty response"
    );
}
