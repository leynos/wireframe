//! Pending-gauge accounting through real multiplexed session transitions.
//!
//! The gauge is process-wide, so this binary installs one recorder and runs a
//! single test that exercises sequential transitions and concurrent updates
//! from a multi-thread runtime.
#![cfg(all(feature = "metrics", not(loom)))]
#![forbid(unsafe_code)]

use std::{error::Error, time::Duration};

use bytes::{Bytes, BytesMut};
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, duplex},
    time::timeout,
};
use tokio_util::codec::Encoder;
use wireframe::{
    client::{
        ClientError,
        FrameCorrelation,
        MultiplexConfig,
        MultiplexDriver,
        MultiplexHandle,
        multiplex,
    },
    codec::{
        FrameCodec,
        examples::{HotlineFrame, HotlineFrameCodec},
    },
    metrics::MULTIPLEX_PENDING,
};

#[path = "common/fallible_assertions/check.rs"]
mod fallible_check;
#[path = "common/fallible_assertions/check_eq.rs"]
mod fallible_check_eq;

use fallible_check::check;
use fallible_check_eq::check_eq;

/// Bound every wait so a routing bug fails instead of hanging.
const WAIT: Duration = Duration::from_secs(5);
/// Codec used by the metric tests.
type Codec = HotlineFrameCodec;
/// One multiplexed session and its driver.
type Session = (
    MultiplexHandle<Codec, HotlineIds>,
    MultiplexDriver<tokio::io::DuplexStream, Codec, HotlineIds>,
);
/// One pending call.
type Call = tokio::task::JoinHandle<Result<HotlineFrame, ClientError>>;
/// Bytes in a Hotline frame header.
const HEADER_LEN: usize = 20;

/// Test-local adapter over the Hotline header's transaction identifier.
#[derive(Clone)]
struct HotlineIds;

impl FrameCorrelation for HotlineIds {
    type Frame = HotlineFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut HotlineFrame, key: &u32) { frame.transaction_id = *key; }

    fn reply_key(&self, frame: &HotlineFrame) -> Option<u32> { Some(frame.transaction_id) }
}

/// Return the current process-wide pending gauge.
fn pending_gauge(snapshotter: &Snapshotter) -> Option<f64> {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .find_map(|(key, _, _, value)| {
            if key.key().name() != MULTIPLEX_PENDING {
                return None;
            }
            match value {
                DebugValue::Gauge(total) => Some(total.into_inner()),
                _ => None,
            }
        })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn table_transitions_track_the_process_gauge() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    assert!(
        metrics::set_global_recorder(recorder).is_ok(),
        "install the metrics recorder"
    );

    queued_cancellation(&snapshotter)
        .await
        .expect("queued cancellation accounting");
    abandonment_and_settlement(&snapshotter)
        .await
        .expect("abandonment accounting");
    reply_completion(&snapshotter)
        .await
        .expect("reply accounting");
    concurrent_sessions(&snapshotter)
        .await
        .expect("concurrent accounting");
}

/// Two sessions accumulate, and queued cancellations release both.
async fn queued_cancellation(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client_a, _peer_a) = duplex(4096);
    let (handle_a, driver_a) = multiplex(
        client_a,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let call_a = tokio::spawn({
        let call_handle = handle_a.clone();
        async move { call_handle.call_payload(1, Bytes::from_static(b"a")).await }
    });
    wait_pending(&handle_a, 1).await?;
    check_eq(pending_gauge(snapshotter), Some(1.0), "one queued entry")?;

    let (client_b, _peer_b) = duplex(4096);
    let (handle_b, driver_b) = multiplex(
        client_b,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let call_b = tokio::spawn({
        let call_handle = handle_b.clone();
        async move { call_handle.call_payload(2, Bytes::from_static(b"b")).await }
    });
    wait_pending(&handle_b, 1).await?;
    check_eq(
        pending_gauge(snapshotter),
        Some(2.0),
        "concurrent sessions sum in one gauge",
    )?;

    call_a.abort();
    let _aborted_a = call_a.await;
    check_eq(
        pending_gauge(snapshotter),
        Some(1.0),
        "one queued cancellation releases one entry",
    )?;
    call_b.abort();
    let _aborted_b = call_b.await;
    check_eq(
        pending_gauge(snapshotter),
        Some(0.0),
        "the second queued cancellation releases the last entry",
    )?;

    drop(driver_a);
    drop(driver_b);
    Ok(())
}

/// A published abandonment stays retained until settlement.
async fn abandonment_and_settlement(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client, mut peer) = duplex(4096);
    let (handle, driver) = multiplex(
        client,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let call = tokio::spawn({
        let call_handle = handle.clone();
        async move { call_handle.call_payload(3, Bytes::from_static(b"c")).await }
    });
    wait_pending(&handle, 1).await?;
    let mut request = [0_u8; HEADER_LEN + 1];
    timeout(WAIT, peer.read_exact(&mut request)).await??;

    call.abort();
    let _aborted = call.await;
    check_eq(
        pending_gauge(snapshotter),
        Some(1.0),
        "a published abandonment keeps its entry",
    )?;

    handle.close();
    let outcome = timeout(WAIT, driver_task).await??;
    outcome?;
    check_eq(
        pending_gauge(snapshotter),
        Some(0.0),
        "settlement releases the abandoned entry",
    )?;
    Ok(())
}

/// A delivered reply releases its entry.
async fn reply_completion(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client, mut peer) = duplex(4096);
    let (handle, driver) = multiplex(
        client,
        HotlineFrameCodec::new(1024),
        HotlineIds,
        MultiplexConfig::default(),
    );
    let driver_task = tokio::spawn(driver.run());
    let call = tokio::spawn({
        let call_handle = handle.clone();
        async move { call_handle.call_payload(4, Bytes::from_static(b"d")).await }
    });
    wait_pending(&handle, 1).await?;
    let mut request = [0_u8; HEADER_LEN + 1];
    timeout(WAIT, peer.read_exact(&mut request)).await??;

    let codec = HotlineFrameCodec::new(1024);
    let mut encoder = codec.encoder();
    let mut buffer = BytesMut::new();
    encoder.encode(
        HotlineFrame {
            transaction_id: 4,
            payload: Bytes::from_static(b"r"),
        },
        &mut buffer,
    )?;
    peer.write_all(&buffer).await?;

    let settled = timeout(WAIT, call).await??;
    let reply = settled?;
    check(
        reply.payload == Bytes::from_static(b"r"),
        "the delivered reply must reach its waiter",
    )?;
    check_eq(
        pending_gauge(snapshotter),
        Some(0.0),
        "a delivered reply releases its entry",
    )?;

    handle.close();
    let outcome = timeout(WAIT, driver_task).await??;
    outcome?;
    Ok(())
}

/// Many sessions register and cancel on a multi-thread runtime.
async fn concurrent_sessions(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    const SESSIONS: usize = 8;
    let expected = f64::from(u32::try_from(SESSIONS).unwrap_or(u32::MAX));
    let (sessions, calls) = start_sessions(SESSIONS)?;
    wait_all_registered(&sessions).await?;
    check_eq(
        pending_gauge(snapshotter),
        Some(expected),
        "every session contributes to the one gauge",
    )?;

    cancel_calls(calls).await;
    require_all_released(&sessions)?;
    check_eq(
        pending_gauge(snapshotter),
        Some(0.0),
        "all cancellations return the gauge to zero",
    )?;
    Ok(())
}

/// Start `count` unpolled sessions, each with one queued call.
fn start_sessions(count: usize) -> Result<(Vec<Session>, Vec<Call>), Box<dyn Error>> {
    let mut sessions = Vec::with_capacity(count);
    let mut calls = Vec::with_capacity(count);
    for index in 0..count {
        let key = u32::try_from(index).map_err(|_| "session key overflow")?;
        let (client, _peer) = duplex(4096);
        let (handle, driver) = multiplex(
            client,
            HotlineFrameCodec::new(1024),
            HotlineIds,
            MultiplexConfig::default(),
        );
        let call = tokio::spawn({
            let call_handle = handle.clone();
            async move {
                call_handle
                    .call_payload(key, Bytes::from_static(b"x"))
                    .await
            }
        });
        sessions.push((handle, driver));
        calls.push(call);
    }
    Ok((sessions, calls))
}

/// Wait until every session retains its one entry.
async fn wait_all_registered(sessions: &[Session]) -> Result<(), Box<dyn Error>> {
    for (handle, _) in sessions {
        wait_pending(handle, 1).await?;
    }
    Ok(())
}

/// Require every session to have released its queued entry.
fn require_all_released(sessions: &[Session]) -> Result<(), Box<dyn Error>> {
    for (handle, _) in sessions {
        check_eq(handle.pending_count(), 0, "queued entries are released")?;
    }
    Ok(())
}

/// Abort every call and await its cancellation.
async fn cancel_calls(calls: Vec<Call>) {
    for call in &calls {
        call.abort();
    }
    for call in calls {
        let _aborted = call.await;
    }
}

/// Wait until `handle` retains `expected` entries.
async fn wait_pending(
    handle: &MultiplexHandle<HotlineFrameCodec, HotlineIds>,
    expected: usize,
) -> Result<(), Box<dyn Error>> {
    timeout(WAIT, async {
        while handle.pending_count() != expected {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}
