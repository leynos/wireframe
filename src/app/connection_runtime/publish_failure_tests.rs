//! A connection whose push-queue template cannot be built fails before setup.
//!
//! Preparation validates the stored template, so reaching this branch is a
//! defensive backstop rather than an ordinary configuration error. The test
//! still pins the ordering promise: publication happens before setup, so a
//! failure to publish ends the connection without running either lifecycle
//! hook and without leaving a registry entry behind.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use tokio::{io::duplex, time::timeout};
use tokio_util::sync::CancellationToken;

use super::tests::context;
use crate::{
    app::{Envelope, WireframeApp, inbound_handler::process_connection},
    push::PushQueues,
    serializer::BincodeSerializer,
    test_helpers::counting_teardown,
};

/// Longest the connection may take before the test treats it as stranded.
const STEP_BOUND: Duration = Duration::from_secs(5);

/// Publication failure ends the connection before either lifecycle hook runs.
#[tokio::test]
async fn an_unbuildable_push_template_ends_the_connection_before_setup() {
    let setups = Arc::new(AtomicUsize::new(0));
    let teardowns = Arc::new(AtomicUsize::new(0));
    let setup_count = Arc::clone(&setups);
    let prepared = WireframeApp::<BincodeSerializer, (), Envelope>::new()
        .expect("build application")
        .on_connection_setup(move |_| {
            let count = Arc::clone(&setup_count);
            async move {
                count.fetch_add(1, Ordering::SeqCst);
            }
        })
        .expect("register setup hook")
        .on_connection_teardown(counting_teardown(Arc::clone(&teardowns)))
        .expect("register teardown hook")
        .prepare()
        .await
        .expect("prepare application");
    let shutdown = CancellationToken::new();
    let drain = crate::close::DrainSignal::never();
    let mut processing = context(&prepared, &shutdown, &drain);
    // Preparation rejects this capacity, so it is only reachable from a test
    // that bypasses the prepared template on purpose.
    processing.push_queues = PushQueues::<Bytes>::builder().high_capacity(0);

    let (client, server) = duplex(64);
    let error = timeout(STEP_BOUND, process_connection(server, processing))
        .await
        .expect("publication must fail without waiting for setup")
        .expect_err("an unbuildable template must end the connection");
    drop(client);

    let message = error.to_string();
    assert!(
        message.contains("failed to build connection push queues"),
        "the error should name the failed push-queue build, got {message:?}"
    );
    assert_eq!(
        setups.load(Ordering::SeqCst),
        0,
        "setup must not run when publication fails"
    );
    assert_eq!(
        teardowns.load(Ordering::SeqCst),
        0,
        "teardown must not run when setup produced no value"
    );
    assert!(
        prepared.session_registry.active_ids().is_empty(),
        "no registry entry may survive a failed publication"
    );
}
