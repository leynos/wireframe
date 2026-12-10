//! Bounded configuration for multiplexed client sessions.

use tokio::sync::Semaphore;

/// Admits enough concurrent work to be useful without unbounded growth.
const DEFAULT_MAX_PENDING: usize = 64;

/// Configuration for [`multiplex`](super::multiplex).
///
/// A session has one bound: the number of outstanding requests it will hold,
/// including requests whose waiter has gone away but whose reply may still
/// arrive. The submission channel is sized from the same value, so no separate
/// queue setting exists.
///
/// # Examples
///
/// ```
/// use wireframe::client::MultiplexConfig;
///
/// let config = MultiplexConfig::default().max_pending(8);
/// assert_eq!(config.max_pending_value(), 8);
///
/// // Zero would deadlock a session, so it is clamped to one.
/// assert_eq!(
///     MultiplexConfig::default()
///         .max_pending(0)
///         .max_pending_value(),
///     1
/// );
///
/// // Above Tokio's channel bound, the value is clamped rather than panicking.
/// assert_eq!(
///     MultiplexConfig::default()
///         .max_pending(usize::MAX)
///         .max_pending_value(),
///     tokio::sync::Semaphore::MAX_PERMITS
/// );
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MultiplexConfig {
    /// Maximum number of outstanding requests, abandoned keys included.
    max_pending: usize,
}

impl Default for MultiplexConfig {
    fn default() -> Self {
        Self {
            max_pending: DEFAULT_MAX_PENDING,
        }
    }
}

impl MultiplexConfig {
    /// Set the maximum number of outstanding requests.
    ///
    /// Values below `1` are clamped to `1`. Values above Tokio's channel
    /// capacity bound, [`Semaphore::MAX_PERMITS`], are clamped to that bound
    /// so session construction cannot panic.
    #[must_use]
    pub const fn max_pending(mut self, limit: usize) -> Self {
        self.max_pending = if limit == 0 {
            1
        } else if limit > Semaphore::MAX_PERMITS {
            Semaphore::MAX_PERMITS
        } else {
            limit
        };
        self
    }

    /// Return the configured outstanding-request limit.
    #[must_use]
    pub const fn max_pending_value(&self) -> usize { self.max_pending }
}
