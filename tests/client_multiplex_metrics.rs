//! Pending-gauge accounting through real multiplexed session transitions.
//!
//! The gauge is process-wide, so this binary installs one recorder and runs a
//! single test. Sequential transitions run on a current-thread runtime, and
//! four sessions register and cancel on four dedicated worker threads.
#![cfg(all(feature = "metrics", not(loom)))]
#![forbid(unsafe_code)]

use std::error::Error;

use bytes::{Bytes, BytesMut};
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, duplex},
    time::timeout,
};
use tokio_util::codec::Encoder;
use wireframe::{
    client::{FrameCorrelation, MultiplexConfig, MultiplexHandle, multiplex},
    codec::{
        FrameCodec,
        examples::{FixedHeaderFrame, FixedHeaderFrameCodec},
    },
    metrics::MULTIPLEX_PENDING,
};

#[path = "common/fallible_assertions/check.rs"]
mod fallible_check;
#[path = "common/fallible_assertions/check_eq.rs"]
mod fallible_check_eq;

use fallible_check::check;
use fallible_check_eq::check_eq;

#[path = "client_multiplex_metrics/threaded.rs"]
mod threaded;

use threaded::{WAIT, WORKERS};

/// Bytes in a fixed-header frame header.
const HEADER_LEN: usize = 20;

/// Test-local adapter over the fixed-header frame's transaction identifier.
#[derive(Clone)]
struct FixedHeaderIds;

impl FrameCorrelation for FixedHeaderIds {
    type Frame = FixedHeaderFrame;
    type Key = u32;

    fn stamp_key(&self, frame: &mut FixedHeaderFrame, key: &u32) { frame.transaction_id = *key; }

    fn reply_key(&self, frame: &FixedHeaderFrame) -> Option<u32> { Some(frame.transaction_id) }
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

#[test]
fn table_transitions_track_the_process_gauge() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    assert!(
        metrics::set_global_recorder(recorder).is_ok(),
        "install the metrics recorder"
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    runtime
        .block_on(scenarios(&snapshotter))
        .expect("sequential gauge accounting");

    threaded_gauge(&snapshotter).expect("cross-thread gauge accounting");
}

/// Exercise queued cancellation, abandonment, completion and settlement.
async fn scenarios(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    queued_cancellation(snapshotter).await?;
    abandonment_and_settlement(snapshotter).await?;
    reply_completion(snapshotter).await
}

/// Two sessions accumulate, and queued cancellations release both.
async fn queued_cancellation(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let (client_a, _peer_a) = duplex(4096);
    let (handle_a, driver_a) = multiplex(
        client_a,
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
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
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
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
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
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
        FixedHeaderFrameCodec::new(1024),
        FixedHeaderIds,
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

    let codec = FixedHeaderFrameCodec::new(1024);
    let mut encoder = codec.encoder();
    let mut buffer = BytesMut::new();
    encoder.encode(
        FixedHeaderFrame {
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

/// Run four workers and assert the aggregate gauge around driver drop.
fn threaded_gauge(snapshotter: &Snapshotter) -> Result<(), Box<dyn Error>> {
    let mut registered = None;
    let mut cancelled = None;
    let distinct = threaded::run(
        || registered = pending_gauge(snapshotter),
        || cancelled = pending_gauge(snapshotter),
    )?;
    let expected = f64::from(u32::try_from(WORKERS).unwrap_or(u32::MAX));
    check_eq(
        registered,
        Some(expected),
        "every worker thread contributes to the gauge",
    )?;
    check_eq(
        distinct,
        WORKERS,
        "each worker registered on its own thread",
    )?;
    check_eq(
        cancelled,
        Some(0.0),
        "cancellation releases the aggregate before driver drop",
    )?;
    check_eq(
        pending_gauge(snapshotter),
        Some(0.0),
        "driver drops leave the gauge at zero",
    )?;
    Ok(())
}

/// Wait until `handle` retains `expected` entries.
async fn wait_pending(
    handle: &MultiplexHandle<FixedHeaderFrameCodec, FixedHeaderIds>,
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
