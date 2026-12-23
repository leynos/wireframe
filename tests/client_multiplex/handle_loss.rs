//! After the last handle goes, the driver finishes only once the table drains.

use std::time::Duration;

use bytes::Bytes;
use tokio::{
    io::{AsyncReadExt, duplex},
    time::timeout,
};
use wireframe::{
    client::{MultiplexConfig, multiplex},
    codec::examples::FixedHeaderFrameCodec,
};
use wireframe_testing::TestResult;

use crate::support::{CALL_TIMEOUT, FixedHeaderIds, check, read_frame, write_reply};

/// A retained published key keeps the driver reading until its late reply
/// retires it, even though every handle is gone.
#[tokio::test]
async fn last_handle_loss_waits_for_a_retained_reply() -> TestResult {
    let (client, mut peer) = duplex(4096);
    let (handle, driver) = multiplex(
        client,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let mut driver_task = tokio::spawn(driver.run());
    let call_handle = handle.clone();
    let call =
        tokio::spawn(async move { call_handle.call_payload(1, Bytes::from_static(b"x")).await });
    let _request = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;
    call.abort();
    let _aborted = call.await;
    drop(handle);

    check(
        timeout(Duration::from_millis(100), &mut driver_task)
            .await
            .is_err(),
        "the retained key must keep the driver alive",
    )?;

    write_reply(&mut peer, 1, b"late").await?;
    let outcome = timeout(CALL_TIMEOUT, driver_task).await??;
    outcome?;
    Ok(())
}

/// A blocked write also keeps the driver alive after the last handle goes;
/// closing the peer is the terminating event.
#[tokio::test]
async fn a_blocked_write_survives_until_the_peer_closes() -> TestResult {
    // The duplex buffer is smaller than the frame, so the write blocks while
    // this peer refuses to read further.
    let (client, mut peer) = duplex(64);
    let (handle, driver) = multiplex(
        client,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
        MultiplexConfig::default(),
    );
    let mut driver_task = tokio::spawn(driver.run());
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

    check(
        timeout(Duration::from_millis(100), &mut driver_task)
            .await
            .is_err(),
        "the abandoned key must keep the driver alive while the write blocks",
    )?;

    // Release the back-pressure, then answer the abandoned request. The
    // driver must process the reply, not merely stay pending in shutdown.
    let mut remaining = vec![0_u8; 531];
    timeout(CALL_TIMEOUT, peer.read_exact(&mut remaining)).await??;
    write_reply(&mut peer, 1, b"late").await?;
    let outcome = timeout(CALL_TIMEOUT, driver_task).await??;
    outcome?;
    Ok(())
}
