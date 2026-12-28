//! Metrics for requested connection closes and how those connections ended.
//!
//! A connection can be closed by its handle, by identifier, by a handler's
//! reply, or by a server drain. None of those requests is an error, so the
//! counters here are the aggregate signal an operator has for close traffic,
//! how often a requested close had to preempt work, and whether the accepted
//! output was flushed or abandoned.
//!
//! Every counter uses a fixed vocabulary of labels, so identifiers and peer
//! addresses cannot create new series.

#[cfg(feature = "metrics")]
use metrics::counter;

use crate::close::{CloseError, CloseRequest};

/// Name of the counter tracking close requests.
///
/// The `mode` label is `"graceful"`, `"immediate"`, or `"drain"` for a server
/// drain. A request is counted once where it is recorded, not once per waiter:
/// a repeat against a connection that is already closing is a no-op and is not
/// counted. A server drain counts once under `"drain"`, and each connection
/// that forwards it records its own `"graceful"` request.
///
/// ```plaintext
/// # HELP wireframe_close_requests_total Connection closes requested.
/// # TYPE wireframe_close_requests_total counter
/// wireframe_close_requests_total{mode="graceful"} 3
/// wireframe_close_requests_total{mode="immediate"} 1
/// wireframe_close_requests_total{mode="drain"} 2
/// ```
pub const CLOSE_REQUESTS: &str = "wireframe_close_requests_total";

/// Name of the counter tracking how requested closes ended.
///
/// The `outcome` label is `"flushed"` when every accepted frame was written,
/// `"abandoned"` when the connection ended without that evidence,
/// `"already_closed"` for a request against an ended connection, and
/// `"unattached"` for a request against queues no connection observes.
/// Connections that end without a close request are not counted.
///
/// ```plaintext
/// # HELP wireframe_close_outcomes_total Outcomes of requested connection closes.
/// # TYPE wireframe_close_outcomes_total counter
/// wireframe_close_outcomes_total{outcome="flushed"} 4
/// wireframe_close_outcomes_total{outcome="abandoned"} 1
/// ```
pub const CLOSE_OUTCOMES: &str = "wireframe_close_outcomes_total";

/// Name of the counter tracking work preempted by a close.
///
/// The `cause` label is `"close_request"` when a close control preempted the
/// connection's setup or its loop, `"server_drain"` when a forwarded drain
/// expired, or `"server_shutdown"` when worker cancellation interrupted setup.
/// The stage that was preempted is named in the log record,
/// not in a label, so the series stay bounded.
///
/// ```plaintext
/// # HELP wireframe_close_preemptions_total Connection work preempted by a close.
/// # TYPE wireframe_close_preemptions_total counter
/// wireframe_close_preemptions_total{cause="close_request"} 2
/// ```
pub const CLOSE_PREEMPTIONS: &str = "wireframe_close_preemptions_total";

/// How a close was requested.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CloseRequestKind {
    /// A graceful close with a deadline.
    Graceful,
    /// An immediate close.
    Immediate,
    /// A server-wide drain forwarded to each connection.
    #[cfg(not(loom))]
    Drain,
}

impl CloseRequestKind {
    /// Return the stable `mode` label for this request.
    #[cfg(feature = "metrics")]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Graceful => "graceful",
            Self::Immediate => "immediate",
            #[cfg(not(loom))]
            Self::Drain => "drain",
        }
    }
}

/// How a requested close ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CloseOutcomeKind {
    /// Every accepted frame reached the transport.
    Flushed,
    /// The connection ended without a completed flush.
    Abandoned,
    /// The request met an already closed connection.
    AlreadyClosed,
    /// The request met queues no connection observes.
    Unattached,
}

impl CloseOutcomeKind {
    /// Return the stable `outcome` label.
    #[cfg(feature = "metrics")]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Flushed => "flushed",
            Self::Abandoned => "abandoned",
            Self::AlreadyClosed => "already_closed",
            Self::Unattached => "unattached",
        }
    }
}

/// Cause of a close preemption.
///
/// The cause names why the work stopped, not which stage stopped: a close can
/// preempt a pending connection setup or the framed loop, and the log record
/// names the stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClosePreemptionCause {
    /// A close control recorded a close or its deadline passed.
    CloseRequest,
    /// A forwarded server drain reached its deadline.
    ServerDrain,
    /// Worker cancellation interrupted setup before it produced state.
    ServerShutdown,
}

impl ClosePreemptionCause {
    /// Return the stable `cause` label.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::CloseRequest => "close_request",
            Self::ServerDrain => "server_drain",
            Self::ServerShutdown => "server_shutdown",
        }
    }
}

/// Record one close request.
#[cfg(feature = "metrics")]
pub(crate) fn inc_close_request(kind: CloseRequestKind) {
    counter!(CLOSE_REQUESTS, "mode" => kind.as_str()).increment(1);
}

/// Record one close request.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(not(feature = "metrics"))]
pub(crate) const fn inc_close_request(_kind: CloseRequestKind) {}

/// Record one requested close's outcome.
#[cfg(feature = "metrics")]
pub(crate) fn inc_close_outcome(outcome: CloseOutcomeKind) {
    counter!(CLOSE_OUTCOMES, "outcome" => outcome.as_str()).increment(1);
}

/// Record one requested close's outcome.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(not(feature = "metrics"))]
pub(crate) const fn inc_close_outcome(_outcome: CloseOutcomeKind) {}

/// Record one close preemption.
#[cfg(feature = "metrics")]
pub(crate) fn inc_close_preemption(cause: ClosePreemptionCause) {
    counter!(CLOSE_PREEMPTIONS, "cause" => cause.as_str()).increment(1);
}

/// Record one close preemption.
///
/// This function is a no-op when the `metrics` feature is disabled.
#[cfg(not(feature = "metrics"))]
pub(crate) const fn inc_close_preemption(_cause: ClosePreemptionCause) {}

/// Record the counter effect of one close-request attempt.
///
/// The control records the transition; the boundary that asked for it records
/// the counters, so a query or a wait never moves a metric.
pub(crate) fn record_request_result(
    kind: CloseRequestKind,
    result: Result<CloseRequest, CloseError>,
) {
    match result {
        Ok(CloseRequest::Accepted) => inc_close_request(kind),
        Ok(CloseRequest::AlreadyClosed) => inc_close_outcome(CloseOutcomeKind::AlreadyClosed),
        Ok(CloseRequest::AlreadyClosing) => {}
        Err(CloseError::Unattached) => inc_close_outcome(CloseOutcomeKind::Unattached),
    }
}

/// Record an optional request result, as the reply-close path produces.
pub(crate) fn record_optional_request_result(
    kind: CloseRequestKind,
    result: Result<Option<CloseRequest>, CloseError>,
) {
    match result {
        Ok(Some(request)) => record_request_result(kind, Ok(request)),
        Err(error) => record_request_result(kind, Err(error)),
        Ok(None) => {}
    }
}
