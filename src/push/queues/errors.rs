//! Error types for push queue operations and configuration.

use thiserror::Error;

use super::MAX_PUSH_RATE;

/// Errors that can occur when pushing a frame.
#[non_exhaustive]
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum PushError {
    /// The queue was at capacity and the push could not wait for room.
    ///
    /// Returned by
    /// [`PushHandle::try_push`](crate::push::PushHandle::try_push) under
    /// `ReturnErrorIfFull`, and by both the awaited and non-blocking push
    /// helpers when the queue is full while a server connection's setup
    /// callback is still running: the connection drains nothing until setup
    /// returns, so the wait could not end and a drop policy has no drain to
    /// relieve. The refused frame is neither queued nor dead-lettered.
    #[error("push queue full")]
    QueueFull,
    /// The receiving end of the queue has been dropped.
    #[error("push queue closed")]
    Closed,
    /// The shared rate limiter had no permit available.
    ///
    /// Returned only by the non-blocking
    /// [`PushHandle::try_push`](crate::push::PushHandle::try_push), which never
    /// waits. It is reported only after the frame's size and the lane's
    /// closure have been checked and queue capacity has been reserved, so a
    /// full lane reports [`PushError::QueueFull`] or applies its drop policy
    /// instead. A closure that races the reservation can still surface as this
    /// error. The refused frame is neither queued nor dead-lettered, and the
    /// awaited push helpers wait for the next refill rather than returning
    /// this error.
    #[error("push rate limit reached")]
    RateLimited,
    /// The frame's payload exceeds the connection codec's frame limit.
    #[error("push frame of {size} bytes exceeds the {max}-byte frame limit")]
    FrameTooLarge {
        /// Encoded payload size of the rejected frame.
        size: usize,
        /// Largest payload the connection codec will encode.
        max: usize,
    },
}

/// Errors returned when creating push queues.
#[non_exhaustive]
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PushConfigError {
    /// The provided rate was zero or exceeded [`crate::push::queues::MAX_PUSH_RATE`].
    #[error("invalid rate {0}; must be between 1 and {max}", max = MAX_PUSH_RATE)]
    InvalidRate(usize),
    /// The provided capacities were zero or exceeded the channel limit.
    #[error(
        "invalid capacities; high={high}, low={low}; each must be between 1 and {max}",
        max = tokio::sync::Semaphore::MAX_PERMITS
    )]
    InvalidCapacity {
        /// Capacity configured for the high-priority queue.
        high: usize,
        /// Capacity configured for the low-priority queue.
        low: usize,
    },
}
