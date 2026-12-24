//! Typed errors for the native adapter path.
//!
//! The families are kept distinct so an operator can tell malformed peer
//! input from an adapter bug, a contract violation, a driver limit and a
//! transport failure without parsing message text.

use std::{fmt, io};

use thiserror::Error;

/// Which driver limit was reached.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ResourceKind {
    /// The inbound read buffer would exceed its byte cap.
    InboundBytes,
    /// An encoded outbound frame would exceed its byte cap.
    OutboundBytes,
    /// One frame produced more actions than the per-frame action limit.
    Actions,
    /// A dispatch would exceed the pending-operation limit.
    PendingOperations,
    /// The operation ticket ordinal space is exhausted.
    FrameOrdinal,
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InboundBytes => "inbound frame bytes",
            Self::OutboundBytes => "outbound frame bytes",
            Self::Actions => "per-frame actions",
            Self::PendingOperations => "pending operations",
            Self::FrameOrdinal => "operation ticket ordinals",
        })
    }
}

/// Violations of the adapter contract.
///
/// The driver rejects these instead of panicking; they never become peer
/// decode errors.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
#[non_exhaustive]
pub enum AdapterContractError {
    /// The adapter pushed another action after a close action was accepted.
    #[error("action pushed after close")]
    ActionAfterClose,
    /// The adapter completed an operation that was already settled.
    #[error("operation was already settled")]
    DuplicateCompletion,
    /// The adapter referred to an operation that was never issued.
    #[error("operation was never issued in this session")]
    UnknownOperation,
    /// The adapter referred to a ticket from another connection's ledger.
    #[error("operation ticket belongs to another session")]
    ForeignSession,
}

/// Distinct failure classes of one native session.
#[non_exhaustive]
#[derive(Debug, Error)]
pub enum NativeSessionError {
    /// The peer sent bytes the decoder rejected or the stream ended mid-frame.
    #[error("malformed input: {0}")]
    Malformed(#[source] Box<dyn std::error::Error + Send + Sync>),

    /// The adapter or its encoder failed.
    #[error("adapter failure: {0}")]
    Adapter(#[source] Box<dyn std::error::Error + Send + Sync>),

    /// The adapter violated the contract.
    #[error("adapter contract violation: {0}")]
    Contract(#[from] AdapterContractError),

    /// A driver limit was reached.
    #[error("resource exhausted: {kind}")]
    ResourceExhausted {
        /// Which limit was reached.
        kind: ResourceKind,
    },

    /// The transport read or write failed.
    #[error("transport failure: {0}")]
    Transport(#[source] io::Error),
}

impl NativeSessionError {
    /// Wrap a malformed-input source.
    pub(crate) fn malformed(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Malformed(Box::new(error))
    }

    /// Wrap an adapter-failure source.
    pub(crate) fn adapter(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Adapter(Box::new(error))
    }
}

/// Configuration errors raised while building a [`NativeApp`](super::NativeApp).
#[derive(Clone, Debug, Eq, PartialEq, Error)]
#[non_exhaustive]
pub enum NativeConfigError {
    /// The pending-operation limit exceeds the supported capacity.
    #[error("pending operation limit {limit} exceeds the supported maximum {maximum}")]
    PendingLimitTooLarge {
        /// Configured pending-operation limit.
        limit: usize,
        /// Largest supported pending-operation limit.
        maximum: usize,
    },
}
