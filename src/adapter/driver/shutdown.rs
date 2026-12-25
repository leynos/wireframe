//! Write-half shutdown for the native driver.
//!
//! A graceful close or a clean exit flushes and shuts down the write half
//! within the configured close grace; an immediate close leaves the transport
//! to be dropped without writing further. A flush or shutdown failure and a
//! close grace that expires before shutdown finishes are degraded close paths:
//! each emits a warning, and an expiry also increments the close-grace counter
//! so a stuck or broken peer close is visible without parsing error text.

use std::{io, time::Duration};

use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    time::timeout,
};
use tracing::warn;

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
        if let Err(error) = writer.flush().await {
            warn_shutdown_failure("flush", &error);
        }
        if let Err(error) = writer.shutdown().await {
            warn_shutdown_failure("shutdown", &error);
        }
    })
    .await;
    if bounded.is_err() {
        crate::metrics::inc_native_close_grace_expiry();
        warn!(
            stage = "native_shutdown",
            grace_ms = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX),
            "native write-half shutdown exceeded its close grace"
        );
    }
}

/// Warn that `operation` failed with `error`, naming only its bounded kind.
///
/// The error text is omitted because a transport error can carry
/// peer-influenced bytes; the `io::ErrorKind` variant is a fixed vocabulary.
fn warn_shutdown_failure(operation: &'static str, error: &io::Error) {
    warn!(
        stage = "native_shutdown",
        operation,
        error_kind = ?error.kind(),
        "native write-half shutdown failed"
    );
}
