//! Gauge coverage for a connection handed to a raw phase.
//!
//! A hand-over keeps the connection counted for as long as the raw phase owns
//! the socket. These tests check the gauge, the lifetime of the handed-over
//! stream, and exactly-once teardown when the phase is cancelled.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use metrics_util::debugging::DebuggingRecorder;
use tokio::{io::AsyncReadExt, net::TcpStream, sync::Notify, time::timeout};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::{
    ActiveConnection,
    ConnectionTask,
    PreambleHooks,
    TestPreamble,
    connected_pair,
    prepared_default_app,
    read_active_gauge,
    spawn_connection_task,
    with_current_thread_recorder,
    write_preamble,
};
use crate::{
    close::ConnectionStop,
    server::{PreambleOutcome, PreambleSuccessSlot},
};

/// Teardown signal raised when a handed-over raw phase future is dropped.
struct RawPhaseTeardown(Arc<AtomicUsize>);

impl Drop for RawPhaseTeardown {
    fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
}

/// Build preamble hooks whose outcome hands the connection to `handler`.
fn handover_hooks<H>(handler: H) -> PreambleHooks<TestPreamble>
where
    H: FnOnce(TcpStream, Vec<u8>) -> futures::future::BoxFuture<'static, ()> + Send + 'static,
{
    let handler_slot = Arc::new(std::sync::Mutex::new(Some(handler)));
    PreambleHooks {
        on_success: Some(PreambleSuccessSlot::Outcome(Arc::new(
            move |_preamble: &TestPreamble, _stream| {
                let handler_for_call = Arc::clone(&handler_slot);
                Box::pin(async move {
                    let handover = handler_for_call
                        .lock()
                        .map_err(|_| std::io::Error::other("handover slot poisoned"))?
                        .take()
                        .ok_or_else(|| std::io::Error::other("handover handler ran twice"))?;
                    Ok(PreambleOutcome::handover(handover))
                })
            },
        ))),
        on_failure: None,
        strategy: None,
        timeout: None,
    }
}

/// Assert that the peer sees neither data nor a close while a raw phase is
/// pending.
async fn assert_peer_pending(client: &mut TcpStream) {
    let mut probe = [0_u8; 1];
    assert!(
        timeout(Duration::from_millis(100), client.read(&mut probe))
            .await
            .is_err(),
        "the raw phase must keep the connection open"
    );
}

/// Assert that the peer observes EOF once the raw phase is dropped.
async fn assert_peer_closed(client: &mut TcpStream) {
    let mut probe = [0_u8; 1];
    let Ok(closed) = timeout(Duration::from_secs(5), client.read(&mut probe)).await else {
        panic!("the peer must observe the closed connection");
    };
    let Ok(byte_count) = closed else {
        panic!("reading the closed connection must not fail");
    };
    assert_eq!(
        byte_count, 0,
        "dropping the raw phase must close the socket"
    );
}

/// Write the preamble and wait until the handed-over raw phase has started.
async fn start_raw_phase(client: &mut TcpStream, started: &Notify) {
    let written = write_preamble(
        client,
        &TestPreamble {
            id: 11,
            message: String::from("handover"),
        },
    )
    .await;
    assert!(written.is_ok(), "writing the preamble must succeed");
    let started_on_time = timeout(Duration::from_secs(5), started.notified()).await;
    assert!(
        started_on_time.is_ok(),
        "the raw phase must start before the assertion"
    );
    tokio::task::yield_now().await;
}

/// Cancel the raw phase and wait for the tracker to drain.
async fn cancel_and_drain(shutdown: &CancellationToken, tracker: &TaskTracker) {
    shutdown.cancel();
    tracker.close();
    let drained = timeout(Duration::from_secs(5), tracker.wait()).await;
    assert!(
        drained.is_ok(),
        "cancelling the raw phase must let the tracker drain"
    );
}

/// The gauge covers a connection whose raw phase owns the stream.
#[test]
fn gauge_covers_a_raw_phase_handover() {
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    with_current_thread_recorder(&recorder, async move {
        let (mut client, stream) = connected_pair().await.expect("connect test pair");
        let app = prepared_default_app().await.expect("prepare default app");
        let tracker = TaskTracker::new();
        let shutdown = CancellationToken::new();
        let teardowns = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());

        let teardowns_in_handler = Arc::clone(&teardowns);
        let started_in_handler = Arc::clone(&started);
        let hooks = handover_hooks(move |handed_over_stream, _unread| {
            let teardowns_for_handler = Arc::clone(&teardowns_in_handler);
            let started_for_handler = Arc::clone(&started_in_handler);
            Box::pin(async move {
                // The raw phase must own the live connection until it is
                // cancelled, or the gauge would cover only a dead socket.
                let _stream = handed_over_stream;
                let _teardown = RawPhaseTeardown(teardowns_for_handler);
                started_for_handler.notify_one();
                std::future::pending::<()>().await;
            })
        });

        spawn_connection_task(
            ConnectionTask {
                stream,
                service: app,
                hooks,
                connection: ActiveConnection::new(),
                stop: ConnectionStop::stopped_by(shutdown.clone()),
            },
            &tracker,
        );

        start_raw_phase(&mut client, &started).await;

        // The peer must not observe a close while the raw phase is pending;
        // a socket dropped when the handler closure returned would fail here.
        assert_peer_pending(&mut client).await;

        assert_eq!(
            read_active_gauge(&snapshotter),
            1.0,
            "a raw phase owning the stream must keep the connection counted"
        );

        cancel_and_drain(&shutdown, &tracker).await;

        assert_peer_closed(&mut client).await;

        assert_eq!(
            read_active_gauge(&snapshotter),
            -1.0,
            "cancelling the raw phase must release the gauge"
        );
        assert_eq!(
            teardowns.load(Ordering::SeqCst),
            1,
            "the raw phase must be torn down exactly once"
        );
    })
    .expect("run the raw-phase handover scenario");
}

#[path = "connection_spawner_teardown_tests.rs"]
mod teardown;
