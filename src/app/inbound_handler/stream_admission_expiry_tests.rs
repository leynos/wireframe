//! Connection-level coverage of the admission wait's assembly expiry.
//!
//! A chunk that cannot be admitted keeps the loop off the reader. The drive
//! wait must include the next assembly expiry, so a stalled streaming body is
//! evicted at its configured deadline rather than at the read timeout.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::SinkExt;
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use rstest::rstest;
use tokio::sync::Notify;

use super::{
    super::watch_support::Client,
    App,
    CHUNK_BYTES,
    END_WAIT,
    PROBE_KEY,
    PROBE_REPLY,
    PROBE_ROUTE,
    STALLED_BODY_BOUND,
    STALLED_KEY,
    STALLED_ROUTE,
    STEP_WAIT,
    Scenario,
    bounded,
    bounded_for,
    ensure,
    past_stall_bound,
    read_reply_within,
    send_complete,
    send_request,
    spawn_connection,
    stalled_app,
    stalled_handler,
};
use crate::{
    app::{
        MessageAssemblyConfig,
        StreamingHandler,
        inbound_handler::stream_admission_watch::{admission_wait, buffered_drives, expiry_wait},
    },
    metrics::MESSAGE_ASSEMBLIES_EXPIRED,
    test_helpers::{continuation_frame_payload, first_frame_payload},
    testkit::TestResult,
};

/// The admission drive ends at the earliest of its three bounds.
///
/// The assembly deadline is folded in so a partial message still leaves at its
/// expiry while a chunk waits for admission.
#[rstest]
#[case::stall_bound_first(
    Duration::from_secs(9),
    Duration::from_secs(4),
    None,
    Duration::from_secs(4)
)]
#[case::connection_wait_first(
    Duration::from_secs(2),
    Duration::from_secs(8),
    None,
    Duration::from_secs(2)
)]
#[case::assembly_deadline_first(
    Duration::from_secs(9),
    Duration::from_secs(8),
    Some(Duration::from_millis(150)),
    Duration::from_millis(150)
)]
fn admission_wait_takes_the_earliest_bound(
    #[case] connection_wait: Duration,
    #[case] stall_remaining: Duration,
    #[case] expiry_remaining: Option<Duration>,
    #[case] expected: Duration,
) {
    assert_eq!(
        admission_wait(connection_wait, stall_remaining, expiry_remaining),
        expected
    );
}

/// The expiry wait is measured on the supplied clock, not a fresh reading.
#[test]
fn expiry_wait_uses_the_supplied_instant() {
    let now = tokio::time::Instant::now();
    let future = now
        .checked_add(Duration::from_millis(50))
        .expect("the clock supports 50 ms")
        .into_std();
    assert_eq!(
        expiry_wait(Some(future), now),
        Some(Duration::from_millis(50))
    );
    let past = now
        .checked_sub(Duration::from_millis(1))
        .expect("the clock supports one millisecond earlier")
        .into_std();
    assert_eq!(expiry_wait(Some(past), now), Some(Duration::ZERO));
    assert_eq!(expiry_wait(None, now), None);
}

/// Assembly expiry under test: short enough to beat the stall bound, long
/// enough for the buffered frame behind the stalled chunk to arrive.
const ASSEMBLY_EXPIRY: Duration = Duration::from_millis(300);
/// Read wake-up interval long enough that only the expiry can end the drive.
const LONG_READ_TIMEOUT_MS: u64 = 60_000;
/// Bound for observing the expiry counter after the refused chunk.
const EXPIRY_WAIT: Duration = Duration::from_secs(2);
/// Bound for proving the drive waits with a buffered frame, inside the expiry.
const BUFFERED_WAIT: Duration = Duration::from_millis(200);

/// Build the stalled-body app with a long read wake-up and a short expiry.
#[cfg(feature = "metrics")]
fn expiring_app(handler: StreamingHandler) -> TestResult<App> {
    let app = stalled_app(handler)?
        .read_timeout_ms(LONG_READ_TIMEOUT_MS)
        .message_assembly(MessageAssemblyConfig::new().with_expiry(ASSEMBLY_EXPIRY));
    Ok(app)
}

/// Streaming expiries recorded since the previous reading.
#[cfg(feature = "metrics")]
fn drain_streaming_expiries(snapshotter: &Snapshotter) -> u64 {
    snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(key, ..)| {
            key.key().name() == MESSAGE_ASSEMBLIES_EXPIRED
                && key
                    .key()
                    .labels()
                    .any(|label| label.key() == "kind" && label.value() == "streaming")
        })
        .map(|(.., value)| match value {
            DebugValue::Counter(count) => count,
            _ => 0,
        })
        .sum()
}

/// A refused chunk admission ends at the assembly expiry, not the read timeout.
///
/// The handler never reads, so the first chunk stays charged and the second is
/// refused. The drive wait must include the short assembly expiry; without it
/// the wait would run to the stall bound or the 60-second read timeout.
#[cfg(feature = "metrics")]
#[test]
fn a_stalled_chunk_admission_ends_at_the_assembly_expiry() -> TestResult {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("the runtime builds: {error}"))?;
    let outcome = ::metrics::with_local_recorder(&recorder, || {
        runtime.block_on(admission_expiry_scenario(&snapshotter))
    });
    let (elapsed, expired, reply, buffered) = outcome?;

    ensure(
        buffered,
        "the drive must wait with a frame buffered, so the reader is not polled",
    )?;
    ensure(
        expired >= 1,
        "the stalled streaming assembly must be evicted at its expiry",
    )?;
    ensure(
        elapsed < EXPIRY_WAIT,
        format!("the drive must not run to the read timeout, took {elapsed:?}"),
    )?;
    ensure(
        reply == PROBE_REPLY,
        format!("the buffered probe must be served after the eviction, got {reply:?}"),
    )
}

/// Spawn a connection whose streaming handler parks without reading.
///
/// The first notification fires when the handler starts, which happens only
/// after the first frame is sent; the second releases the handler so a body
/// close can complete once the test has observed the eviction.
#[cfg(feature = "metrics")]
async fn spawn_stalled_body() -> TestResult<(Scenario, Arc<Notify>, Arc<Notify>)> {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let read = Arc::new(AtomicUsize::new(0));
    let scenario = spawn_connection(expiring_app(stalled_handler(
        Arc::clone(&started),
        Arc::clone(&release),
        Arc::clone(&read),
    ))?)
    .await?;
    Ok((scenario, started, release))
}

/// Stall one chunk admission and buffer the frames behind it.
///
/// Returns the instant the refused chunk was sent, which is when the drive
/// wait starts. The continuation and the probe behind it leave the drive with
/// a buffered frame, where the read half is not polled again.
#[cfg(feature = "metrics")]
async fn stall_admission(client: &mut Client, started: &Notify) -> TestResult<std::time::Instant> {
    let chunk = vec![7_u8; CHUNK_BYTES];
    send_request(
        client,
        STALLED_ROUTE,
        &first_frame_payload(STALLED_KEY.into(), &chunk, false, None)?,
    )
    .await?;
    bounded("the live handler starting", started.notified()).await?;

    let sent_at = std::time::Instant::now();
    // The second chunk cannot be admitted while the first is charged, so the
    // connection is left holding one pending admission when the expiry falls.
    send_request(
        client,
        STALLED_ROUTE,
        &continuation_frame_payload(STALLED_KEY.into(), 1_u32.into(), &chunk, false)?,
    )
    .await?;
    send_request(
        client,
        STALLED_ROUTE,
        &continuation_frame_payload(STALLED_KEY.into(), 2_u32.into(), &chunk, false)?,
    )
    .await?;
    send_request(
        client,
        PROBE_ROUTE,
        &first_frame_payload(PROBE_KEY.into(), b"probe", true, None)?,
    )
    .await?;
    Ok(sent_at)
}

/// Count streaming expiries until one is seen or the deadline passes.
#[cfg(feature = "metrics")]
async fn await_streaming_expiry(snapshotter: &Snapshotter, deadline: std::time::Instant) -> u64 {
    let mut expired = 0;
    while expired == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
        expired += drain_streaming_expiries(snapshotter);
    }
    expired
}

/// Drive the refused-admission scenario and report the elapsed time and count.
#[cfg(feature = "metrics")]
async fn admission_expiry_scenario(
    snapshotter: &Snapshotter,
) -> TestResult<(Duration, u64, Vec<u8>, bool)> {
    let (
        Scenario {
            mut client,
            connection,
        },
        started,
        release,
    ) = spawn_stalled_body().await?;
    let before = buffered_drives();
    let sent_at = stall_admission(&mut client, &started).await?;

    // Prove the buffered branch is entered before the assembly expires, so the
    // drive's own expiry bound, not the reader's, ends the wait.
    let buffered_deadline = sent_at + BUFFERED_WAIT;
    while buffered_drives() == before && std::time::Instant::now() < buffered_deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let buffered = buffered_drives() > before;

    let expired = await_streaming_expiry(snapshotter, sent_at + EXPIRY_WAIT).await;
    let elapsed = sent_at.elapsed();

    // The close awaits the parked handler for up to the read timeout, so
    // release it now that the eviction is observed. The buffered probe is then
    // served, which shows a frame was held behind the stalled admission.
    release.notify_one();
    let reply = read_reply_within(STEP_WAIT, &mut client, "the buffered probe reply").await?;
    drop(client);
    connection.abort();
    let _joined = connection.await;
    Ok((elapsed, expired, reply, buffered))
}

/// The admission stall cap is measured from the current instant, not the step's.
///
/// A stalled body fails once upkeep has awaited the bound, so the step's first
/// clock reading is already stale when the drive is sized. A probe that
/// arrives after the bound must still be served: the body is failed at the next
/// stall check rather than waiting out a second bound sized from the stale
/// instant.
#[tokio::test(start_paused = true)]
async fn the_admission_cap_is_measured_after_upkeep() -> TestResult {
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let read = Arc::new(AtomicUsize::new(0));
    let Scenario {
        mut client,
        connection,
    } = spawn_connection(stalled_app(stalled_handler(
        Arc::clone(&started),
        Arc::clone(&release),
        Arc::clone(&read),
    ))?)
    .await?;

    let chunk = vec![7_u8; CHUNK_BYTES];
    send_request(
        &mut client,
        STALLED_ROUTE,
        &first_frame_payload(STALLED_KEY.into(), &chunk, false, None)?,
    )
    .await?;
    bounded("the live handler starting", started.notified()).await?;
    // The second chunk cannot be admitted while the first is charged, so the
    // connection holds one pending admission and its stall interval starts.
    send_request(
        &mut client,
        STALLED_ROUTE,
        &continuation_frame_payload(STALLED_KEY.into(), 1_u32.into(), &chunk, false)?,
    )
    .await?;
    // Let the bound elapse on the paused clock, then ask for the probe. The
    // probe can only be served after the loop fails the stalled body.
    tokio::time::sleep(past_stall_bound()).await;
    send_complete(&mut client, PROBE_ROUTE, PROBE_KEY, b"probe").await?;

    // The reply must arrive before a second stall bound: if the drive cap used
    // the stale step instant it would wait almost the whole bound again.
    let reply = read_reply_within(
        STALLED_BODY_BOUND / 2,
        &mut client,
        "the probe reply after the stall",
    )
    .await?;
    ensure(
        reply == PROBE_REPLY,
        format!("the probe must be served once the stalled body fails, got {reply:?}"),
    )?;
    ensure(
        read.load(Ordering::SeqCst) == 0,
        "the stalled handler must not be released",
    )?;

    SinkExt::<Bytes>::close(&mut client).await?;
    let joined = bounded_for(
        STEP_WAIT + END_WAIT,
        "the connection ending after the peer left",
        connection,
    )
    .await?;
    joined??;
    Ok(())
}
