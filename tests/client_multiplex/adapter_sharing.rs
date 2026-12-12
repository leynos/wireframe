//! The handle and driver must share one stateful adapter instance.

use std::{
    collections::HashSet,
    sync::{Mutex, PoisonError},
};

use bytes::Bytes;
use tokio::{io::duplex, time::timeout};
use wireframe::{
    client::{FrameCorrelation, MultiplexConfig, multiplex},
    codec::examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
};
use wireframe_testing::TestResult;

use crate::support::{CALL_TIMEOUT, check, check_eq, read_frame, write_reply};

/// An adapter that recognizes only keys stamped into this instance.
///
/// Cloning copies the key set, so a session that cloned the adapter for its
/// driver would discard every reply.
#[derive(Default)]
struct RecordingAdapter {
    /// Keys this instance has stamped.
    stamped: Mutex<HashSet<u32>>,
}

impl Clone for RecordingAdapter {
    /// Copy the stamped keys, modelling an adapter whose clone diverges.
    fn clone(&self) -> Self {
        let stamped = self
            .stamped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Self {
            stamped: Mutex::new(stamped),
        }
    }
}

impl FrameCorrelation for RecordingAdapter {
    type Frame = FixedHeaderFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut FixedHeaderFrame, key: &u32) {
        frame.transaction_id = *key;
        self.stamped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(*key);
    }

    fn reply_key(&self, frame: &FixedHeaderFrame) -> Option<u32> {
        let is_known = self
            .stamped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&frame.transaction_id);
        is_known.then_some(frame.transaction_id)
    }
}

#[tokio::test]
async fn stateful_adapter_is_shared_between_handle_and_driver() -> TestResult {
    let (client, mut peer) = duplex(4096);
    let (handle, driver) = multiplex(
        client,
        FixedHeaderFrameCodec::new(1024),
        RecordingAdapter::default(),
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let call_handle = handle.clone();
    let call = tokio::spawn(async move {
        call_handle
            .call_payload(41, Bytes::from_static(b"ping"))
            .await
    });

    let _request = timeout(CALL_TIMEOUT, read_frame(&mut peer)).await??;
    write_reply(&mut peer, 41, b"pong").await?;

    let reply = timeout(CALL_TIMEOUT, call).await???;
    check(
        reply.payload == Bytes::from_static(b"pong"),
        "the driver must recognize the key its shared adapter stamped",
    )?;
    check_eq(handle.unmatched_frames(), 0, "no reply may be discarded")?;

    handle.close();
    let outcome = timeout(CALL_TIMEOUT, driver_task).await??;
    outcome?;
    Ok(())
}
