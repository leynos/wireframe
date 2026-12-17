//! Unit tests for outbound client fragmentation.
//!
//! These pin the wire shape of a fragmented request and the error-hook
//! notification for a message that cannot be decoded into an envelope.

use std::{
    io,
    num::NonZeroUsize,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use super::send_streaming_infra::spawn_receiving_server;
use crate::{
    app::{Envelope, Packet},
    client::{
        ClientCodecConfig,
        ClientError,
        WireframeClient,
        send_pipeline::classify_write_error,
    },
    correlation::CorrelatableFrame,
    fragment::{FragmentationConfig, decode_fragment_payload},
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
    let server = spawn_receiving_server().await?;

    let payload = vec![0xa5_u8; 2048];
    let sent_payload = payload.clone();
    let frames = server
        .run_guarded(|addr| async move {
            let mut client = WireframeClient::builder()
                .enable_fragmentation()
                .connect(addr)
                .await?;
            client
                .send(&Envelope::new(7, Some(3), sent_payload))
                .await?;

            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(())
        })
        .await?
        .1;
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

#[test]
fn a_write_failure_after_one_frame_is_a_partial_write() {
    let transport = |kind| ClientError::from(io::Error::new(kind, "transport"));

    let first_frame = classify_write_error(transport(io::ErrorKind::BrokenPipe), 0);
    assert!(
        matches!(first_frame, ClientError::Wireframe(_)),
        "a first-frame transport error must keep its classification"
    );

    let partial = classify_write_error(transport(io::ErrorKind::BrokenPipe), 1);
    match partial {
        ClientError::PartialWrite { frames_sent, .. } => {
            assert_eq!(
                frames_sent, 1,
                "the partial write must report its frame count"
            );
        }
        other => panic!("expected PartialWrite, got {other:?}"),
    }
}

#[tokio::test]
async fn a_smaller_codec_rejects_a_config_sized_for_the_old_one() -> TestResult {
    let config = FragmentationConfig::for_frame_budget(
        1024,
        NonZeroUsize::new(4096).ok_or("non-zero message size")?,
        Duration::from_secs(5),
    )
    .ok_or("the frame budget has room for fragments")?;

    let result = WireframeClient::builder()
        .fragmentation(Some(config))
        .with_codec(ClientCodecConfig::default().max_frame_length(128))
        .connect("127.0.0.1:9".parse()?)
        .await;

    match result {
        Err(ClientError::IncompatibleFragmentation { .. }) => Ok(()),
        other => Err(format!("expected IncompatibleFragmentation, got {other:?}").into()),
    }
}

#[tokio::test]
async fn preparation_failure_notifies_the_error_hook() -> TestResult {
    let server = spawn_receiving_server().await?;

    let ((error, notified), _frames) = server
        .run_guarded(send_non_envelope_under_fragmentation)
        .await?;
    if !matches!(error, ClientError::FragmentPrepare(_)) {
        return Err(format!("expected FragmentPrepare, got {error:?}").into());
    }
    if !notified.load(Ordering::SeqCst) {
        return Err("the error hook must observe a preparation failure".into());
    }
    Ok(())
}

/// Connect a fragmenting client with an error hook, send a non-envelope, and
/// report the send error plus whether the hook fired.
///
/// Kept as a named function so the guarded body stays shallow: nesting the
/// builder and the callback inside `run_guarded`'s closure trips Clippy's
/// `excessive_nesting`.
async fn send_non_envelope_under_fragmentation(
    addr: std::net::SocketAddr,
) -> crate::testkit::TestResult<(ClientError, Arc<AtomicBool>)> {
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
        .connect(addr)
        .await?;

    let error = client
        .send(&NotAnEnvelope(1))
        .await
        .expect_err("a non-envelope message cannot be fragmented");
    // Drop the client so the server observes EOF and can be joined.
    drop(client);
    Ok((error, notified))
}
