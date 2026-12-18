//! Failure reporting for a legacy preamble decode.
//!
//! The legacy bincode path records a bounded decode rejection and then invokes
//! the failure callback, if one is registered. Keeping this beside the shared
//! spawner keeps its read and success paths within the module-size budget while
//! preserving the diagnostics operators rely on.

use std::net::SocketAddr;

use log::error;
use tokio::net::TcpStream;

use crate::server::PreambleFailure;

/// Record bounded preamble decode rejection metrics and diagnostics.
pub(super) fn record_preamble_rejection(
    err: &bincode::error::DecodeError,
    peer_addr: Option<SocketAddr>,
) {
    let reason = if matches!(
        err,
        bincode::error::DecodeError::LimitExceeded
            | bincode::error::DecodeError::Other(crate::preamble::PREAMBLE_TOO_LONG_ERROR)
    ) {
        crate::metrics::DecodeRejectionReason::LimitExceeded
    } else {
        crate::metrics::DecodeRejectionReason::DecodeError
    };
    crate::metrics::inc_decode_rejection(crate::metrics::DecodeRejectionPath::Preamble, reason);
    tracing::warn!(
        operation = "preamble_decode",
        rejection_category = reason.as_str(),
        ?peer_addr,
        error = ?err,
        "preamble rejected"
    );
}

/// Invoke the failure callback and preserve diagnostics for rejected peers.
pub(super) async fn run_preamble_failure(
    handler: Option<&PreambleFailure>,
    err: bincode::error::DecodeError,
    stream: &mut TcpStream,
    peer_addr: Option<SocketAddr>,
) {
    record_preamble_rejection(&err, peer_addr);

    if let Some(failure_handler) = handler {
        if let Err(e) = failure_handler(&err, stream).await {
            error!(
                "preamble failure handler error: error={e}, error_debug={e:?}, \
                 peer_addr={peer_addr:?}"
            );
        }
    } else {
        error!(
            "preamble decode failed and no failure handler set: error={err:?}, \
             peer_addr={peer_addr:?}"
        );
    }
}
