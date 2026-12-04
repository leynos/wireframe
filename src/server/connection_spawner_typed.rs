//! Typed preamble reads and best-effort rejection replies for a connection task.
//!
//! This path complements the legacy flow in [`super`]: it reads through the
//! paired strategy, records a fixed rejection metric, then invokes that
//! rejection's handler once. The existing connection lifecycle replays leftover
//! bytes on success and races reads and replies against shutdown cancellation.

use std::{future::Future, net::SocketAddr};

use tokio::{net::TcpStream, time::timeout};
use tokio_util::sync::CancellationToken;

use super::unless_stopping;
use crate::{
    metrics::{DecodeRejectionPath, inc_decode_rejection, inc_preamble_rejection},
    preamble::Preamble,
    server::{
        preamble_strategy::{RejectionAction, RejectionCategory},
        runtime::PreambleHooks,
    },
};

/// Read through the paired strategy or report its owned typed failure.
pub(super) async fn read_handshake<T: Preamble>(
    stream: &mut TcpStream,
    hooks: &PreambleHooks<T>,
    shutdown: &CancellationToken,
    peer_addr: Option<SocketAddr>,
) -> Option<(T, Vec<u8>)> {
    let strategy = hooks.strategy.as_ref()?;
    let read = async {
        let Some(limit) = hooks.timeout else {
            return strategy.read(stream).await;
        };
        timeout(limit, strategy.read(stream))
            .await
            .unwrap_or_else(|_| Err(strategy.timed_out()))
    };
    match unless_stopping(shutdown, read).await? {
        Ok(result) => Some(result),
        Err(rejection) => {
            let report = run_failure(rejection.as_ref(), stream, peer_addr);
            unless_stopping(shutdown, report).await;
            None
        }
    }
}

/// Record the observed failure before returning its best-effort callback future.
///
/// Recording happens before the shutdown race, so cancelling a reply cannot
/// discard metrics for a rejection the reader already reported.
pub(super) fn run_failure<'a>(
    rejection: &'a dyn RejectionAction,
    stream: &'a mut TcpStream,
    peer_addr: Option<SocketAddr>,
) -> impl Future<Output = ()> + Send + 'a {
    let category = rejection.category();
    match category {
        RejectionCategory::Semantic(reason) => inc_preamble_rejection(reason),
        RejectionCategory::Decode(reason) => {
            inc_decode_rejection(DecodeRejectionPath::Preamble, reason);
        }
    }
    tracing::warn!(
        operation = "preamble_decode",
        rejection_category = category.as_str(),
        ?peer_addr,
        error = ?rejection,
        "preamble rejected"
    );
    async move {
        if let Err(error) = rejection.handle(stream).await {
            tracing::error!(?error, ?peer_addr, "preamble rejection handler error");
        }
    }
}
