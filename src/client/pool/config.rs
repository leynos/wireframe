//! Public configuration for pooled wireframe clients.

use std::time::Duration;

use super::policy::PoolFairnessPolicy;
#[cfg(any(test, feature = "test-support"))]
use super::strategy::PoolAcquisitionStrategy;

/// Bounds default connection fan-out for small deployments.
const DEFAULT_POOL_SIZE: usize = 4;
/// Bounds blocked acquisitions without requiring an explicit deployment limit.
const DEFAULT_MAX_WAITERS: usize = 64;
/// Preserves serial request admission per socket by default.
const DEFAULT_MAX_IN_FLIGHT_PER_SOCKET: usize = 1;
/// Recycles dormant sockets before they retain stale resources indefinitely.
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 600;
/// Reuses the idle timeout as a duration without repeated conversion.
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS);

/// Configuration for a pooled wireframe client.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use wireframe::client::{ClientPoolConfig, PoolFairnessPolicy};
///
/// let config = ClientPoolConfig::default()
///     .pool_size(2)
///     .max_waiters(8)
///     .max_in_flight_per_socket(3)
///     .idle_timeout(Duration::from_secs(30))
///     .fairness_policy(PoolFairnessPolicy::Fifo);
/// assert_eq!(config.pool_size_value(), 2);
/// assert_eq!(config.max_waiters_value(), 8);
/// assert_eq!(config.max_in_flight_per_socket_value(), 3);
/// assert_eq!(config.idle_timeout_value(), Duration::from_secs(30));
/// assert_eq!(config.fairness_policy_value(), PoolFairnessPolicy::Fifo);
/// assert_eq!(ClientPoolConfig::default().max_waiters_value(), 64);
/// assert_eq!(
///     ClientPoolConfig::default()
///         .max_waiters(0)
///         .max_waiters_value(),
///     1
/// );
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientPoolConfig {
    /// Bounds the pool's physical connection resource usage.
    pool_size: usize,
    /// Bounds the number of blocked acquisitions admitted by the scheduler.
    max_waiters: usize,
    /// Bounds multiplexed load admitted to each socket.
    max_in_flight_per_socket: usize,
    /// Limits how long returned sockets remain reusable.
    idle_timeout: Duration,
    /// Keeps blocked handle admission explicitly fair and predictable.
    fairness_policy: PoolFairnessPolicy,
    /// Test-support selector between the actor-only and fast-path routes.
    ///
    /// Production builds always use the caller-side fast path and do not carry
    /// this field.
    #[cfg(any(test, feature = "test-support"))]
    acquisition_strategy: PoolAcquisitionStrategy,
}

impl Default for ClientPoolConfig {
    fn default() -> Self {
        Self {
            pool_size: DEFAULT_POOL_SIZE,
            max_waiters: DEFAULT_MAX_WAITERS,
            max_in_flight_per_socket: DEFAULT_MAX_IN_FLIGHT_PER_SOCKET,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            fairness_policy: PoolFairnessPolicy::RoundRobin,
            #[cfg(any(test, feature = "test-support"))]
            acquisition_strategy: PoolAcquisitionStrategy::default(),
        }
    }
}

impl ClientPoolConfig {
    /// Set the number of physical connection slots available for on-demand
    /// creation.
    ///
    /// Values below `1` are clamped to `1`.
    #[must_use]
    pub fn pool_size(mut self, size: usize) -> Self {
        self.pool_size = size.max(1);
        self
    }

    /// Set the maximum number of acquisitions that may wait for a lease.
    ///
    /// Values below `1` are clamped to `1`.
    #[must_use]
    pub fn max_waiters(mut self, limit: usize) -> Self {
        self.max_waiters = limit.max(1);
        self
    }

    /// Set the admission limit per physical socket.
    ///
    /// Values below `1` are clamped to `1`.
    #[must_use]
    pub fn max_in_flight_per_socket(mut self, limit: usize) -> Self {
        self.max_in_flight_per_socket = limit.max(1);
        self
    }

    /// Set how long an idle socket stays warm before being recycled.
    ///
    /// Durations below `1 ms` are clamped to `1 ms`.
    #[must_use]
    pub fn idle_timeout(mut self, timeout: Duration) -> Self {
        self.idle_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Set how blocked `PoolHandle`s are ordered when capacity returns.
    #[must_use]
    pub const fn fairness_policy(mut self, fairness_policy: PoolFairnessPolicy) -> Self {
        self.fairness_policy = fairness_policy;
        self
    }

    /// Select the acquisition route used for same-binary benchmark comparison.
    ///
    /// Available only in tests and with the `test-support` feature. Production
    /// always grants from the calling task when the fast-path gate is clear.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    #[must_use]
    pub const fn acquisition_strategy(mut self, strategy: PoolAcquisitionStrategy) -> Self {
        self.acquisition_strategy = strategy;
        self
    }

    /// Return the configured number of physical sockets.
    #[must_use]
    pub const fn pool_size_value(&self) -> usize { self.pool_size }

    /// Return the configured number of queued acquisitions allowed.
    #[must_use]
    pub const fn max_waiters_value(&self) -> usize { self.max_waiters }

    /// Return the configured per-socket admission limit.
    #[must_use]
    pub const fn max_in_flight_per_socket_value(&self) -> usize { self.max_in_flight_per_socket }

    /// Return the configured idle recycle timeout.
    #[must_use]
    pub const fn idle_timeout_value(&self) -> Duration { self.idle_timeout }

    /// Return the configured handle fairness policy.
    #[must_use]
    pub const fn fairness_policy_value(&self) -> PoolFairnessPolicy { self.fairness_policy }

    /// Return the configured test-support acquisition route.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn acquisition_strategy_value(&self) -> PoolAcquisitionStrategy {
        self.acquisition_strategy
    }
}
