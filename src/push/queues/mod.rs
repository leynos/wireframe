//! Queue management used by [`PushHandle`] and [`PushQueues`].
//!
//! Provides the core implementation for prioritized queues delivering frames
//! to a connection. Background tasks can send messages without blocking the
//! request/response cycle. Frames maintain FIFO order within each priority
//! level. An optional rate limiter caps throughput at [`MAX_PUSH_RATE`] pushes
//! per second.

use std::time::Duration;

use leaky_bucket::RateLimiter;
use static_assertions::const_assert;
use tokio::sync::{Semaphore, mpsc};

use crate::close::CloseControl;

mod builder;
mod dlq;
mod dlq_tally;
mod errors;
mod frame_limit;
mod handle;
#[cfg(loom)]
mod probe;
pub(crate) mod seal;
mod setup_hold;
mod sync;
mod waits;

pub use builder::PushQueuesBuilder;
use dlq::DeadLetterState;
pub use errors::{PushConfigError, PushError};
pub use handle::PushHandle;
pub(crate) use handle::PushHandleInner;
use sync::Arc;
pub use waits::PushWaitCounters;
pub(crate) use waits::PushWaitCounts;

/// Messages can be sent through a [`PushHandle`].
///
/// The trait is intentionally empty: any type that is `Send` and `'static`
/// is considered a valid frame for pushing to a connection.
pub trait FrameLike: Send + 'static {}

impl<T> FrameLike for T where T: Send + 'static {}

pub(crate) use frame_limit::{FrameLimit, FrameLimits};

// Default maximum pushes per second when no custom rate is specified.
// This is an internal implementation detail and may change.
/// Default throughput cap applied when callers do not choose a rate.
const DEFAULT_PUSH_RATE: usize = 100;
/// Highest supported rate for [`PushQueuesBuilder::rate`].
pub const MAX_PUSH_RATE: usize = 10_000;

// Compile-time guard: DEFAULT_PUSH_RATE must not exceed MAX_PUSH_RATE.
const_assert!(DEFAULT_PUSH_RATE <= MAX_PUSH_RATE);

/// Priority level for outbound messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushPriority {
    /// Time-sensitive frames processed ahead of low-priority traffic.
    High,
    /// Best-effort frames that yield to high-priority work when present.
    Low,
}

/// Behaviour when a push queue is full.
///
/// The policy applies only to the non-blocking
/// [`PushHandle::try_push`](crate::push::PushHandle::try_push), and only when
/// its lane is full. The awaited push helpers wait for capacity instead. A
/// rate-limit refusal is not a full lane and never applies a drop policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushPolicy {
    /// Return [`PushError::QueueFull`](crate::push::PushError::QueueFull) to
    /// the caller.
    ReturnErrorIfFull,
    /// Drop the frame.
    ///
    /// A configured dead-letter queue is offered the frame first. The handoff
    /// is non-blocking, so a full or closed queue loses the frame; the loss is
    /// counted in `wireframe_push_drops_total`.
    DropIfFull,
    /// Drop the frame after logging a warning.
    ///
    /// The dead-letter handoff behaves as for [`PushPolicy::DropIfFull`].
    WarnAndDropIfFull,
}

/// Receiver ends of the push queues stored by the connection actor.
pub struct PushQueues<F> {
    /// Urgent receiver owned by the connection actor.
    pub(crate) high_priority_rx: mpsc::Receiver<F>,
    /// Best-effort receiver owned by the connection actor.
    pub(crate) low_priority_rx: mpsc::Receiver<F>,
    /// Gate serializing a producer's final enqueue with the drain's seal.
    pub(crate) seal: Arc<seal::SealGate>,
}

/// Configuration for building [`PushQueues`].
///
/// Bundles capacities, optional rate limiting and dead-letter queue settings,
/// plus logging cadence for dropped frames.
#[derive(Debug, Clone)]
pub struct PushQueueConfig<F> {
    /// Capacity bounding urgent queue memory.
    pub high_capacity: usize,
    /// Capacity bounding best-effort queue memory.
    pub low_capacity: usize,
    /// Optional aggregate producer rate limit.
    pub rate: Option<usize>,
    /// Optional destination for frames discarded on overflow.
    pub dlq: Option<mpsc::Sender<F>>,
    /// Number of discarded frames between diagnostics.
    pub dlq_log_every_n: usize,
    /// Minimum elapsed time between diagnostics.
    pub dlq_log_interval: Duration,
}

impl<F> PushQueueConfig<F> {
    /// Create a new configuration with default dead-letter queue logging
    /// cadence.
    #[must_use]
    pub const fn new(
        high_capacity: usize,
        low_capacity: usize,
        rate: Option<usize>,
        dlq: Option<mpsc::Sender<F>>,
    ) -> Self {
        Self {
            high_capacity,
            low_capacity,
            rate,
            dlq,
            // Log every DLQ drop by default so tests and development
            // environments observe issues immediately. Production users can
            // override via the builder to reduce verbosity.
            dlq_log_every_n: 1,
            dlq_log_interval: Duration::from_secs(10),
        }
    }
}

impl<F: FrameLike> PushQueues<F> {
    /// Start building a new set of push queues.
    // Equivalent mutant: `from(Default::default())` reduces to the same value
    // via the blanket `From<T> for T` identity, so it is indistinguishable.
    #[cfg_attr(test, mutants::skip)]
    #[must_use]
    pub fn builder() -> PushQueuesBuilder<F> { PushQueuesBuilder::default() }

    /// Returns the invalid rate if it is zero or exceeds the maximum.
    const fn invalid_rate(rate: Option<usize>) -> Option<usize> {
        match rate {
            Some(r) if r == 0 || r > MAX_PUSH_RATE => Some(r),
            _ => None,
        }
    }

    /// Returns the capacity pair if either bound cannot back a queue.
    ///
    /// A Tokio channel is backed by a semaphore, so a capacity above
    /// [`Semaphore::MAX_PERMITS`] panics inside `mpsc::channel` instead of
    /// failing the build. Checking both bounds here keeps a configuration
    /// mistake at the configuration boundary rather than turning it into a
    /// panic in every connection that clones the template.
    const fn invalid_capacity(high: usize, low: usize) -> Option<(usize, usize)> {
        if Self::is_backable_capacity(high) && Self::is_backable_capacity(low) {
            None
        } else {
            Some((high, low))
        }
    }

    /// Whether `capacity` is within the range a Tokio channel accepts.
    ///
    /// Zero cannot form a queue, and a capacity above
    /// [`Semaphore::MAX_PERMITS`] panics in `mpsc::channel` because the channel
    /// is a semaphore underneath.
    const fn is_backable_capacity(capacity: usize) -> bool {
        capacity > 0 && capacity <= Semaphore::MAX_PERMITS
    }

    /// Validate configuration, allocate channels, and pair them with a handle.
    pub(super) fn build_with_config(
        config: PushQueueConfig<F>,
        frame_limits: FrameLimits<F>,
    ) -> Result<(Self, PushHandle<F>), PushConfigError> {
        let PushQueueConfig {
            high_capacity,
            low_capacity,
            rate,
            dlq,
            dlq_log_every_n,
            dlq_log_interval,
        } = config;
        if let Some(invalid) = Self::invalid_rate(rate) {
            // Reject unsupported rates early to avoid building queues that cannot
            // be used. The bounds prevent runaway resource consumption.
            return Err(PushConfigError::InvalidRate(invalid));
        }
        if let Some((high, low)) = Self::invalid_capacity(high_capacity, low_capacity) {
            return Err(PushConfigError::InvalidCapacity { high, low });
        }
        let (high_tx, high_rx) = mpsc::channel(high_capacity);
        let (low_tx, low_rx) = mpsc::channel(low_capacity);
        let limiter = rate.map(|r| {
            RateLimiter::builder()
                .initial(r)
                .refill(r)
                .interval(Duration::from_secs(1))
                .max(r)
                .build()
        });
        let seal = seal::new_gate();
        let inner = PushHandleInner {
            high_prio_tx: high_tx,
            low_prio_tx: low_tx,
            limiter,
            seal: Arc::clone(&seal),
            dead_letter: DeadLetterState::new(dlq, dlq_log_every_n, dlq_log_interval),
            waits: PushWaitCounts::default(),
            frame_limits,
            close: Arc::new(CloseControl::new()),
            setup_hold: setup_hold::SetupHold::released(),
            #[cfg(test)]
            test_hook: std::sync::Mutex::new(None),
        };
        Ok((
            Self {
                high_priority_rx: high_rx,
                low_priority_rx: low_rx,
                seal,
            },
            PushHandle::from_arc(Arc::new(inner)),
        ))
    }

    /// Build queues via the public builder API.
    ///
    /// Deprecated constructors share the same configuration pattern; this
    /// helper encapsulates it to keep their implementations concise.
    fn build_via_builder(
        high_capacity: usize,
        low_capacity: usize,
        rate: Option<usize>,
        dlq: Option<mpsc::Sender<F>>,
    ) -> Result<(Self, PushHandle<F>), PushConfigError> {
        Self::builder()
            .high_capacity(high_capacity)
            .low_capacity(low_capacity)
            .rate(rate)
            .dlq(dlq)
            .build()
    }

    /// Create a new set of queues with the specified bounds for each priority
    /// and return them along with a [`PushHandle`] for producers.
    ///
    /// # Errors
    ///
    /// Returns [`PushConfigError::InvalidCapacity`] if either queue capacity is
    /// zero or exceeds [`Semaphore::MAX_PERMITS`], or
    /// [`PushConfigError::InvalidRate`] if the default rate is invalid.
    #[deprecated(since = "0.1.0", note = "Use `PushQueues::builder` instead")]
    pub fn bounded(
        high_capacity: usize,
        low_capacity: usize,
    ) -> Result<(Self, PushHandle<F>), PushConfigError> {
        Self::build_via_builder(high_capacity, low_capacity, Some(DEFAULT_PUSH_RATE), None)
    }

    /// Create queues with no rate limiting.
    ///
    /// # Errors
    ///
    /// Returns [`PushConfigError::InvalidCapacity`] if either queue capacity is
    /// zero or exceeds [`Semaphore::MAX_PERMITS`].
    #[deprecated(since = "0.1.0", note = "Use `PushQueues::builder` instead")]
    pub fn bounded_no_rate_limit(
        high_capacity: usize,
        low_capacity: usize,
    ) -> Result<(Self, PushHandle<F>), PushConfigError> {
        Self::build_via_builder(high_capacity, low_capacity, None, None)
    }

    /// Create queues with a custom rate limit in pushes per second.
    ///
    /// # Errors
    ///
    /// Returns [`PushConfigError::InvalidRate`] if `rate` is zero or greater
    /// than [`MAX_PUSH_RATE`] and [`PushConfigError::InvalidCapacity`] if either
    /// queue capacity is zero or exceeds [`Semaphore::MAX_PERMITS`].
    #[deprecated(since = "0.1.0", note = "Use `PushQueues::builder` instead")]
    pub fn bounded_with_rate(
        high_capacity: usize,
        low_capacity: usize,
        rate: Option<usize>,
    ) -> Result<(Self, PushHandle<F>), PushConfigError> {
        Self::build_via_builder(high_capacity, low_capacity, rate, None)
    }

    /// Create queues with a custom rate limit and optional dead letter queue.
    ///
    /// # Errors
    ///
    /// Returns [`PushConfigError::InvalidRate`] if `rate` is zero or greater
    /// than [`MAX_PUSH_RATE`] and [`PushConfigError::InvalidCapacity`] if either
    /// queue capacity is zero or exceeds [`Semaphore::MAX_PERMITS`].
    #[deprecated(since = "0.1.0", note = "Use `PushQueues::builder` instead")]
    pub fn bounded_with_rate_dlq(
        high_capacity: usize,
        low_capacity: usize,
        rate: Option<usize>,
        dlq: Option<mpsc::Sender<F>>,
    ) -> Result<(Self, PushHandle<F>), PushConfigError> {
        Self::build_with_config(
            PushQueueConfig::new(high_capacity, low_capacity, rate, dlq),
            FrameLimits::default(),
        )
    }

    /// Receive the next frame, preferring high priority frames when available.
    ///
    /// Returns `None` when both queues are closed and empty.
    ///
    /// # Examples
    ///
    /// Note: this method is biased towards high priority traffic and may starve
    /// low priority frames if producers saturate the high queue.
    ///
    /// ```rust,no_run
    /// use wireframe::push::{PushPriority, PushQueues};
    ///
    /// async fn example() {
    ///     let (mut queues, handle) = PushQueues::<u8>::builder()
    ///         .high_capacity(1)
    ///         .low_capacity(1)
    ///         .build()
    ///         .expect("failed to build PushQueues");
    ///     handle.push_high_priority(2u8).await.expect("push failed");
    ///     let (priority, frame) = queues.recv().await.expect("recv failed");
    ///     assert_eq!(priority, PushPriority::High);
    ///     assert_eq!(frame, 2);
    /// }
    /// ```
    pub async fn recv(&mut self) -> Option<(PushPriority, F)> {
        let mut high_closed = false;
        let mut low_closed = false;
        loop {
            tokio::select! {
                biased;
                res = self.high_priority_rx.recv(), if !high_closed => match res {
                    Some(f) => return Some((PushPriority::High, f)),
                    None => high_closed = true,
                },
                res = self.low_priority_rx.recv(), if !low_closed => match res {
                    Some(f) => return Some((PushPriority::Low, f)),
                    None => low_closed = true,
                },
                else => return None,
            }
        }
    }

    /// Close both receivers to prevent further pushes from being accepted.
    ///
    /// This is primarily used in tests to release resources when no actor is
    /// draining the queues.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use wireframe::push::PushQueues;
    ///
    /// let (mut queues, _handle) = PushQueues::<u8>::builder()
    ///     .high_capacity(1)
    ///     .low_capacity(1)
    ///     .build()
    ///     .expect("failed to build PushQueues");
    /// queues.close();
    /// ```
    pub fn close(&mut self) {
        self.high_priority_rx.close();
        self.low_priority_rx.close();
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
