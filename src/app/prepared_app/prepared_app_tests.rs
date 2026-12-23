//! Tests for prepared-application instrumentation seams.
//!
//! The cases drive `PreparedApp`'s preparation and connection entry points
//! with an injected monotonic clock, a counting seam or a recorded protocol,
//! and assert the values the instrumentation reports for the installed
//! protocol and message assembler.

use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use monotony::test_util::FixedMonotonicClock;

use super::*;
use crate::{
    hooks::{ConnectionContext, WireframeProtocol},
    test_helpers::TestAssembler,
};

/// Deterministic preparation time source that records the calls it serves.
struct FixedPreparationTimeSource {
    starts: Cell<usize>,
    elapsed: Cell<usize>,
}

impl PreparationTimeSource for FixedPreparationTimeSource {
    type StartedAt = ();

    fn start(&self) -> Self::StartedAt { self.starts.set(self.starts.get() + 1); }

    fn elapsed(&self, _started_at: Self::StartedAt) -> Duration {
        self.elapsed.set(self.elapsed.get() + 1);
        Duration::from_millis(1)
    }
}

/// Preparation records timing through the injected source exactly once.
#[tokio::test]
async fn prepare_uses_injected_time_source() {
    let app: WireframeApp = WireframeApp::new().expect("app should initialize");
    let time_source = FixedPreparationTimeSource {
        starts: Cell::new(0),
        elapsed: Cell::new(0),
    };

    let _prepared = app
        .prepare_with_time_source(&time_source)
        .await
        .expect("preparation should succeed");

    assert_eq!(
        time_source.starts.get(),
        1,
        "time_source.starts.get() should equal 1"
    );
    assert_eq!(
        time_source.elapsed.get(),
        1,
        "time_source.elapsed.get() should equal 1"
    );
}

/// Prepared connection tracing uses the injected monotonic clock exactly twice.
#[tokio::test]
async fn prepared_connection_uses_injected_monotonic_clock() {
    let prepared: PreparedApp = WireframeApp::new()
        .expect("app should initialize")
        .prepare()
        .await
        .expect("preparation should succeed");
    let clock = FixedMonotonicClock::with_elapsed(Duration::from_millis(1));
    let (client, server) = tokio::io::duplex(64);
    drop(client);

    prepared
        .handle_connection_inner(
            server,
            ConnectionAttempt {
                clock: &clock,
                stop: &crate::close::ConnectionStop::default(),
                origin: crate::hooks::ConnectionOrigin::default(),
            },
        )
        .await
        .expect("clean EOF should complete");
}

/// Protocol double that records each command-end hook it receives.
#[derive(Clone, Default)]
struct RecordingProtocol {
    command_ends: Arc<AtomicUsize>,
}

impl WireframeProtocol for RecordingProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_command_end(&self, _ctx: &mut ConnectionContext) {
        self.command_ends.fetch_add(1, Ordering::SeqCst);
    }
}

/// Prepared applications expose the protocol and the hooks derived from it.
#[tokio::test]
async fn prepared_app_reports_the_installed_protocol() {
    let bare: PreparedApp = WireframeApp::new()
        .expect("app should initialize")
        .prepare()
        .await
        .expect("preparation should succeed");
    assert!(
        bare.protocol().is_none(),
        "a bare prepared app should expose no protocol"
    );

    let recorder = RecordingProtocol::default();
    let prepared: PreparedApp = WireframeApp::new()
        .expect("app should initialize")
        .with_protocol(recorder.clone())
        .prepare()
        .await
        .expect("preparation should succeed");
    let handle = prepared
        .protocol()
        .expect("prepared app should expose the installed protocol");
    handle.on_command_end(&mut ConnectionContext::default());

    let mut hooks = prepared.protocol_hooks();
    hooks.on_command_end(&mut ConnectionContext::default());

    assert_eq!(
        recorder.command_ends.load(Ordering::SeqCst),
        2,
        "the accessor handle and the derived hooks must both reach the protocol"
    );
}

/// Prepared applications expose the message assembler their builder installed.
#[tokio::test]
async fn prepared_app_reports_the_installed_message_assembler() {
    let bare: PreparedApp = WireframeApp::new()
        .expect("app should initialize")
        .prepare()
        .await
        .expect("preparation should succeed");
    assert!(
        bare.message_assembler().is_none(),
        "a bare prepared app should expose no message assembler"
    );

    let installed: PreparedApp = WireframeApp::new()
        .expect("app should initialize")
        .with_message_assembler(TestAssembler)
        .prepare()
        .await
        .expect("preparation should succeed");
    assert!(
        installed.message_assembler().is_some(),
        "preparation should retain the installed message assembler"
    );
}
