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
    /// The process-wide ledger generation space is exhausted.
    SessionGenerations,
}

impl ResourceKind {
    /// Keep each bounded label alongside its human-readable description.
    const fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::InboundBytes => ("inbound_bytes", "inbound frame bytes"),
            Self::OutboundBytes => ("outbound_bytes", "outbound frame bytes"),
            Self::Actions => ("actions", "per-frame actions"),
            Self::PendingOperations => ("pending_operations", "pending operations"),
            Self::FrameOrdinal => ("frame_ordinal", "operation ticket ordinals"),
            Self::SessionGenerations => ("session_generations", "session generations"),
        }
    }

    /// Stable resource name shared by termination metrics and warnings.
    pub(crate) const fn label(self) -> &'static str { self.names().0 }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.names().1) }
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

impl AdapterContractError {
    /// Stable contract name shared by termination metrics and warnings.
    pub(crate) const fn label(&self) -> &'static str {
        match self {
            Self::ActionAfterClose => "action_after_close",
            Self::DuplicateCompletion => "duplicate_completion",
            Self::UnknownOperation => "unknown_operation",
            Self::ForeignSession => "foreign_session",
        }
    }
}

/// Distinct failure classes of one native session.
///
/// The class is the bounded vocabulary shared by the termination counter and
/// the session warning's `error_class` field, so operators can aggregate
/// failures without parsing error text.
///
/// `Debug` is the bounded logging format: it never renders a source error's
/// text, because a decoder, adapter or transport error can carry peer-derived
/// bytes and framework logs use `?error`. `Display` keeps the source chain for
/// callers that choose to render it.
#[non_exhaustive]
#[derive(Error)]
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

    /// Return the bounded failure class shared by metrics and logs.
    pub(crate) const fn class(&self) -> NativeSessionErrorClass {
        match self {
            Self::Malformed(_) => NativeSessionErrorClass::Malformed,
            Self::Adapter(_) => NativeSessionErrorClass::Adapter,
            Self::Contract(_) => NativeSessionErrorClass::Contract,
            Self::ResourceExhausted { .. } => NativeSessionErrorClass::ResourceExhausted,
            Self::Transport(_) => NativeSessionErrorClass::Transport,
        }
    }
}

impl fmt::Debug for NativeSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("NativeSessionError");
        debug.field("class", &self.class().label());
        match self {
            Self::Contract(error) => debug.field("contract", error).finish(),
            Self::ResourceExhausted { kind } => debug.field("kind", kind).finish(),
            Self::Transport(error) => debug.field("kind", &error.kind()).finish(),
            Self::Malformed(_) | Self::Adapter(_) => debug.finish(),
        }
    }
}

/// Bounded failure class of one native session.
///
/// The same fixed labels name the session-termination counter series and the
/// `error_class` field of the termination warning, so neither carries error
/// text, peer addresses or connection identifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NativeSessionErrorClass {
    /// The peer sent bytes the decoder rejected or the stream ended mid-frame.
    Malformed,
    /// The adapter or its encoder failed.
    Adapter,
    /// The adapter violated the contract.
    Contract,
    /// A driver limit or ledger limit was reached.
    ResourceExhausted,
    /// The transport read or write failed.
    Transport,
}

impl NativeSessionErrorClass {
    /// Return the stable label shared by tracing and metrics.
    ///
    /// Read unconditionally so tracing keeps the same vocabulary when the
    /// `metrics` feature is disabled.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::Adapter => "adapter",
            Self::Contract => "contract",
            Self::ResourceExhausted => "resource_exhausted",
            Self::Transport => "transport",
        }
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
