//! A driver must stop when the last handle goes, even while a write blocks.

use std::time::Duration;

use bytes::Bytes;
use tokio::{
    io::{AsyncReadExt, duplex},
    time::timeout,
};
use wireframe::{
    client::{MultiplexConfig, multiplex},
    codec::examples::HotlineFrameCodec,
};
use wireframe_testing::TestResult;

use crate::support::{CALL_TIMEOUT, HotlineIds};

/// A peer that neither reads nor closes cannot keep the driver alive once
/// every request handle is dropped.
#[tokio::test]
async fn losing_the_last_handle_stops_a_blocked_writer() -> TestResult {
    // The duplex buffer is smaller than the frame, so the driver's write
    // blocks while this peer refuses to read.
    let (client, mut peer) = duplex(64);
    let (handle, driver) = multiplex(
        client,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let call_handle = handle.clone();
    let call = tokio::spawn(async move {
        call_handle
            .call_payload(1, Bytes::from(vec![0_u8; 512]))
            .await
    });
    timeout(CALL_TIMEOUT, async {
        while handle.pending_count() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    // Wait for the driver to start writing, so the write is blocked rather
    // than still sitting in the command queue.
    let mut first_byte = [0_u8; 1];
    timeout(CALL_TIMEOUT, peer.read_exact(&mut first_byte)).await??;
    call.abort();
    let _aborted = call.await;
    drop(handle);

    // The final flush waits for the writer deadline, so allow more than the
    // ordinary call timeout.
    let outcome = timeout(Duration::from_secs(30), driver_task).await??;
    outcome?;
    Ok(())
}
