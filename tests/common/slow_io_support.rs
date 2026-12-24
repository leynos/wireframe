//! Helpers for the slow-I/O pacing integration tests.

use std::{io, time::Duration};

use wireframe::{codec::examples::FixedHeaderFrameCodec, test_helpers::ServerTaskGuard};
use wireframe_testing::{SlowIoConfig, drive_with_codec_payloads, drive_with_slow_codec_payloads};

use super::{build_echo_app, deserialize_echo_payloads, serialize_envelope};

pub(crate) async fn assert_task_pending(
    task: &ServerTaskGuard<io::Result<Vec<Vec<u8>>>>,
) -> io::Result<()> {
    tokio::task::yield_now().await;
    if !task.is_running() {
        return Err(io::Error::other("expected paced drive to remain pending"));
    }
    Ok(())
}

pub(crate) async fn run_paced_codec_test(
    payload: Vec<u8>,
    codec: FixedHeaderFrameCodec,
    config: SlowIoConfig,
    final_advance_millis: u64,
) -> io::Result<()> {
    let serialized = serialize_envelope(&payload)?;

    let baseline = drive_with_codec_payloads(
        build_echo_app(codec.clone())?,
        &codec,
        vec![serialized.clone()],
    )
    .await?;
    let expected_payloads = vec![payload];
    let baseline_payloads = deserialize_echo_payloads(&baseline)?;
    if baseline_payloads != expected_payloads {
        return Err(io::Error::other(format!(
            "unexpected baseline echo payloads: expected {expected_payloads:?}, got \
             {baseline_payloads:?}"
        )));
    }

    let paced_app = build_echo_app(codec.clone())?;
    let task = ServerTaskGuard::new(tokio::spawn(async move {
        drive_with_slow_codec_payloads(paced_app, &codec, vec![serialized], config).await
    }));

    if let Err(error) = assert_task_pending(&task).await {
        let _cleanup = task.abort_and_join().await;
        return Err(error);
    }
    tokio::time::advance(Duration::from_millis(20)).await;
    if let Err(error) = assert_task_pending(&task).await {
        let _cleanup = task.abort_and_join().await;
        return Err(error);
    }

    tokio::time::advance(Duration::from_millis(final_advance_millis)).await;
    let response = match task.join_within(Duration::from_secs(5)).await {
        wireframe::test_helpers::JoinOutcome::Finished(result) => result?,
        wireframe::test_helpers::JoinOutcome::Failed(error) => {
            return Err(io::Error::other(format!(
                "paced drive task failed: {error}"
            )));
        }
        wireframe::test_helpers::JoinOutcome::TimedOut => {
            return Err(io::Error::other(
                "paced drive did not finish within its bound",
            ));
        }
    };
    let payloads = deserialize_echo_payloads(&response)?;
    if payloads != expected_payloads {
        return Err(io::Error::other(format!(
            "unexpected paced echo payloads: expected {expected_payloads:?}, got {payloads:?}"
        )));
    }
    Ok(())
}

/// Join a paced drive task within a bound and map its failure to an I/O error.
pub(crate) async fn join_drive(
    task: ServerTaskGuard<io::Result<Vec<Vec<u8>>>>,
    label: &str,
) -> io::Result<Vec<Vec<u8>>> {
    match task.join_within(Duration::from_secs(5)).await {
        wireframe::test_helpers::JoinOutcome::Finished(result) => result,
        wireframe::test_helpers::JoinOutcome::Failed(error) => Err(io::Error::other(format!(
            "{label} drive task failed: {error}"
        ))),
        wireframe::test_helpers::JoinOutcome::TimedOut => {
            Err(io::Error::other(format!("{label} drive task timed out")))
        }
    }
}
