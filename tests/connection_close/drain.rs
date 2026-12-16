//! A server stop with a drain deadline closes every connection gracefully.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
#[cfg(feature = "metrics")]
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tokio::{
    io::AsyncWriteExt,
    net::TcpStream,
    sync::Notify,
    time::{Instant, timeout},
};
use wireframe::{
    app::WireframeApp,
    close::{CloseMode, CloseOutcome, CloseRequest},
    session::SessionRegistry,
};
use wireframe_testing::TestResult;

use super::{
    stalled_peer::{MAX_FRAME_LENGTH, connect_stalled_peer},
    support::{
        CloseFixture,
        DRAIN_DEADLINE,
        EVENT_TIMEOUT,
        expect_end_of_stream,
        expect_frame,
        only_connection,
        spawn_server,
        wait_until_registry_empty,
    },
};

/// A server stop with a drain deadline writes frames queued before the stop.
///
/// Every idle connection has one frame queued when the stop is requested; each
/// peer reads its frame and then the end of the stream, and the server drains
/// cleanly well inside the deadline.
#[tokio::test]
async fn a_draining_stop_writes_frames_queued_to_idle_connections() -> TestResult {
    /// Number of idle connections the drain must serve.
    const PEERS: usize = 3;
    let (fixture, app) = CloseFixture::new()?;
    let (addr, shutdown) = spawn_server(app).await?;
    let mut clients = Vec::with_capacity(PEERS);
    for _ in 0..PEERS {
        clients.push(TcpStream::connect(addr).await?);
    }
    let records = fixture.protocol.wait_for_setups(PEERS).await?;
    for record in &records {
        record
            .handle
            .push_low_priority(Bytes::from_static(b"shutting down"))
            .await
            .map_err(|error| format!("the farewell should be accepted: {error:?}"))?;
    }

    shutdown.stop_with_drain(DRAIN_DEADLINE);

    for client in &mut clients {
        expect_frame(client, b"shutting down").await?;
        expect_end_of_stream(client).await?;
    }
    timeout(EVENT_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| "the drain should finish once every peer has been served")??;
    fixture.expect_teardowns(PEERS).await?;
    wait_until_registry_empty(&fixture.registry).await
}

/// A peer that does not read cannot hold the drain past the deadline.
#[tokio::test]
async fn a_peer_that_does_not_read_cannot_hold_the_drain_past_its_deadline() -> TestResult {
    /// Deadline the drain is given.
    const DEADLINE: Duration = Duration::from_millis(300);
    /// Slack allowed for the server to observe the deadline and finish.
    const SLACK: Duration = Duration::from_secs(3);

    let (fixture, app) = CloseFixture::with_max_frame_length(MAX_FRAME_LENGTH)?;
    #[cfg(feature = "metrics")]
    let recorder = DebuggingRecorder::new();
    #[cfg(feature = "metrics")]
    let snapshotter = recorder.snapshotter();
    let (addr, shutdown) = spawn_server(app).await?;
    let client = connect_stalled_peer(&fixture, addr).await?;
    // Log capture is process-wide, so the report is claimed by this
    // connection's identifier and peer address rather than by message text.
    let (connection_id, _) = only_connection(&fixture.protocol).await?;
    let peer = client.local_addr()?;
    let identity = format!("{connection_id:?}");
    let peer_text = peer.to_string();

    let mut log = wireframe_testing::logger();
    log.clear();
    // The recorder is thread-local and the test runtime is current-thread, so
    // it captures only this connection's close counters.
    #[cfg(feature = "metrics")]
    let _recorder = ::metrics::set_default_local_recorder(&recorder);
    let started = Instant::now();
    shutdown.stop_with_drain(DEADLINE);
    timeout(DEADLINE + SLACK, shutdown.drained())
        .await
        .map_err(|_| "a peer that does not read held the drain past its deadline")??;

    if started.elapsed() < DEADLINE {
        return Err("a blocked write should keep the whole drain deadline".into());
    }
    // The real connection loop reports the deadline that discarded the write.
    let reported = std::iter::from_fn(|| log.pop())
        .map(|record| record.args().to_owned())
        .find(|message| {
            message.contains("close deadline passed")
                && message.contains(&identity)
                && message.contains(&peer_text)
        });
    let Some(message) = reported else {
        return Err(format!(
            "the drain deadline must report the frames it discarded for {identity} at {peer}"
        )
        .into());
    };
    if discarded_frames(&message) != Some(1) {
        return Err(format!(
            "the deadline report should name exactly one discarded frame for this connection: \
             {message}"
        )
        .into());
    }
    #[cfg(feature = "metrics")]
    {
        let (deadline, immediate) = close_abandonment_counts(&snapshotter);
        if deadline != Some(1) {
            return Err(format!(
                "the drain deadline must count its one discarded frame, counted {deadline:?}"
            )
            .into());
        }
        if immediate.is_some() {
            return Err("a drain deadline must not be counted as an immediate close".into());
        }
    }
    fixture.expect_teardowns(1).await?;
    wait_until_registry_empty(&fixture.registry).await?;
    drop(client);
    Ok(())
}

/// A plain stop during a drain abandons a blocked write at once.
///
/// The peer never reads, so the drain alone would hold its write until the
/// deadline, which is far longer than this test waits. Only the stop's own
/// rule — a write that would block is abandoned — can end the drain in time.
#[tokio::test]
async fn a_stop_during_a_drain_abandons_a_blocked_write_at_once() -> TestResult {
    let (fixture, app) = CloseFixture::with_max_frame_length(MAX_FRAME_LENGTH)?;
    let (addr, shutdown) = spawn_server(app).await?;
    let client = connect_stalled_peer(&fixture, addr).await?;
    let (_, handle) = only_connection(&fixture.protocol).await?;

    shutdown.stop_with_drain(DRAIN_DEADLINE);
    // The blocked write is the premise: the drain must still be pending
    // because its first frame cannot be written to the stalled peer. A short
    // bound proves that, so the stop below is what ends it rather than a drain
    // that had already finished.
    let pending = timeout(Duration::from_millis(50), shutdown.drained()).await;
    if pending.is_ok() {
        return Err("the drain finished before the stop; the peer was not stalled".into());
    }
    shutdown.stop();
    timeout(EVENT_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| "a stop should end a drain whose write is blocked")??;

    if handle.request_close(CloseMode::Immediate) != Ok(CloseRequest::AlreadyClosed) {
        return Err("the connection should have ended with the server".into());
    }
    drop(client);
    Ok(())
}

/// A setup callback that never finishes cannot hold the drain either.
///
/// Setup produced no state, so the connection is dropped at the deadline
/// without a teardown.
#[tokio::test]
async fn a_pending_setup_cannot_hold_the_drain_past_its_deadline() -> TestResult {
    /// Deadline the drain is given.
    const DEADLINE: Duration = Duration::from_millis(300);
    /// Slack allowed for the server to observe the deadline and finish.
    const SLACK: Duration = Duration::from_secs(3);

    let entered = Arc::new(Notify::new());
    let registry = Arc::new(SessionRegistry::<Bytes>::new());
    let teardowns = Arc::new(AtomicUsize::new(0));
    let setup_teardowns = Arc::clone(&teardowns);
    let default_app: WireframeApp = WireframeApp::default();
    let app = default_app
        .with_session_registry(Arc::clone(&registry))
        .on_connection_setup({
            let setup_entered = Arc::clone(&entered);
            move |_| {
                setup_entered.notify_one();
                std::future::pending::<()>()
            }
        })?
        .on_connection_teardown(move |()| {
            let count = Arc::clone(&setup_teardowns);
            async move {
                count.fetch_add(1, Ordering::SeqCst);
            }
        })?;
    let (addr, shutdown) = spawn_server(app).await?;
    let client = TcpStream::connect(addr).await?;
    timeout(EVENT_TIMEOUT, entered.notified())
        .await
        .map_err(|_| "connection setup never started")?;

    let started = Instant::now();
    shutdown.stop_with_drain(DEADLINE);
    timeout(DEADLINE + SLACK, shutdown.drained())
        .await
        .map_err(|_| "a pending setup held the drain past its deadline")??;

    if started.elapsed() < DEADLINE {
        return Err("a pending setup should keep the whole drain deadline".into());
    }
    if teardowns.load(Ordering::SeqCst) != 0 {
        return Err("a setup preempted by the drain must not run teardown".into());
    }
    wait_until_registry_empty(&registry).await?;
    drop(client);
    Ok(())
}

/// The `frames_discarded` count named by a formatted record.
///
/// Parsing the whole field keeps `frames_discarded=10` from matching a claim
/// of exactly one discarded frame.
fn discarded_frames(record: &str) -> Option<usize> {
    let (_, rest) = record.split_once("frames_discarded=")?;
    rest.split_whitespace().next()?.parse().ok()
}

/// The abandonment counts recorded for the two close causes.
///
/// A snapshot drains the recorder, so both counts come from one reading.
#[cfg(feature = "metrics")]
fn close_abandonment_counts(snapshotter: &Snapshotter) -> (Option<u64>, Option<u64>) {
    let rows = snapshotter.snapshot().into_vec();
    let count = |reason: &str| {
        rows.iter().find_map(|(key, _, _, value)| {
            let labelled = key
                .key()
                .labels()
                .any(|label| label.key() == "reason" && label.value() == reason);
            match value {
                DebugValue::Counter(count)
                    if labelled
                        && key.key().name() == wireframe::metrics::PUSH_WRITES_ABANDONED =>
                {
                    Some(*count)
                }
                _ => None,
            }
        })
    };
    (count("close_deadline"), count("close_immediate"))
}

/// A peer half-close during a graceful close still flushes queued output.
///
/// The read half reports EOF while the close is pending, so the peer-EOF drain
/// writes the accepted frame before the connection ends. Removing the flush
/// record from that path makes this outcome `Abandoned`.
#[tokio::test]
async fn a_peer_half_close_during_a_graceful_close_still_flushes() -> TestResult {
    let (fixture, app) = CloseFixture::new()?;
    let (addr, _shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;
    let (_, handle) = only_connection(&fixture.protocol).await?;
    handle
        .push_low_priority(Bytes::from_static(b"bye"))
        .await
        .map_err(|error| format!("the farewell should be accepted: {error:?}"))?;

    let close = handle.close(CloseMode::graceful(Duration::from_secs(5)));
    tokio::pin!(close);
    // Poll once so the request is recorded before the peer half-closes.
    if futures::poll!(close.as_mut()).is_ready() {
        return Err("the close must wait for the connection to end".into());
    }
    client.shutdown().await?;

    expect_frame(&mut client, b"bye").await?;
    expect_end_of_stream(&mut client).await?;
    let outcome = close
        .await
        .map_err(|error| format!("the close should be recorded: {error}"))?;
    if outcome != CloseOutcome::Flushed {
        return Err(format!("the drained close should flush, got {outcome:?}").into());
    }
    Ok(())
}

/// A peer that half-closes and stops reading is not reported as flushed.
///
/// The drain cannot write the large queued frame, so the deadline abandons it.
/// Inverting the peer-EOF flush condition would report this close as
/// `Flushed`.
#[tokio::test]
async fn a_peer_that_half_closes_and_stops_reading_is_not_flushed() -> TestResult {
    /// Deadline the close is given.
    const DEADLINE: Duration = Duration::from_millis(300);
    /// Slack allowed for the server to observe the deadline and finish.
    const SLACK: Duration = Duration::from_secs(3);

    let (fixture, app) = CloseFixture::with_max_frame_length(MAX_FRAME_LENGTH)?;
    let (addr, _shutdown) = spawn_server(app).await?;
    let mut client = connect_stalled_peer(&fixture, addr).await?;
    let (_, handle) = only_connection(&fixture.protocol).await?;

    let close = handle.close(CloseMode::graceful(DEADLINE));
    tokio::pin!(close);
    if futures::poll!(close.as_mut()).is_ready() {
        return Err("the close must wait for the connection to end".into());
    }
    client.shutdown().await?;

    let outcome = timeout(DEADLINE + SLACK, close)
        .await
        .map_err(|_| "the stalled close should finish within its deadline")?
        .map_err(|error| format!("the close should be recorded: {error}"))?;
    if outcome == CloseOutcome::Flushed {
        return Err("a stalled peer must not report a flush".into());
    }
    drop(client);
    Ok(())
}
