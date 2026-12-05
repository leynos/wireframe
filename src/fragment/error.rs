//! Error and status types emitted by the fragmentation layer.
//!
//! These enums keep both the outbound and inbound logic decoupled from
//! specific protocols while still surfacing precise diagnostics for
//! behavioural tests.

use std::num::NonZeroUsize;

use bincode::error::EncodeError;
use thiserror::Error;

use super::{FragmentIndex, MessageId};

/// Result of feeding a fragment into a [`FragmentSeries`](crate::fragment::FragmentSeries).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentStatus {
    /// The logical message still expects more fragments.
    Incomplete,
    /// The fragment duplicated data that was already accepted and was ignored.
    Duplicate,
    /// The fragment completed the logical message.
    Complete,
}

/// Errors produced by [`FragmentSeries`](crate::fragment::FragmentSeries).
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum FragmentError {
    /// The fragment belongs to a different message.
    #[error("fragment message mismatch: expected {expected}, found {found}")]
    MessageMismatch {
        /// Message identifier currently being assembled.
        expected: MessageId,
        /// Identifier carried by the incoming fragment.
        found: MessageId,
    },
    /// A fragment arrived out of order.
    #[error("fragment index mismatch: expected {expected}, found {found}")]
    IndexMismatch {
        /// Index the series expected next.
        expected: FragmentIndex,
        /// Index carried by the fragment that was received.
        found: FragmentIndex,
    },
    /// The series already consumed a last fragment.
    #[error("fragment series already complete")]
    SeriesComplete,
    /// The fragment index overflowed `u32::MAX`.
    #[error("fragment index overflow after {last}")]
    IndexOverflow {
        /// Last valid index observed before overflow occurred.
        last: FragmentIndex,
    },
}

/// Errors produced while fragmenting outbound messages.
#[derive(Debug, Error)]
pub enum FragmentationError {
    /// Serialization failed before chunking.
    #[error("failed to encode message: {0}")]
    Encode(#[from] EncodeError),
    /// The fragment index cannot advance because it would overflow `u32`.
    #[error("fragment index overflow after {last}")]
    IndexOverflow {
        /// Final index emitted before the counter would overflow.
        last: FragmentIndex,
    },
    /// Calculated fragment slice exceeded payload bounds.
    #[error("fragment slice out of bounds: offset={offset}, end={end}, total={total}")]
    SliceBounds {
        /// Start offset attempted.
        offset: usize,
        /// Exclusive end offset attempted.
        end: usize,
        /// Total payload length.
        total: usize,
    },
}

/// Errors produced while re-assembling inbound fragments.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum ReassemblyError {
    /// The fragment broke ordering or message tracking guarantees.
    #[error("fragment rejected during reassembly: {0}")]
    Fragment(#[from] FragmentError),
    /// The combined fragment payloads would exceed the configured cap.
    #[error("message {message_id} exceeds reassembly cap: {attempted} bytes > {limit} byte limit")]
    MessageTooLarge {
        /// Identifier for the logical message being assembled.
        message_id: MessageId,
        /// Total size that triggered the guard.
        attempted: usize,
        /// Configured reassembly cap.
        limit: NonZeroUsize,
    },
    /// The connection already retains the configured number of incomplete
    /// messages.
    #[error("too many concurrent partial messages: {attempted} would exceed {limit} message limit")]
    TooManyConcurrentPartials {
        /// Number of partial messages that would be retained after admission.
        attempted: usize,
        /// Configured maximum number of incomplete messages.
        limit: NonZeroUsize,
    },
    /// Retaining the incoming payload would exceed the connection-wide byte cap.
    ///
    /// The count is the logical payload length, not the capacity of the
    /// backing buffer. An aggregate cap breach aborts the connection. When the
    /// `usize` sum is unrepresentable it is reported as [`usize::MAX`], even if
    /// no cap is configured; the limit is then [`NonZeroUsize::MAX`].
    #[error("aggregate fragment buffer exceeds cap: {attempted} bytes > {limit} byte limit")]
    AggregateBufferCapExceeded {
        /// Total buffered bytes that triggered the guard. An unrepresentable
        /// total is reported as [`usize::MAX`].
        attempted: usize,
        /// Configured aggregate buffered-byte cap, or [`NonZeroUsize::MAX`]
        /// when the reassembler is uncapped.
        limit: NonZeroUsize,
    },
}
