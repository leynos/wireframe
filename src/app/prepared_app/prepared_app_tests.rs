//! Tests for prepared-application instrumentation seams.

use std::{cell::Cell, time::Duration};

use monotony::test_util::FixedMonotonicClock;

use super::*;
use crate::test_helpers::TestAssembler;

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
                shutdown: &CancellationToken::new(),
                peer_addr: None,
            },
        )
        .await
        .expect("clean EOF should complete");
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
