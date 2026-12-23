//! Unit tests for per-chunk generated headers in outbound streaming sends.

use std::io;

use rstest::rstest;

use super::send_streaming_infra::{create_send_client, spawn_receiving_server, test_body};
use crate::{
    byte_order::{read_network_u32, write_network_u32},
    client::{ChunkInfo, ClientError, SendStreamingConfig},
};

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

/// Four-byte big-endian length followed by a one-byte final flag.
fn length_and_flag(info: ChunkInfo) -> Vec<u8> {
    let mut header = Vec::with_capacity(5);
    let len = u32::try_from(info.len()).expect("test chunk fits in u32");
    header.extend_from_slice(&write_network_u32(len));
    header.push(u8::from(info.is_last()));
    header
}

/// Split a received frame into its header fields and body.
fn split_frame(frame: &[u8]) -> (usize, bool, &[u8]) {
    let len_bytes: [u8; 4] = frame
        .get(..4)
        .and_then(|slice| <[u8; 4]>::try_from(slice).ok())
        .expect("a four-byte length prefix");
    let len = usize::try_from(read_network_u32(len_bytes)).expect("length fits usize");
    let is_last = frame.get(4).copied().expect("a final flag") == 1;
    let body = frame.get(5..).expect("a body after the header");
    (len, is_last, body)
}

#[rstest]
#[tokio::test]
async fn headers_carry_each_chunks_length_and_final_flag() -> TestResult {
    let server = spawn_receiving_server().await?;
    let body = test_body(250);

    let body_slice = body.as_slice();
    let (outcome, received) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            let config = SendStreamingConfig::default()
                .with_chunk_size(100)
                .with_max_header_len(5);
            let outcome = client
                .send_streaming_with_header(length_and_flag, body_slice, config)
                .await?;
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(outcome)
        })
        .await?;
    if outcome.frames_sent() != 3 {
        return Err(format!("expected 3 frames, got {}", outcome.frames_sent()).into());
    }
    if received.len() != 3 {
        return Err(format!("server received {} frames", received.len()).into());
    }

    let mut reassembled = Vec::new();
    for (index, frame) in received.iter().enumerate() {
        let (declared_len, is_last, chunk) = split_frame(frame);
        if declared_len != chunk.len() {
            return Err(format!(
                "frame {index} declares {declared_len} bytes but carries {}",
                chunk.len()
            )
            .into());
        }
        let expected_last = index == received.len() - 1;
        if is_last != expected_last {
            return Err(format!("frame {index} final flag is {is_last}").into());
        }
        reassembled.extend_from_slice(chunk);
    }
    if reassembled != body {
        return Err("reassembled body does not match the source".into());
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_empty_body_emits_no_frames() -> TestResult {
    let server = spawn_receiving_server().await?;

    let (outcome, received) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            let config = SendStreamingConfig::default()
                .with_chunk_size(100)
                .with_max_header_len(5);
            let outcome = client
                .send_streaming_with_header(length_and_flag, &[][..], config)
                .await?;
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(outcome)
        })
        .await?;
    if outcome.frames_sent() != 0 {
        return Err(format!("expected no frames, got {}", outcome.frames_sent()).into());
    }
    if !received.is_empty() {
        return Err(format!("server received {} frames", received.len()).into());
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_missing_header_budget_is_rejected_before_writing() -> TestResult {
    let server = spawn_receiving_server().await?;

    let (error, received) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            let config = SendStreamingConfig::default().with_chunk_size(100);
            let error = client
                .send_streaming_with_header(length_and_flag, &[0_u8; 32][..], config)
                .await
                .expect_err("a dynamic header needs a declared length");
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(error)
        })
        .await?;
    match error {
        ClientError::Wireframe(crate::WireframeError::Io(err)) => {
            if err.kind() != io::ErrorKind::InvalidInput {
                return Err(format!("expected InvalidInput, got {:?}", err.kind()).into());
            }
        }
        other => return Err(format!("expected an I/O error, got {other:?}").into()),
    }

    if !received.is_empty() {
        return Err("no frame may be written after the configuration error".into());
    }
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_header_longer_than_declared_is_rejected_before_writing() -> TestResult {
    let server = spawn_receiving_server().await?;

    let (error, received) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            let config = SendStreamingConfig::default()
                .with_chunk_size(100)
                .with_max_header_len(3);
            let error = client
                .send_streaming_with_header(length_and_flag, &[0_u8; 32][..], config)
                .await
                .expect_err("the generated header exceeds its declaration");
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(error)
        })
        .await?;
    match error {
        ClientError::Wireframe(crate::WireframeError::Io(err)) => {
            if err.kind() != io::ErrorKind::InvalidInput {
                return Err(format!("expected InvalidInput, got {:?}", err.kind()).into());
            }
        }
        other => return Err(format!("expected an I/O error, got {other:?}").into()),
    }

    if !received.is_empty() {
        return Err("no frame may be written after the header rejection".into());
    }
    Ok(())
}
