//! Proof that a setup-time push on a full queue cannot strand its connection.
//!
//! Setup can reach its own connection's push handle, and nothing drains that
//! connection's queues until setup returns. An awaited push that found the
//! queue full would therefore wait on a drain that is itself waiting on
//! setup. The contract is that the push fails at once with
//! [`PushError::QueueFull`] and the connection carries on.
//!
//! The scenario uses the smallest queue the builder allows. Setup fills it
//! through the supported API, attempts one push more, and returns. The test
//! then proves the connection started, delivered the accepted frame, reported
//! the refusal to setup, tore down once, and left no registry entry behind.

use std::{
    io,
    sync::{
        Arc,
        Mutex,
        PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::{FutureExt, SinkExt, StreamExt};
use tokio::{io::duplex, sync::Notify, time::timeout};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{ConnectionView, Envelope, WireframeApp},
    push::{PushError, PushHandle, PushQueues},
    serializer::BincodeSerializer,
    session::{ConnectionId, SessionRegistry},
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::{TestError, TestResult};

/// Longest the whole connection may take before the test fails.
///
/// A regression here is a hang, so the bound is what turns it into a failure.
/// It is far above what the exchange needs: the assertion is the refusal that
/// setup records, not that this timer did not fire.
const CONNECTION_BOUND: Duration = Duration::from_secs(10);

/// What setup observed while pushing to its own connection.
struct SetupPushes {
    /// Connection setup ran for.
    connection_id: Option<ConnectionId>,
    /// Outcome of the push that fits the queue.
    within_capacity: Option<Result<(), PushError>>,
    /// Outcome of the push attempted once the queue was full.
    beyond_capacity: Option<Result<(), PushError>>,
    /// The handle setup pushed through, kept alive for the test.
    ///
    /// The registry holds weak references, so a lookup also reports nothing
    /// once every handle is gone. Keeping this one means a missing entry can
    /// only be an entry the connection removed.
    handle: Option<PushHandle<Bytes>>,
}

/// Setup values handed to teardown, in order.
type TornDown = Arc<Mutex<Vec<SetupPushes>>>;

/// Fill this connection's single-slot queue, then push once more.
async fn push_past_capacity(
    registry: Arc<SessionRegistry<Bytes>>,
    connection: ConnectionView<'static>,
) -> SetupPushes {
    let connection_id = connection.connection_id();
    let Some(handle) = connection_id.and_then(|id| registry.get(&id)) else {
        return SetupPushes {
            connection_id,
            within_capacity: None,
            beyond_capacity: None,
            handle: None,
        };
    };
    let within_capacity = handle
        .push_high_priority(Bytes::from_static(b"accepted"))
        .await;
    // Before the fix this await never returned: the queue is full and only
    // the end of setup could drain it.
    let beyond_capacity = handle
        .push_high_priority(Bytes::from_static(b"refused"))
        .await;
    SetupPushes {
        connection_id,
        within_capacity: Some(within_capacity),
        beyond_capacity: Some(beyond_capacity),
        handle: Some(handle),
    }
}

/// Build an application whose setup pushes past a single-slot queue.
fn build_app(
    registry: &Arc<SessionRegistry<Bytes>>,
    torn_down: &TornDown,
) -> wireframe::app::Result<WireframeApp<BincodeSerializer, SetupPushes, Envelope>> {
    let setup_registry = Arc::clone(registry);
    let sink = Arc::clone(torn_down);
    let queues = PushQueues::<Bytes>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .unlimited();
    WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .with_session_registry(Arc::clone(registry))
        .with_push_queues(queues)
        .on_connection_setup(move |connection: ConnectionView<'static>| {
            push_past_capacity(Arc::clone(&setup_registry), connection)
        })?
        .on_connection_teardown(move |pushes: SetupPushes| {
            let received = Arc::clone(&sink);
            async move {
                received
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(pushes);
            }
        })
}

/// What a pending setup shares with the task pushing to its connection.
#[derive(Default)]
struct HeldSetup {
    /// Connection the callback was started for.
    connection_id: Mutex<Option<ConnectionId>>,
    /// Notified once setup has recorded its connection.
    entered: Notify,
    /// Notified when the test lets setup return.
    release: Notify,
}

/// Build an application whose setup waits until the test releases it.
fn build_held_app(
    registry: &Arc<SessionRegistry<Bytes>>,
    held: &Arc<HeldSetup>,
    setups: &Arc<AtomicUsize>,
    teardowns: &Arc<AtomicUsize>,
) -> TestResult<WireframeApp<BincodeSerializer, (), Envelope>> {
    let setup_held = Arc::clone(held);
    let setup_count = Arc::clone(setups);
    let teardown_count = Arc::clone(teardowns);
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .with_session_registry(Arc::clone(registry))
        .with_push_queues(
            PushQueues::<Bytes>::builder()
                .high_capacity(1)
                .low_capacity(1)
                .unlimited(),
        )
        .on_connection_setup(move |connection: ConnectionView<'static>| {
            let shared = Arc::clone(&setup_held);
            let count = Arc::clone(&setup_count);
            async move {
                *shared
                    .connection_id
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = connection.connection_id();
                count.fetch_add(1, Ordering::SeqCst);
                shared.entered.notify_one();
                shared.release.notified().await;
            }
        })?
        .on_connection_teardown(move |()| {
            let count = Arc::clone(&teardown_count);
            async move {
                count.fetch_add(1, Ordering::SeqCst);
            }
        })?;
    Ok(app)
}

/// Require the guarded connection to finish cleanly within its bound.
fn check_connection(outcome: JoinOutcome<io::Result<()>>, timeout_message: &str) -> TestResult {
    match outcome {
        JoinOutcome::Finished(result) => {
            result?;
            Ok(())
        }
        JoinOutcome::Failed(error) => Err(error.into()),
        JoinOutcome::TimedOut => Err(timeout_message.to_owned().into()),
    }
}

/// Fill a held lane, then require the next push to be refused at once.
fn refuse_on_a_full_held_lane(handle: &PushHandle<Bytes>) -> TestResult {
    // Room in the lane is usable, whether or not setup is running.
    handle
        .push_high_priority(Bytes::from_static(b"accepted"))
        .now_or_never()
        .ok_or("a held lane with room must accept at once")?
        .map_err(|error| format!("the accepted push was refused: {error:?}"))?;
    // The lane is now full and nothing can drain it until setup returns, so a
    // waiting push here would strand the connection.
    let refused = handle
        .push_high_priority(Bytes::from_static(b"refused"))
        .now_or_never();
    if refused != Some(Err(PushError::QueueFull)) {
        return Err(format!("a full held lane must refuse at once, got {refused:?}").into());
    }
    Ok(())
}

/// A push from a second task while setup is pending is refused on a full lane.
///
/// The hold applies to every producer, not only to setup itself: another task
/// that found a full lane must not wait for a drain that cannot start until
/// setup returns.
#[tokio::test]
async fn a_second_task_pushing_during_setup_is_refused_at_once_on_a_full_lane() -> TestResult {
    let registry = Arc::new(SessionRegistry::new());
    let setups = Arc::new(AtomicUsize::new(0));
    let teardowns = Arc::new(AtomicUsize::new(0));
    let held = Arc::new(HeldSetup::default());
    let prepared = build_held_app(&registry, &held, &setups, &teardowns)?
        .prepare()
        .await
        .map_err(|error| format!("prepare app: {error}"))?;
    let (client_io, server) = duplex(1024);
    let connection = ServerTaskGuard::new(tokio::spawn(async move {
        prepared.handle_connection_result(server).await
    }));

    let (connection_id, outcome) = connection
        .run_and_join_within(CONNECTION_BOUND, async {
            timeout(CONNECTION_BOUND, held.entered.notified())
                .await
                .map_err(|_| "connection setup never started")?;
            let connection_id = held
                .connection_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .ok_or("setup observed no connection identifier")?;
            let handle = registry
                .get(&connection_id)
                .ok_or("the connection should be published while setup runs")?;

            refuse_on_a_full_held_lane(&handle)?;
            held.release.notify_one();

            let mut client = Framed::new(client_io, LengthDelimitedCodec::new());
            let delivered = timeout(CONNECTION_BOUND, client.next())
                .await
                .map_err(|_| "the connection never started after setup was released")?
                .ok_or("the connection closed before delivering the accepted frame")??;
            if delivered.as_ref() != b"accepted" {
                return Err(format!("expected the accepted frame, got {delivered:?}").into());
            }
            // Closing the sending half lets the connection finish; any frame
            // read before the end of the stream would be the refused one.
            SinkExt::<Bytes>::close(&mut client).await?;
            if let Some(frame) = timeout(CONNECTION_BOUND, client.next())
                .await
                .map_err(|_| "the connection did not close after its peer left")?
            {
                return Err(format!("a refused frame must not be delivered, got {frame:?}").into());
            }
            Ok::<_, TestError>(connection_id)
        })
        .await?;
    check_connection(
        outcome,
        "the connection task was stranded after its peer left",
    )?;

    if setups.load(Ordering::SeqCst) != 1 {
        return Err("setup should run once".into());
    }
    if teardowns.load(Ordering::SeqCst) != 1 {
        return Err("teardown should run once after the released setup".into());
    }
    if registry.get(&connection_id).is_some() {
        return Err("the finished connection left its registry entry behind".into());
    }
    Ok(())
}

/// A push past a full queue during setup is refused, and the connection runs.
#[tokio::test]
async fn setup_push_past_a_full_queue_is_refused_and_the_connection_starts() -> TestResult {
    let registry = Arc::new(SessionRegistry::new());
    let torn_down: TornDown = Arc::new(Mutex::new(Vec::new()));
    let prepared = build_app(&registry, &torn_down)?
        .prepare()
        .await
        .map_err(|error| format!("prepare app: {error}"))?;
    let (client_io, server) = duplex(1024);
    let connection = ServerTaskGuard::new(tokio::spawn(async move {
        prepared.handle_connection_result(server).await
    }));
    let (delivered, outcome) = connection
        .run_and_join_within(CONNECTION_BOUND, async {
            let mut client = Framed::new(client_io, LengthDelimitedCodec::new());
            // The frame setup queued is written once the connection starts,
            // which it can only do if setup returned.
            let delivered = timeout(CONNECTION_BOUND, client.next())
                .await
                .map_err(|_| "the connection never started: setup is stranded on its own queue")?
                .ok_or("the connection closed before delivering the queued frame")??;
            drop(client);
            Ok::<_, TestError>(delivered)
        })
        .await?;
    check_connection(
        outcome,
        "the connection task was stranded after its peer left",
    )?;

    if delivered.as_ref() != b"accepted" {
        return Err(format!("expected the accepted frame, got {delivered:?}").into());
    }
    let pushes = std::mem::take(&mut *torn_down.lock().unwrap_or_else(PoisonError::into_inner));
    let [observed] = pushes.as_slice() else {
        return Err(format!("teardown should run once, ran {} times", pushes.len()).into());
    };
    if observed.within_capacity != Some(Ok(())) {
        return Err(format!(
            "a push below capacity must be accepted, got {:?}",
            observed.within_capacity
        )
        .into());
    }
    if observed.beyond_capacity != Some(Err(PushError::QueueFull)) {
        return Err(format!(
            "a push past a full queue must report QueueFull, got {:?}",
            observed.beyond_capacity
        )
        .into());
    }
    let connection_id = observed
        .connection_id
        .ok_or("setup observed no connection identifier")?;
    if observed.handle.is_none() {
        return Err("setup should have kept the handle it pushed through".into());
    }
    if registry.get(&connection_id).is_some() {
        return Err("the finished connection left its registry entry behind".into());
    }
    Ok(())
}
