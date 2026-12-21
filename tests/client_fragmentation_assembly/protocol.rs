//! Protocol-defined multi-frame replies assembled by the client over TCP.

use std::{num::NonZeroUsize, time::Duration};

use rstest::rstest;
use wireframe::{
    client::ClientError,
    fragment::FragmentationConfig,
    message_assembler::{FrameSequence, MessageKey},
    test_helpers::{continuation_frame_payload, first_frame_payload},
};
use wireframe_testing::{CommonTestEnvelope, TestResult};

use super::support::{
    connect_with_assembler,
    connect_with_bounded_assembler,
    envelope_frame,
    spawn_writer,
};

/// Build a fragmentation configuration with the given message bound.
fn bounded_config(max_message_size: usize, timeout: Duration) -> TestResult<FragmentationConfig> {
    FragmentationConfig::for_frame_budget(
        128,
        NonZeroUsize::new(max_message_size).ok_or("the message bound must be non-zero")?,
        timeout,
    )
    .ok_or_else(|| "the frame budget must exceed fragmentation overhead".into())
}

/// Encode the first protocol frame carrying `body`.
fn first_frame(body: &[u8], total: Option<u32>) -> TestResult<Vec<u8>> {
    let payload = first_frame_payload(MessageKey(1), body, false, total)?;
    envelope_frame(&CommonTestEnvelope::new(1, Some(42), payload))
}

/// Encode the final protocol frame carrying `body`.
fn final_frame(body: &[u8]) -> TestResult<Vec<u8>> {
    let payload = continuation_frame_payload(MessageKey(1), FrameSequence(1), body, true)?;
    envelope_frame(&CommonTestEnvelope::new(1, Some(42), payload))
}

#[rstest]
#[tokio::test]
async fn multi_frame_reply_is_assembled_into_one_message() -> TestResult {
    let frames = vec![first_frame(b"hello ", Some(11))?, final_frame(b"world")?];
    let server = spawn_writer(frames, false).await?;
    server
        .run_and_finish(|addr| async move {
            let mut client = connect_with_assembler(addr).await?;
            let reply: CommonTestEnvelope = client.receive().await?;
            if reply.payload != b"hello world" {
                return Err(format!("unexpected assembled payload: {:?}", reply.payload).into());
            }
            if reply.correlation_id != Some(42) {
                return Err(
                    format!("expected correlation id 42, got {:?}", reply.correlation_id).into(),
                );
            }
            Ok(())
        })
        .await
}

#[rstest]
#[tokio::test]
async fn a_message_above_the_client_bound_is_rejected() -> TestResult {
    let config = bounded_config(8, Duration::from_secs(30))?;
    let server = spawn_writer(vec![first_frame(b"0123456789", Some(10))?], true).await?;
    server
        .run_and_abort(|addr| async move {
            let mut client = connect_with_bounded_assembler(addr, config).await?;
            let error = client
                .receive::<CommonTestEnvelope>()
                .await
                .expect_err("the declared message exceeds the configured bound");
            match error {
                ClientError::MessageAssembly(_) => Ok(()),
                other => Err(format!("expected a message assembly error, got {other:?}").into()),
            }
        })
        .await
}

#[rstest]
#[tokio::test]
async fn an_abandoned_assembly_is_reported_as_a_timeout() -> TestResult {
    let config = bounded_config(4096, Duration::from_millis(50))?;
    let server = spawn_writer(vec![first_frame(b"hello ", Some(11))?], true).await?;
    server
        .run_and_abort(|addr| async move {
            let mut client = connect_with_bounded_assembler(addr, config).await?;
            let error = client
                .receive::<CommonTestEnvelope>()
                .await
                .expect_err("the incomplete assembly must expire");
            match error {
                ClientError::AssemblyTimeout { messages, .. } => {
                    if messages == 0 {
                        return Err("the timeout must report the abandoned assembly".into());
                    }
                    Ok(())
                }
                other => Err(format!("expected an assembly timeout, got {other:?}").into()),
            }
        })
        .await
}
