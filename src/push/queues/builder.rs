//! Builder for configuring push queues.

use std::time::Duration;

use tokio::sync::mpsc;

use super::{
    DEFAULT_PUSH_RATE,
    FrameLike,
    FrameLimit,
    FrameLimits,
    PushConfigError,
    PushHandle,
    PushQueueConfig,
    PushQueues,
};

/// Builder for [`PushQueues`].
///
/// Allows configuration of queue capacities, rate limiting and an optional
/// dead-letter queue before constructing [`PushQueues`] and its paired
/// [`PushHandle`]. Defaults mirror the previous constructors: both queues have
/// a capacity of one and pushes are limited to the default push rate per
/// second unless overridden. Construct via [`PushQueues::builder`] or
/// [`Default::default`].
///
/// # Examples
///
/// Build queues with custom capacities, a rate limit and a dead-letter queue:
///
/// ```rust,no_run
/// use tokio::sync::mpsc;
/// use wireframe::push::PushQueues;
///
/// # async fn demo() {
/// let (dlq_tx, _dlq_rx) = mpsc::channel(8);
/// let (_queues, _handle) = PushQueues::<u8>::builder()
///     .high_capacity(8)
///     .low_capacity(8)
///     .rate(Some(100))
///     .dlq(Some(dlq_tx)) // frames are dropped if no DLQ or DLQ is full
///     .build()
///     .expect("failed to build PushQueues");
/// # }
/// ```
///
/// Disable rate limiting with the `unlimited` convenience:
///
/// ```rust,no_run
/// use wireframe::push::PushQueues;
/// let (_queues, _handle) = PushQueues::<u8>::builder()
///     .unlimited()
///     .build()
///     .expect("failed to build PushQueues");
/// # drop((_queues, _handle));
/// ```
///
/// Builders can also be constructed directly:
///
/// ```
/// use wireframe::push::PushQueuesBuilder;
///
/// let (_queues, _handle) = PushQueuesBuilder::<u8>::default()
///     .build()
///     .expect("failed to build PushQueues");
/// # drop((_queues, _handle));
/// ```
#[derive(Debug)]
/// Pending queue and dead-letter settings consumed by `build`.
pub struct PushQueuesBuilder<F> {
    /// Buffer size for urgent frames.
    high_capacity: usize,
    /// Buffer size for best-effort frames.
    low_capacity: usize,
    /// Optional pushes-per-second budget for the built queue pair.
    rate: Option<usize>,
    /// Optional sink receiving frames dropped under a full-queue policy.
    dlq: Option<mpsc::Sender<F>>,
    /// Number of drops between count-based diagnostics.
    dlq_log_every_n: usize,
    /// Minimum interval between drop diagnostics.
    dlq_log_interval: Duration,
    /// Payload-size limits applied before a frame is queued.
    frame_limits: FrameLimits<F>,
}

// Written by hand so a stored builder can seed per-connection queues without
// requiring the frame type to be `Clone`. The dead-letter sender is cloneable
// independently of its payload; every clone shares the same sink.
impl<F> Clone for PushQueuesBuilder<F> {
    fn clone(&self) -> Self {
        Self {
            high_capacity: self.high_capacity,
            low_capacity: self.low_capacity,
            rate: self.rate,
            dlq: self.dlq.clone(),
            dlq_log_every_n: self.dlq_log_every_n,
            dlq_log_interval: self.dlq_log_interval,
            frame_limits: self.frame_limits,
        }
    }
}

impl<F: FrameLike> Default for PushQueuesBuilder<F> {
    fn default() -> Self {
        Self {
            high_capacity: 1,
            low_capacity: 1,
            rate: Some(DEFAULT_PUSH_RATE),
            dlq: None,
            // Default to logging every DLQ drop for visibility in tests and
            // development. Can be adjusted by applications that need lower
            // verbosity.
            dlq_log_every_n: 1,
            dlq_log_interval: Duration::from_secs(10),
            frame_limits: FrameLimits::default(),
        }
    }
}

impl<F: FrameLike> PushQueuesBuilder<F> {
    /// Set the capacity of the high-priority queue.
    #[must_use]
    pub const fn high_capacity(mut self, capacity: usize) -> Self {
        self.high_capacity = capacity;
        self
    }

    /// Set the capacity of the low-priority queue.
    #[must_use]
    pub const fn low_capacity(mut self, capacity: usize) -> Self {
        self.low_capacity = capacity;
        self
    }

    /// Set the push rate limit in pushes per second.
    ///
    /// One budget belongs to each queue pair built from this builder: both
    /// priorities, every clone of its [`PushHandle`], and both the awaited and
    /// non-blocking push paths draw on the same tokens. Each connection builds
    /// its own queue pair, and therefore its own limiter, so connections do
    /// not share a budget even when they come from one stored template.
    ///
    /// A rate of `r` starts the pool with `r` tokens, adds `r` tokens every
    /// second, and caps the pool at `r`. A producer can therefore send up to
    /// `r` frames at once, and each refill admits up to `r` more, but the
    /// refills follow their own schedule rather than a rolling window: a
    /// refusal means no token is available at that instant, not that the
    /// previous second's quota is spent.
    ///
    /// The limiter bounds admission to the queues. It does not pace bytes on
    /// the wire, so the connection actor may drain a backlog in a burst, and
    /// the codec's frame limits apply separately. Passing `None` disables rate
    /// limiting.
    #[must_use]
    pub const fn rate(mut self, rate: Option<usize>) -> Self {
        self.rate = rate;
        self
    }

    /// Disable rate limiting entirely.
    #[must_use]
    pub const fn unlimited(self) -> Self { self.rate(None) }

    /// Provide a dead-letter queue for discarded frames.
    ///
    /// Frames are dropped when no DLQ is set or the channel is full. Cloning
    /// this builder clones the sender, so every queue pair built from the
    /// clone forwards drops to the same sink.
    #[must_use]
    pub fn dlq(mut self, dlq: Option<mpsc::Sender<F>>) -> Self {
        self.dlq = dlq;
        self
    }

    /// Log dropped frames every `n` occurrences when the DLQ is full or closed.
    /// A value of `0` disables count-based logging; interval-based logging
    /// still applies.
    #[must_use]
    pub const fn dlq_log_every_n(mut self, n: usize) -> Self {
        // Treat 0 as “disabled by count”; interval-based logging remains.
        self.dlq_log_every_n = n;
        self
    }

    /// Reject pushes whose encoded payload exceeds `max` bytes.
    ///
    /// `payload_len` reports how many payload bytes a frame encodes to. It is
    /// supplied by the codec rather than assumed, because a codec's frame type
    /// need not expose its own payload length. The check runs before a frame is
    /// queued, so a push the connection cannot encode is reported to its
    /// producer instead of failing the connection when the encoder sees it.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::push::PushQueues;
    ///
    /// # fn main() {
    /// let (_queues, _handle) = PushQueues::<Vec<u8>>::builder()
    ///     .max_frame_len(64, |frame: &Vec<u8>| frame.len())
    ///     .build()
    ///     .expect("failed to build PushQueues");
    /// # }
    /// ```
    #[must_use]
    pub fn max_frame_len(mut self, max: usize, payload_len: fn(&F) -> usize) -> Self {
        self.frame_limits = self
            .frame_limits
            .with_template(FrameLimit { max, payload_len });
        self
    }

    /// Add a codec's frame ceiling alongside any template limit.
    ///
    /// The connection writes the codec's own frames, so the codec contributes
    /// its own payload measure. That measure can differ from the one a template
    /// configured, so the codec limit is checked as well as the template limit
    /// rather than replacing it: folding the two into one bound would apply one
    /// measure to the other's ceiling and could accept a frame either rejects.
    #[must_use]
    pub(crate) fn capped_by_codec(mut self, max: usize, payload_len: fn(&F) -> usize) -> Self {
        self.frame_limits = self
            .frame_limits
            .with_codec(FrameLimit { max, payload_len });
        self
    }

    /// Minimum interval between DLQ drop log entries.
    #[must_use]
    pub const fn dlq_log_interval(mut self, interval: Duration) -> Self {
        self.dlq_log_interval = interval;
        self
    }

    /// Validate the stored configuration without allocating its channels.
    ///
    /// This lets a stored template be rejected while preparing an application,
    /// before any connection exists. [`Self::build`] uses the same checks.
    ///
    /// # Errors
    ///
    /// Returns [`PushConfigError::InvalidRate`] if the rate is zero or strictly
    /// greater than [`super::MAX_PUSH_RATE`] and
    /// [`PushConfigError::InvalidCapacity`] if either queue capacity is zero or
    /// greater than [`tokio::sync::Semaphore::MAX_PERMITS`].
    pub(crate) const fn validate(&self) -> Result<(), PushConfigError> {
        if let Some(invalid) = PushQueues::<F>::invalid_rate(self.rate) {
            return Err(PushConfigError::InvalidRate(invalid));
        }
        if let Some((high, low)) =
            PushQueues::<F>::invalid_capacity(self.high_capacity, self.low_capacity)
        {
            return Err(PushConfigError::InvalidCapacity { high, low });
        }
        Ok(())
    }

    /// Build the configured [`PushQueues`] and associated [`PushHandle`].
    ///
    /// Validation of capacities and rate occurs only during the build step,
    /// not when setting individual fields. A `dlq_log_every_n` of `0` disables
    /// count-based logging; interval-based logging still applies.
    ///
    /// # Errors
    ///
    /// Returns [`PushConfigError::InvalidRate`] if the rate is zero or strictly
    /// greater than [`super::MAX_PUSH_RATE`] and
    /// [`PushConfigError::InvalidCapacity`] if either queue capacity is zero or
    /// greater than [`tokio::sync::Semaphore::MAX_PERMITS`].
    pub fn build(self) -> Result<(PushQueues<F>, PushHandle<F>), PushConfigError> {
        self.validate()?;
        let config = PushQueueConfig {
            high_capacity: self.high_capacity,
            low_capacity: self.low_capacity,
            rate: self.rate,
            dlq: self.dlq,
            dlq_log_every_n: self.dlq_log_every_n,
            dlq_log_interval: self.dlq_log_interval,
        };
        PushQueues::build_with_config(config, self.frame_limits)
    }
}
