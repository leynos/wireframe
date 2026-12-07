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
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt;
use tokio::{io::duplex, time::timeout};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::{
    app::{ConnectionView, Envelope, WireframeApp},
    push::{PushError, PushHandle, PushQueues},
    serializer::BincodeSerializer,
    session::{ConnectionId, SessionRegistry},
};
use wireframe_testing::TestResult;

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
    let connection = tokio::spawn(async move { prepared.handle_connection_result(server).await });
    let mut client = Framed::new(client_io, LengthDelimitedCodec::new());

    // The frame setup queued is written once the connection starts, which it
    // can only do if setup returned.
    let delivered = timeout(CONNECTION_BOUND, client.next())
        .await
        .map_err(|_| "the connection never started: setup is stranded on its own queue")?
        .ok_or("the connection closed before delivering the queued frame")??;
    drop(client);
    timeout(CONNECTION_BOUND, connection)
        .await
        .map_err(|_| "the connection task was stranded after its peer left")???;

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
