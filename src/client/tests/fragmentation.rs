//! Unit tests for outbound client fragmentation.
//!
//! These pin the wire shape of a fragmented request and the error-hook
//! notification for a message that cannot be decoded into an envelope.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::send_streaming_infra::spawn_receiving_server;
use crate::{
    app::{Envelope, Packet},
    client::{ClientError, WireframeClient},
    correlation::CorrelatableFrame,
    fragment::decode_fragment_payload,
    serializer::{BincodeSerializer, Serializer},
};

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

/// A serializable message with no envelope structure.
#[derive(bincode::Encode, bincode::BorrowDecode)]
struct NotAnEnvelope(u8);

/// Decode one received frame into its envelope.
fn decode_envelope(frame: &[u8]) -> Result<Envelope, Box<dyn std::error::Error + Send + Sync>> {
    let (envelope, _consumed) = BincodeSerializer.deserialize(frame)?;
    Ok(envelope)
}

#[tokio::test]
async fn fragmented_request_emits_transport_fragments() -> TestResult {
    let mut server = spawn_receiving_server().await?;
    let mut client = WireframeClient::builder()
        .enable_fragmentation()
        .connect(server.addr)
        .await?;

    let payload = vec![0xa5_u8; 2048];
    let request = Envelope::new(7, Some(3), payload.clone());
    client.send(&request).await?;

    drop(client);
    let frames = server.collect_frames().await?;
    if frames.len() < 2 {
        return Err(format!("expected several fragments, got {} frames", frames.len()).into());
    }

    let mut reassembled = Vec::new();
    let mut expected_index = 0_u32;
    for frame in &frames {
        let envelope = decode_envelope(frame)?;
        if envelope.id() != 7 {
            return Err("every fragment must keep the envelope id".into());
        }
        if envelope.correlation_id() != Some(3) {
            return Err("every fragment must keep the correlation id".into());
        }
        let Some((header, fragment)) = decode_fragment_payload(envelope.payload_bytes())? else {
            return Err("every emitted frame must carry a fragment header".into());
        };
        if header.fragment_index().get() != expected_index {
            return Err(format!(
                "expected fragment {expected_index}, got {}",
                header.fragment_index().get()
            )
            .into());
        }
        expected_index = expected_index.saturating_add(1);
        reassembled.extend_from_slice(fragment);
    }

    if reassembled != payload {
        return Err("reassembled fragments must reproduce the request payload".into());
    }
    Ok(())
}

#[tokio::test]
async fn preparation_failure_notifies_the_error_hook() -> TestResult {
    let server = spawn_receiving_server().await?;
    let notified = Arc::new(AtomicBool::new(false));
    let flag = notified.clone();
    let mut client = WireframeClient::builder()
        .enable_fragmentation()
        .on_error(move |_error| {
            let callback_flag = flag.clone();
            async move {
                callback_flag.store(true, Ordering::SeqCst);
            }
        })
        .connect(server.addr)
        .await?;

    let error = client
        .send(&NotAnEnvelope(1))
        .await
        .expect_err("a non-envelope message cannot be fragmented");
    if !matches!(error, ClientError::FragmentPrepare(_)) {
        return Err(format!("expected FragmentPrepare, got {error:?}").into());
    }
    if !notified.load(Ordering::SeqCst) {
        return Err("the error hook must observe a preparation failure".into());
    }
    Ok(())
}
