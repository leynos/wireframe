//! A close pre-empts a stalled push write at its own bound.
//!
//! The pushed frame is larger than the transport capacity, so the write
//! blocks. Both close modes must pre-empt the connection loop and abandon the
//! write before the write's own idle grace: an immediate close at once, and a
//! graceful close when its deadline expires.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use tokio::time::Instant;

use super::watch_support::{App, STEP_WAIT, ensure, spawn_connection_buffering};
use crate::{
    app::WireframeApp,
    close::{CloseMode, CloseOutcome},
    connection::PEER_CLOSED_RESPONSE_GRACE,
    session::SessionRegistry,
    testkit::{TestError, TestResult},
};

/// Transport capacity small enough that a push write must block.
const DRAIN_CAPACITY: usize = 256;
/// Push frame larger than the transport capacity, so its write stalls.
const BLOCKING_PUSH: usize = 1024;

/// Build a minimal application that publishes its connection to `registry`.
fn scenario_app(registry: &Arc<SessionRegistry<Bytes>>) -> TestResult<App> {
    WireframeApp::new()
        .map(|app| app.with_session_registry(Arc::clone(registry)))
        .map_err(|error| TestError::Msg(format!("build the application: {error}")))
}

/// A close pre-empts a stalled push write before the write's idle grace.
///
/// The immediate close must end the write at once, and the graceful close when
/// its deadline expires; either way the close reports `Abandoned` because the
/// frame never completed, and it must happen before the write's idle grace.
#[rstest::rstest]
#[case::immediate(CloseMode::Immediate, Duration::ZERO)]
#[case::graceful(
    CloseMode::graceful(Duration::from_millis(20)),
    Duration::from_millis(20)
)]
#[tokio::test(start_paused = true)]
async fn a_close_pre_empts_a_stalled_push_write(
    #[case] mode: CloseMode,
    #[case] least: Duration,
) -> TestResult {
    let registry = Arc::new(SessionRegistry::<Bytes>::new());
    let app = scenario_app(&registry)?;
    let scenario = spawn_connection_buffering(app, DRAIN_CAPACITY).await?;
    scenario
        .run_within(STEP_WAIT, async |_client| {
            // Let the connection task register its handle before the push is
            // queued.
            tokio::time::sleep(Duration::from_millis(1)).await;
            let handle = registry
                .active_handles()
                .into_iter()
                .next()
                .map(|(_, handle)| handle)
                .ok_or_else(|| TestError::Msg("the connection should be registered".to_owned()))?;
            handle
                .push_high_priority(Bytes::from(vec![b'p'; BLOCKING_PUSH]))
                .await
                .map_err(|error| {
                    TestError::Msg(format!("the push should be accepted: {error:?}"))
                })?;
            // Let the loop enter the push write and stall on the small
            // transport.
            tokio::time::sleep(Duration::from_millis(10)).await;
            let closed_at = Instant::now();
            let outcome = handle
                .close(mode)
                .await
                .map_err(|error| TestError::Msg(format!("the close was refused: {error}")))?;
            let waited = closed_at.elapsed();

            ensure(
                outcome == CloseOutcome::Abandoned,
                format!("a stalled write must abandon the close: {outcome:?}"),
            )?;
            ensure(
                waited >= least,
                format!("the close's own bound must end the write; waited {waited:?}"),
            )?;
            ensure(
                waited < PEER_CLOSED_RESPONSE_GRACE,
                format!(
                    "the close must pre-empt the write before its idle grace; waited {waited:?}"
                ),
            )
        })
        .await?;
    Ok(())
}
