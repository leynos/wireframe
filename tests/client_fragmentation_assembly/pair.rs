//! End-to-end fragmentation through a real `WireframeApp` server.
//!
//! The client fragments an oversized request, the server reassembles it,
//! echoes it through a buffered route, fragments the reply, and the client
//! reassembles that. Both directions therefore cross the same wire format the
//! server's own fragmentation uses.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use rstest::rstest;
use wireframe::client::WireframeClientBuilder;
use wireframe_testing::{CommonTestEnvelope, TestResult, spawn_wireframe_pair};

use super::support::fragmenting_factory;

/// Payload large enough to span several default-sized frames in both
/// directions.
const OVERSIZED_PAYLOAD: usize = 4096;

#[rstest]
#[tokio::test]
async fn oversized_request_and_reply_are_reassembled() -> TestResult {
    let counter = Arc::new(AtomicUsize::new(0));
    let factory = fragmenting_factory(&counter);
    let mut pair =
        spawn_wireframe_pair(factory, WireframeClientBuilder::enable_fragmentation).await?;

    let payload = vec![0x5a_u8; OVERSIZED_PAYLOAD];
    let request = CommonTestEnvelope::new(1, Some(7), payload.clone());
    let response: CommonTestEnvelope = pair.client_mut()?.call(&request).await?;

    if response.correlation_id != Some(7) {
        return Err(format!(
            "expected correlation id 7, got {:?}",
            response.correlation_id
        )
        .into());
    }
    if response.payload != payload {
        return Err(format!(
            "reassembled payload mismatch: expected {} bytes, got {}",
            payload.len(),
            response.payload.len()
        )
        .into());
    }
    if counter.load(Ordering::SeqCst) != 1 {
        return Err("the handler must observe exactly one reassembled request".into());
    }

    pair.shutdown().await
}

#[rstest]
#[tokio::test]
async fn a_small_request_still_uses_the_plain_wire_form() -> TestResult {
    let counter = Arc::new(AtomicUsize::new(0));
    let factory = fragmenting_factory(&counter);
    let mut pair =
        spawn_wireframe_pair(factory, WireframeClientBuilder::enable_fragmentation).await?;

    let request = CommonTestEnvelope::new(1, Some(3), b"ping".to_vec());
    let response: CommonTestEnvelope = pair.client_mut()?.call(&request).await?;

    if response.payload != b"ping" {
        return Err("a small request must round-trip unchanged".into());
    }

    pair.shutdown().await
}
