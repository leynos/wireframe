//! Coverage for lending setup state to handlers and returning it to teardown.
//!
//! The runtime owns the setup value and lends it by reference while
//! processing runs. These tests pin the three edges of that loan: setup sees
//! an identity that is already published, a handler reads and changes the
//! value its own connection's setup built, and teardown receives that same
//! value afterwards — including when the handler that changed it panicked.

use std::{
    panic::AssertUnwindSafe,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use futures::FutureExt;
use rstest::rstest;
use tokio::io::{AsyncWriteExt, duplex};

use super::tests::{drive, request_frame};
use crate::{
    app::{ConnectionView, Envelope, Handler, PreparedApp, WireframeApp},
    serializer::BincodeSerializer,
    session::{ConnectionId, SessionRegistry},
};

/// Frame type of the default codec, which keys the session registry.
type Frame = bytes::Bytes;

/// Setup value the handlers under test read and change.
///
/// Not `Clone`, so the value teardown receives is the one setup built.
struct Probe {
    /// Identifier setup observed.
    connection_id: Option<ConnectionId>,
    /// Whether setup found its own push handle in the registry.
    was_published_at_setup: bool,
    /// Set by the handler through the lent borrow.
    was_touched: AtomicBool,
}

/// What a handler without setup state saw through its view.
#[derive(Debug)]
struct Sighting {
    /// Identifier the view reported.
    connection_id: Option<ConnectionId>,
    /// Whether the view lent any state.
    has_state: bool,
}

/// What teardown observed, shared with the test body.
#[derive(Default)]
struct Observations {
    /// Probes teardown received, in order.
    torn_down: Mutex<Vec<Probe>>,
    /// Identifier the handler read from its view.
    handler_saw: Mutex<Option<ConnectionId>>,
    /// Whether the registry still held the entry when teardown ran.
    was_registered_at_teardown: AtomicBool,
    /// Teardown invocations.
    teardowns: AtomicUsize,
}

/// Route that marks the lent probe, then panics when `should_panic` is set.
fn touching_handler(observations: Arc<Observations>, should_panic: bool) -> Handler<Envelope> {
    Arc::new(move |_request: &Envelope, connection: ConnectionView<'_>| {
        let seen = Arc::clone(&observations);
        Box::pin(async move {
            // Yield so the borrow of the lent state is held across an await.
            tokio::task::yield_now().await;
            *seen.handler_saw.lock().expect("handler mutex") = connection.connection_id();
            if let Some(probe) = connection.state::<Probe>() {
                probe.was_touched.store(true, Ordering::SeqCst);
            }
            assert!(!should_panic, "handler boom");
        })
    })
}

/// Prepare an application whose setup builds a [`Probe`] from its view.
async fn prepared_probe_app(
    observations: &Arc<Observations>,
    should_panic: bool,
) -> PreparedApp<BincodeSerializer, Probe, Envelope> {
    let registry: Arc<SessionRegistry<Frame>> = Arc::new(SessionRegistry::new());
    let setup_registry = Arc::clone(&registry);
    let teardown_registry = Arc::clone(&registry);
    let sink = Arc::clone(observations);
    WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("build application")
        .with_session_registry(registry)
        .route(1, touching_handler(Arc::clone(observations), should_panic))
        .expect("register route")
        .on_connection_setup(move |connection: ConnectionView<'static>| {
            let published = Arc::clone(&setup_registry);
            async move {
                let connection_id = connection.connection_id();
                Probe {
                    connection_id,
                    was_published_at_setup: connection_id
                        .is_some_and(|id| published.get(&id).is_some()),
                    was_touched: AtomicBool::new(false),
                }
            }
        })
        .expect("register setup hook")
        .on_connection_teardown(move |probe: Probe| {
            let observed = Arc::clone(&sink);
            let entries = Arc::clone(&teardown_registry);
            async move {
                let is_registered = probe
                    .connection_id
                    .is_some_and(|id| entries.get(&id).is_some());
                observed
                    .was_registered_at_teardown
                    .store(is_registered, Ordering::SeqCst);
                observed.teardowns.fetch_add(1, Ordering::SeqCst);
                observed
                    .torn_down
                    .lock()
                    .expect("teardown mutex")
                    .push(probe);
            }
        })
        .expect("register teardown hook")
        .prepare()
        .await
        .expect("prepare application")
}

/// Send one request to route 1, close the client, and drive the connection.
async fn serve_one_request(
    prepared: &PreparedApp<BincodeSerializer, Probe, Envelope>,
) -> std::thread::Result<std::io::Result<()>> {
    let (mut client, server) = duplex(1024);
    client
        .write_all(&request_frame(1))
        .await
        .expect("write request");
    client.shutdown().await.expect("close client");
    let outcome = AssertUnwindSafe(drive(prepared, server, None))
        .catch_unwind()
        .await;
    drop(client);
    outcome
}

/// Take the single probe teardown received.
fn only_probe(observations: &Observations) -> Probe {
    let mut torn_down = observations.torn_down.lock().expect("teardown mutex");
    assert_eq!(
        torn_down.len(),
        1,
        "teardown must receive exactly one probe"
    );
    torn_down.remove(0)
}

/// Setup is told which connection it is building state for.
#[tokio::test]
async fn setup_observes_an_identity_that_is_already_published() {
    let observations = Arc::new(Observations::default());
    let prepared = prepared_probe_app(&observations, false).await;

    serve_one_request(&prepared)
        .await
        .expect("the connection must not panic")
        .expect("the connection should finish cleanly");

    let probe = only_probe(&observations);
    assert!(
        probe.connection_id.is_some(),
        "setup must observe the connection's identifier"
    );
    assert!(
        probe.was_published_at_setup,
        "the push handle must be published before setup runs"
    );
    assert_eq!(
        *observations.handler_saw.lock().expect("handler mutex"),
        probe.connection_id,
        "the handler must see the identifier setup saw"
    );
}

/// How the handler under test ends.
#[derive(Clone, Copy, Debug)]
enum HandlerEnding {
    /// The handler returns normally and the connection ends cleanly.
    Returns,
    /// The handler panics after changing the lent value.
    Panics,
}

impl HandlerEnding {
    /// Return whether the handler should panic.
    const fn is_panic(self) -> bool { matches!(self, Self::Panics) }
}

/// Teardown receives the value a handler changed through its view, exactly
/// once, whether the handler returned or panicked.
#[rstest]
#[case::handler_returns(HandlerEnding::Returns)]
#[case::handler_panics(HandlerEnding::Panics)]
#[tokio::test]
async fn teardown_receives_the_value_the_handler_changed(#[case] ending: HandlerEnding) {
    let observations = Arc::new(Observations::default());
    let prepared = prepared_probe_app(&observations, ending.is_panic()).await;

    let outcome = serve_one_request(&prepared).await;

    match ending {
        HandlerEnding::Returns => assert!(
            matches!(&outcome, Ok(Ok(()))),
            "a connection whose handler returned must finish cleanly, got {outcome:?}"
        ),
        HandlerEnding::Panics => assert!(
            outcome.is_err(),
            "a handler panic must be re-raised after teardown"
        ),
    }
    let probe = only_probe(&observations);
    assert!(
        probe.was_touched.load(Ordering::SeqCst),
        "teardown must receive the value as the handler left it"
    );
    assert_eq!(
        observations.teardowns.load(Ordering::SeqCst),
        1,
        "teardown must run exactly once, however the handler ended"
    );
    assert!(
        !observations
            .was_registered_at_teardown
            .load(Ordering::SeqCst),
        "the registry entry must be released before teardown runs"
    );
}

/// Without a setup hook a handler still learns its identifier, and no state.
#[tokio::test]
async fn connection_without_setup_lends_identity_but_no_state() {
    let seen: Arc<Mutex<Option<Sighting>>> = Arc::new(Mutex::new(None));
    let recorder = Arc::clone(&seen);
    let handler: Handler<Envelope> = Arc::new(move |_request, connection| {
        let record = Arc::clone(&recorder);
        Box::pin(async move {
            let has_state = connection.state::<()>().is_some();
            *record.lock().expect("recorder mutex") = Some(Sighting {
                connection_id: connection.connection_id(),
                has_state,
            });
        })
    });
    let prepared = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("build application")
        .route(1, handler)
        .expect("register route")
        .prepare()
        .await
        .expect("prepare application");
    let (mut client, server) = duplex(1024);
    client
        .write_all(&request_frame(1))
        .await
        .expect("write request");
    client.shutdown().await.expect("close client");

    drive(&prepared, server, None)
        .await
        .expect("the connection should finish cleanly");
    drop(client);

    let observed = seen.lock().expect("recorder mutex").take();
    assert!(
        matches!(
            observed,
            Some(Sighting {
                connection_id: Some(_),
                has_state: false
            })
        ),
        "expected an identifier and no state, got {observed:?}"
    );
}
