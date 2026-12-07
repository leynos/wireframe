//! Proof that a close requested during setup ends the connection.
//!
//! The connection is published before its setup callback runs, so another
//! task can find its push handle and ask it to close while setup is still
//! pending. Nothing reads frames or writes output until setup returns, so the
//! request must be observed by the wait on setup itself. Otherwise the socket
//! and the registry entry would outlive the request for as long as setup
//! took, and the caller awaiting the close would wait with them.

use std::{
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use tokio::{io::duplex, sync::Notify, time::timeout};
use wireframe::{
    app::{ConnectionView, Envelope, WireframeApp},
    close::CloseMode,
    serializer::BincodeSerializer,
    session::{ConnectionId, SessionRegistry},
};
use wireframe_testing::TestResult;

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

/// A close asked for while setup is pending closes the connection.
#[tokio::test]
async fn immediate_close_during_setup_ends_the_connection_without_teardown() -> TestResult {
    let registry: Arc<SessionRegistry<Bytes>> = Arc::new(SessionRegistry::new());
    let pending = Arc::new(PendingSetup::default());
    let teardowns = Arc::new(AtomicUsize::new(0));
    let setup_pending = Arc::clone(&pending);
    let teardown_count = Arc::clone(&teardowns);
    let prepared = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .with_session_registry(Arc::clone(&registry))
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
        .map_err(|error| format!("prepare app: {error}"))?;
    let (client, server) = duplex(64);
    let connection = tokio::spawn(async move { prepared.handle_connection_result(server).await });

    timeout(STEP_BOUND, pending.entered.notified())
        .await
        .map_err(|_| "connection setup never started")?;
    let connection_id = pending
        .connection_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .ok_or("setup observed no connection identifier")?;
    let handle = registry
        .get(&connection_id)
        .ok_or("the connection should be published while setup runs")?;

    timeout(STEP_BOUND, handle.close(CloseMode::Immediate))
        .await
        .map_err(|_| "the close was not observed while setup was pending")?
        .map_err(|error| format!("the close request was refused: {error}"))?;
    timeout(STEP_BOUND, connection)
        .await
        .map_err(|_| "the connection task outlived its close")???;
    drop(client);

    if registry.get(&connection_id).is_some() {
        return Err("the closed connection left its registry entry behind".into());
    }
    let ran = teardowns.load(Ordering::SeqCst);
    if ran != 0 {
        return Err(format!("setup produced no state, yet teardown ran {ran} time(s)").into());
    }
    Ok(())
}
