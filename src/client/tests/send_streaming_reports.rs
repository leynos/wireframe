//! Outcome-reporting tests for `send_streaming`.

use super::*;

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
