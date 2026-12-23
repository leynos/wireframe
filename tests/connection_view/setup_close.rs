//! Proof that a close requested during setup ends the connection.
//!
//! The connection is published before its setup callback runs, so another
//! task can find its push handle and ask it to close while setup is still
//! pending. Nothing reads frames or writes output until setup returns, so the
//! request must be observed by the wait on setup itself. Otherwise the socket
//! and the registry entry would outlive the request for as long as setup
//! took, and the caller awaiting the close would wait with them.
//!
//! An immediate close ends setup at once, while a graceful close leaves it
//! running until its deadline passes. Neither runs teardown, because setup
//! produced no value for it to release.

use std::{
    io,
    panic::{AssertUnwindSafe, resume_unwind},
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::FutureExt;
use tokio::{
    io::{DuplexStream, duplex},
    sync::Notify,
    time::{Instant, timeout},
};
use wireframe::{
    app::{ConnectionView, Envelope, PreparedApp, WireframeApp},
    close::{CloseMode, CloseRequest},
    push::PushHandle,
    serializer::BincodeSerializer,
    session::{ConnectionId, SessionRegistry},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{TestError, TestResult};

/// Longest any step may take before the test fails.
///
/// A regression here is a hang, so the bound is what turns it into a failure.
const STEP_BOUND: Duration = Duration::from_secs(10);

/// What the pending setup callback shares with its test.
#[derive(Default)]
struct PendingSetup {
    /// Connection the callback was started for.
    connection_id: Mutex<Option<ConnectionId>>,
    /// Notified once the callback has recorded its connection.
    entered: Notify,
}

/// One published connection whose setup callback never finishes.
struct PendingConnection {
    /// Client half, kept open for as long as the connection should live.
    client: DuplexStream,
    /// Identifier the connection published under.
    connection_id: ConnectionId,
    /// Handle the registry published for this connection.
    handle: PushHandle<Bytes>,
    /// Supervised connection task.
    connection: ServerTaskGuard<io::Result<()>>,
}

/// Build an application whose setup never finishes by itself.
async fn build_pending_app(
    registry: &Arc<SessionRegistry<Bytes>>,
    pending: &Arc<PendingSetup>,
    teardowns: &Arc<AtomicUsize>,
) -> TestResult<PreparedApp<BincodeSerializer, (), Envelope>> {
    let setup_pending = Arc::clone(pending);
    let teardown_count = Arc::clone(teardowns);
    WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .with_session_registry(Arc::clone(registry))
        .on_connection_setup(move |connection: ConnectionView<'static>| {
            let shared = Arc::clone(&setup_pending);
            async move {
                *shared
                    .connection_id
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = connection.connection_id();
                shared.entered.notify_one();
                // Setup never finishes by itself: only the close can end it.
                std::future::pending::<()>().await;
            }
        })?
        .on_connection_teardown(move |()| {
            let count = Arc::clone(&teardown_count);
            async move {
                count.fetch_add(1, Ordering::SeqCst);
            }
        })?
        .prepare()
        .await
        .map_err(|error| format!("prepare app: {error}").into())
}

/// Start one connection and wait until its setup callback is pending.
async fn start_pending_setup(
    registry: Arc<SessionRegistry<Bytes>>,
    app: PreparedApp<BincodeSerializer, (), Envelope>,
    pending: &PendingSetup,
) -> TestResult<PendingConnection> {
    let (client, server) = duplex(64);
    let connection = ServerTaskGuard::new(tokio::spawn(async move {
        app.handle_connection_result(server).await
    }));
    if timeout(STEP_BOUND, pending.entered.notified())
        .await
        .is_err()
    {
        let _cleanup = connection.abort_and_join().await;
        return Err("connection setup never started".into());
    }
    let connection_id = pending
        .connection_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .ok_or("setup observed no connection identifier")?;
    let Some(handle) = registry.get(&connection_id) else {
        let _cleanup = connection.abort_and_join().await;
        return Err("the connection should be published while setup runs".into());
    };
    Ok(PendingConnection {
        client,
        connection_id,
        handle,
        connection,
    })
}

/// A close asked for while setup is pending closes the connection.
#[tokio::test]
async fn immediate_close_during_setup_ends_the_connection_without_teardown() -> TestResult {
    let registry: Arc<SessionRegistry<Bytes>> = Arc::new(SessionRegistry::new());
    let pending = Arc::new(PendingSetup::default());
    let teardowns = Arc::new(AtomicUsize::new(0));
    let app = build_pending_app(&registry, &pending, &teardowns).await?;
    let PendingConnection {
        client,
        connection_id,
        handle,
        connection,
    } = start_pending_setup(Arc::clone(&registry), app, &pending).await?;

    let ((), outcome) = connection
        .run_and_join_within(STEP_BOUND, async move {
            timeout(STEP_BOUND, handle.close(CloseMode::Immediate))
                .await
                .map_err(|_| "the close was not observed while setup was pending")?
                .map_err(|error| format!("the close request was refused: {error}"))?;
            Ok::<(), TestError>(())
        })
        .await?;
    match outcome {
        JoinOutcome::Finished(result) => {
            result?;
        }
        JoinOutcome::Failed(error) => return Err(error.into()),
        JoinOutcome::TimedOut => return Err("the connection task outlived its close".into()),
    }
    drop(client);
    assert_closed_without_teardown(&registry, connection_id, &teardowns, "closed")
}

/// Check the closed connection was deregistered and ran no teardown.
fn assert_closed_without_teardown(
    registry: &SessionRegistry<Bytes>,
    connection_id: ConnectionId,
    teardowns: &AtomicUsize,
    description: &str,
) -> TestResult {
    if registry.get(&connection_id).is_some() {
        return Err(format!("the {description} connection left its registry entry behind").into());
    }
    let ran = teardowns.load(Ordering::SeqCst);
    if ran != 0 {
        return Err(format!("setup produced no state, yet teardown ran {ran} time(s)").into());
    }
    Ok(())
}

/// A graceful close leaves setup running until its deadline, then ends it.
#[tokio::test(start_paused = true)]
async fn graceful_close_during_setup_waits_for_its_deadline_without_teardown() -> TestResult {
    /// Deadline the graceful close is given.
    const DEADLINE: Duration = Duration::from_millis(200);
    /// Portion of the deadline after which setup must still be pending.
    const EARLY_STEP: Duration = Duration::from_millis(50);

    let registry: Arc<SessionRegistry<Bytes>> = Arc::new(SessionRegistry::new());
    let pending = Arc::new(PendingSetup::default());
    let teardowns = Arc::new(AtomicUsize::new(0));
    let app = build_pending_app(&registry, &pending, &teardowns).await?;
    let PendingConnection {
        client,
        connection_id,
        handle,
        connection,
    } = start_pending_setup(Arc::clone(&registry), app, &pending).await?;

    verify_graceful_close(handle, connection, DEADLINE, EARLY_STEP).await?;
    drop(client);
    assert_closed_without_teardown(&registry, connection_id, &teardowns, "gracefully closed")
}

/// Request a graceful close, check setup stays pending, and bound the ending.
async fn verify_graceful_close(
    handle: PushHandle<Bytes>,
    connection: ServerTaskGuard<io::Result<()>>,
    deadline: Duration,
    early_step: Duration,
) -> TestResult {
    /// Slack allowed above the deadline once the paused clock auto-advances.
    const SLACK: Duration = Duration::from_millis(10);

    let started = Instant::now();
    let prepared = AssertUnwindSafe(async {
        let request = handle
            .request_close(CloseMode::graceful(deadline))
            .map_err(|error| format!("the close request was refused: {error}"))?;
        if request != CloseRequest::Accepted {
            return Err(format!("the graceful close should be accepted, got {request:?}").into());
        }
        // A graceful close is a deadline, not an instruction to abandon setup.
        // The clock is paused, so only the explicit advance can let the deadline
        // pass; a busy host cannot race this check.
        tokio::time::advance(early_step).await;
        if !connection.is_running() {
            return Err("a graceful close ended setup before its deadline passed".into());
        }
        Ok::<(), TestError>(())
    })
    .catch_unwind()
    .await;
    match prepared {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let _cleanup = connection.abort_and_join().await;
            return Err(error);
        }
        Err(payload) => {
            let _cleanup = connection.abort_and_join().await;
            resume_unwind(payload);
        }
    }
    // No further manual advance: awaiting the connection lets the paused clock
    // auto-advance to the deadline it is waiting for, so the elapsed time is
    // the deadline itself rather than whatever this test chose to jump to.
    match connection.join_within(STEP_BOUND).await {
        JoinOutcome::Finished(result) => {
            result?;
        }
        JoinOutcome::Failed(error) => return Err(error.into()),
        JoinOutcome::TimedOut => {
            return Err("the connection outlived its graceful deadline".into());
        }
    }
    let elapsed = started.elapsed();
    if elapsed < deadline {
        return Err(
            format!("setup ended after {elapsed:?}, before its {deadline:?} deadline").into(),
        );
    }
    if elapsed > deadline + SLACK {
        return Err(
            format!("setup outlived its {deadline:?} deadline, ending after {elapsed:?}").into(),
        );
    }
    Ok(())
}
