//! Unit tests for outbound streaming send API (`send_streaming`).

use std::{io, sync::atomic::Ordering};

use rstest::rstest;

use super::send_streaming_infra::{
    DEFAULT_MAX_FRAME,
    create_send_client,
    create_send_client_with_error_hook,
    create_send_client_with_max_frame,
    protocol_header,
    spawn_dropping_server,
    spawn_receiving_server,
    test_body,
};
use crate::{
    client::{ClientError, SendStreamingConfig, SendStreamingOutcome},
    testkit::TestResult,
};

/// Spawn a server, send a body of `body_size` bytes with the given
/// `chunk_size`, and verify both the client outcome and the number of
/// frames the server received.
async fn test_frames_sent_for_body(
    protocol_header: &[u8],
    body_size: usize,
    chunk_size: usize,
    expected_frames: u64,
) -> TestResult {
    let server = spawn_receiving_server().await?;

    let body = if body_size == 0 {
        Vec::new()
    } else {
        test_body(body_size)
    };

    let (outcome, received) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            let config = SendStreamingConfig::default().with_chunk_size(chunk_size);
            let outcome = client
                .send_streaming(protocol_header, &body[..], config)
                .await?;
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(outcome)
        })
        .await?;

    if outcome.frames_sent() != expected_frames {
        return Err(format!(
            "expected {expected_frames} frames, got {}",
            outcome.frames_sent()
        )
        .into());
    }

    let expected_len = usize::try_from(expected_frames)?;
    if received.len() != expected_len {
        return Err(format!(
            "server should receive {expected_frames} frames, got {}",
            received.len()
        )
        .into());
    }

    Ok(())
}

// -----------------------------------------------------------------------
// Core chunking behaviour
// -----------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn emits_correct_number_of_frames(protocol_header: Vec<u8>) -> TestResult {
    test_frames_sent_for_body(&protocol_header, 300, 100, 3).await
}

#[rstest]
#[tokio::test]
async fn frame_payload_contains_correct_body_bytes(protocol_header: Vec<u8>) -> TestResult {
    let server = spawn_receiving_server().await?;
    let body = test_body(250);

    let body_slice = body.as_slice();
    let header_slice = protocol_header.as_slice();
    let (outcome, received) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            let config = SendStreamingConfig::default().with_chunk_size(100);
            let outcome = client
                .send_streaming(header_slice, body_slice, config)
                .await?;
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(outcome)
        })
        .await?;

    if outcome.frames_sent() != 3 {
        return Err(format!("expected 3 frames, got {}", outcome.frames_sent()).into());
    }

    let hlen = protocol_header.len();

    let f0 = received.first().ok_or("missing frame 0")?;
    let f1 = received.get(1).ok_or("missing frame 1")?;
    let f2 = received.get(2).ok_or("missing frame 2")?;

    // First frame: header + body[0..100]
    let f0_body = f0.get(hlen..).ok_or("frame 0 shorter than header")?;
    let expected_0 = body.get(..100).ok_or("body shorter than 100")?;
    if f0_body != expected_0 {
        return Err("frame 0 body mismatch".into());
    }
    // Second frame: header + body[100..200]
    let f1_body = f1.get(hlen..).ok_or("frame 1 shorter than header")?;
    let expected_1 = body.get(100..200).ok_or("body shorter than 200")?;
    if f1_body != expected_1 {
        return Err("frame 1 body mismatch".into());
    }
    // Third frame: header + body[200..250]
    let f2_body = f2.get(hlen..).ok_or("frame 2 shorter than header")?;
    let expected_2 = body.get(200..250).ok_or("body shorter than 250")?;
    if f2_body != expected_2 {
        return Err("frame 2 body mismatch".into());
    }

    Ok(())
}

#[rstest]
#[tokio::test]
async fn exact_chunk_boundary_produces_single_frame(protocol_header: Vec<u8>) -> TestResult {
    test_frames_sent_for_body(&protocol_header, 100, 100, 1).await
}

#[rstest]
#[tokio::test]
async fn partial_final_chunk(protocol_header: Vec<u8>) -> TestResult {
    let server = spawn_receiving_server().await?;
    let body = test_body(101);

    let body_slice = body.as_slice();
    let header_slice = protocol_header.as_slice();
    let (outcome, received) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            let config = SendStreamingConfig::default().with_chunk_size(100);
            let outcome = client
                .send_streaming(header_slice, body_slice, config)
                .await?;
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(outcome)
        })
        .await?;

    if outcome.frames_sent() != 2 {
        return Err(format!(
            "101 bytes should produce 2 frames, got {}",
            outcome.frames_sent()
        )
        .into());
    }

    let hlen = protocol_header.len();
    let last_frame = received.get(1).ok_or("missing frame 1")?;
    let body_len = last_frame
        .len()
        .checked_sub(hlen)
        .ok_or("frame shorter than header")?;
    if body_len != 1 {
        return Err(format!("last frame should have 1 body byte, got {body_len}").into());
    }

    Ok(())
}

#[rstest]
#[tokio::test]
async fn empty_body_sends_zero_frames(protocol_header: Vec<u8>) -> TestResult {
    test_frames_sent_for_body(&protocol_header, 0, 100, 0).await
}

// -----------------------------------------------------------------------
// Chunk size derivation
// -----------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn auto_derives_chunk_size_from_max_frame_length(protocol_header: Vec<u8>) -> TestResult {
    let server = spawn_receiving_server().await?;

    let hlen = protocol_header.len();
    let expected_chunk = DEFAULT_MAX_FRAME - hlen;

    // Body is exactly 2 * expected_chunk bytes so we get exactly 2 frames.
    let body = test_body(expected_chunk * 2);

    let body_slice = body.as_slice();
    let header_slice = protocol_header.as_slice();
    let (outcome, received) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            // No explicit chunk_size, so it is derived from the max frame.
            let config = SendStreamingConfig::default();
            let outcome = client
                .send_streaming(header_slice, body_slice, config)
                .await?;
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(outcome)
        })
        .await?;

    if outcome.frames_sent() != 2 {
        return Err(format!("expected 2 frames, got {}", outcome.frames_sent()).into());
    }
    // Each frame should be exactly max_frame_length bytes.
    for (i, frame) in received.iter().enumerate() {
        if frame.len() != DEFAULT_MAX_FRAME {
            return Err(format!(
                "frame {i} should be {DEFAULT_MAX_FRAME} bytes, got {}",
                frame.len()
            )
            .into());
        }
    }

    Ok(())
}

/// Assert that a `send_streaming` result is an I/O error with the
/// expected `ErrorKind`.
///
/// Shared with [`super::send_streaming_timeout`], which asserts the same error
/// contract on the deadline path.
pub(super) fn assert_io_error(
    result: Result<SendStreamingOutcome, ClientError>,
    expected: io::ErrorKind,
) -> TestResult {
    let err = result.err().ok_or("expected error, got Ok")?;
    match &err {
        ClientError::Wireframe(crate::WireframeError::Io(io_err)) => {
            if io_err.kind() != expected {
                return Err(format!("expected {expected:?}, got {:?}", io_err.kind()).into());
            }
        }
        other => {
            return Err(format!("expected Wireframe(Io({expected:?})), got {other:?}").into());
        }
    }
    Ok(())
}

/// Spawn a server, create a client, call `send_streaming` with the given
/// parameters, and assert the result is an I/O error of `expected_error`.
async fn test_send_streaming_rejects(
    header: &[u8],
    body: &[u8],
    config: SendStreamingConfig,
    expected_error: io::ErrorKind,
) -> TestResult {
    let server = spawn_receiving_server().await?;
    let owned_header = header.to_vec();
    let owned_body = body.to_vec();
    let (result, _frames) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            let outcome = client
                .send_streaming(&owned_header[..], &owned_body[..], config)
                .await;
            // A rejected send writes nothing, so the serve loop is parked
            // in its frame read; the guard still joins it on client drop.
            drop(client);
            Ok(outcome)
        })
        .await?;
    assert_io_error(result, expected_error)
}

#[tokio::test]
async fn rejects_oversized_header() -> TestResult {
    let header = vec![0u8; DEFAULT_MAX_FRAME];
    let config = SendStreamingConfig::default();
    test_send_streaming_rejects(&header, b"hello", config, io::ErrorKind::InvalidInput).await
}

#[tokio::test]
async fn rejects_zero_chunk_size() -> TestResult {
    let config = SendStreamingConfig::default().with_chunk_size(0);
    test_send_streaming_rejects(b"\x01", b"hello", config, io::ErrorKind::InvalidInput).await
}

#[tokio::test]
async fn clamps_chunk_size_to_available_capacity() -> TestResult {
    let server = spawn_receiving_server().await?;
    let header = vec![0xab; 10]; // 10-byte header → 90 bytes available
    let body = test_body(180); // 2 frames at 90 bytes each

    let header_slice = header.as_slice();
    let body_slice = body.as_slice();
    let (outcome, received) = server
        .run_guarded(|addr| async move {
            // A small max frame makes the test deterministic.
            let mut client = create_send_client_with_max_frame(addr, 100).await?;
            // The requested chunk is larger than a frame allows.
            let config = SendStreamingConfig::default().with_chunk_size(9999);
            let outcome = client
                .send_streaming(header_slice, body_slice, config)
                .await?;
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(outcome)
        })
        .await?;

    if outcome.frames_sent() != 2 {
        return Err(format!("expected 2 frames, got {}", outcome.frames_sent()).into());
    }
    for (i, frame) in received.iter().enumerate() {
        if frame.len() > 100 {
            return Err(format!(
                "frame {i} length {} exceeds max_frame_length 100",
                frame.len()
            )
            .into());
        }
    }

    Ok(())
}

// -----------------------------------------------------------------------
// Error hook integration
// -----------------------------------------------------------------------

#[tokio::test]
async fn invokes_error_hook_on_transport_failure() -> TestResult {
    let (server, shutdown_done) = spawn_dropping_server().await?;
    let addr = server.addr;

    // The client work runs while the dropping server's guard is alive; once it
    // returns, the server task has already shut its write side and ends, so the
    // guard joins it and surfaces any panic.
    let (result, hook_invoked) = async {
        let (mut client, hook_invoked) = create_send_client_with_error_hook(addr).await?;

        // Wait for the server to accept and shut down the write side.
        shutdown_done.notified().await;

        // Use a large body to ensure we attempt multiple writes.
        let body = test_body(10_000);
        let config = SendStreamingConfig::default().with_chunk_size(100);
        let result = client.send_streaming(b"\x01", &body[..], config).await;

        drop(client);
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((result, hook_invoked))
    }
    .await?;
    server.join().await?;

    if result.is_ok() {
        return Err("expected transport error, got Ok".into());
    }
    if !hook_invoked.load(Ordering::SeqCst) {
        return Err("error hook should be invoked on transport failure".into());
    }

    Ok(())
}

// -----------------------------------------------------------------------
// Outcome reporting
// -----------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn reports_frames_sent(protocol_header: Vec<u8>) -> TestResult {
    let server = spawn_receiving_server().await?;
    let body = test_body(500);

    let body_slice = body.as_slice();
    let header_slice = protocol_header.as_slice();
    let (outcome, _frames) = server
        .run_guarded(|addr| async move {
            let mut client = create_send_client(addr).await?;
            let config = SendStreamingConfig::default().with_chunk_size(100);
            let outcome = client
                .send_streaming(header_slice, body_slice, config)
                .await?;
            // Drop the client so the server observes EOF and can be joined.
            drop(client);
            Ok(outcome)
        })
        .await?;

    if outcome != SendStreamingOutcome::new(5) {
        return Err(format!("expected 5 frames, got {}", outcome.frames_sent()).into());
    }

    Ok(())
}
