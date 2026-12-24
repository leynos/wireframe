//! Write-half shutdown for the native driver.
//!
//! A graceful close or a clean exit flushes and shuts down the write half
//! within the configured close grace; an immediate close leaves the transport
//! to be dropped without writing further.

use std::time::Duration;

use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    time::timeout,
};
use tracing::debug;

use crate::adapter::CloseMode;

/// Flush and shut down the write half, bounded by `grace`.
///
/// Immediate close skips the shutdown entirely.
pub(super) async fn shutdown_write<W>(writer: &mut W, mode: CloseMode, grace: Duration)
where
    W: AsyncWrite + Unpin,
{
    if matches!(mode, CloseMode::Immediate) {
        return;
    }
    let bounded = timeout(grace, async {
        let _flushed = writer.flush().await;
        let _shutdown = writer.shutdown().await;
    })
    .await;
    if bounded.is_err() {
        debug!(
            grace_ms = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX),
            "native write-half shutdown exceeded its close grace"
        );
    }
}
