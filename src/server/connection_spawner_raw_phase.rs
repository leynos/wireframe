//! Raw-phase runner dispatch for handed-over connections.
//!
//! `run_raw_phase` races the application's runner against the server stop
//! token, catches a panic, and awaits the hand-off's separate teardown before
//! re-raising the panic. It is called from the tracked connection task in
//! `connection_spawner.rs`, so the connection stays counted until the teardown
//! ends.

use std::panic::{AssertUnwindSafe, resume_unwind};

use futures::FutureExt;
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use super::unless_stopping;
use crate::server::RawConnectionHandoff;

/// Run an application-owned raw phase under the connection's stop token.
///
/// The runner owns the stream and is raced against the stop token, so a
/// shutdown drops the future and the stream together. The separate teardown is
/// awaited after either outcome, and only then does the guard in
/// `process_stream` drop, so `drained()` includes the teardown and the
/// active-connection gauge stays raised while it runs. A runner panic is
/// caught, the teardown is awaited, and the panic is re-raised so the existing
/// task supervision counts it once.
pub(super) async fn run_raw_phase(
    handoff: RawConnectionHandoff,
    stream: TcpStream,
    leftover: Vec<u8>,
    shutdown: &CancellationToken,
) {
    let (runner, teardown) = handoff.into_parts();
    let runner_future = async move { runner(stream, leftover).await };
    let completed = unless_stopping(shutdown, AssertUnwindSafe(runner_future).catch_unwind()).await;
    // The runner and its stream are dropped before teardown observes the
    // connection, so teardown may wait for the peer to see the close.
    teardown().await;
    let outcome = match &completed {
        Some(Ok(())) => "completed",
        Some(Err(_)) => "panicked",
        None => "cancelled",
    };
    debug!(outcome, "raw_phase.finished");
    if let Some(Err(payload)) = completed {
        resume_unwind(payload);
    }
}
