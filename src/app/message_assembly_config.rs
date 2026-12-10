//! Limits for protocol-level message assembly, set independently of transport
//! fragmentation.
//!
//! A protocol whose logical messages span several small wire frames needs an
//! assembled-size cap and an expiry that follow the message, not the frame.
//! [`MessageAssemblyConfig`] carries those settings to
//! [`WireframeApp::message_assembly`](crate::app::WireframeApp::message_assembly).
//! Every field is optional: an unset field keeps the value derived from the
//! transport-fragmentation settings or, when fragmentation is disabled, from
//! the codec's `max_frame_length`.

use std::{num::NonZeroUsize, time::Duration};

/// Shortest assembly expiry the configuration accepts.
///
/// A shorter expiry would evict a partial message before its next frame could
/// be admitted, so no multi-frame message could ever complete.
pub const MIN_MESSAGE_ASSEMBLY_EXPIRY: Duration = Duration::from_millis(1);

/// Longest assembly expiry the configuration accepts.
///
/// The expiry is always finite: a partial message holds budget bytes and a
/// concurrent-assembly slot until it completes or expires, so an unbounded
/// expiry would let a stalled peer pin both for the life of the connection.
pub const MAX_MESSAGE_ASSEMBLY_EXPIRY: Duration = Duration::from_hours(24);

/// Limits applied to messages assembled by an installed
/// [`MessageAssembler`](crate::message_assembler::MessageAssembler).
///
/// The settings take effect whether or not transport fragmentation is enabled,
/// and have no effect when no assembler is installed.
///
/// # Examples
///
/// ```
/// use std::{num::NonZeroUsize, time::Duration};
///
/// use wireframe::app::MessageAssemblyConfig;
///
/// let config = MessageAssemblyConfig::new()
///     .with_max_message_size(NonZeroUsize::new(1024 * 1024).expect("non-zero"))
///     .with_expiry(Duration::from_secs(5));
///
/// assert_eq!(
///     config.max_message_size().map(NonZeroUsize::get),
///     Some(1024 * 1024)
/// );
/// assert_eq!(config.expiry(), Some(Duration::from_secs(5)));
/// assert_eq!(config.max_concurrent_assemblies(), None);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MessageAssemblyConfig {
    /// Largest assembled message, counting first-frame metadata plus body.
    max_message_size: Option<NonZeroUsize>,
    /// Age at which an incomplete assembly is evicted.
    expiry: Option<Duration>,
    /// Cap on assemblies in flight at once on one connection.
    max_concurrent_assemblies: Option<NonZeroUsize>,
}

impl MessageAssemblyConfig {
    /// Create a configuration that keeps every derived default.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::app::MessageAssemblyConfig;
    ///
    /// assert_eq!(
    ///     MessageAssemblyConfig::new(),
    ///     MessageAssemblyConfig::default()
    /// );
    /// ```
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_message_size: None,
            expiry: None,
            max_concurrent_assemblies: None,
        }
    }

    /// Set the largest message an assembly may retain.
    ///
    /// The cap counts the first frame's metadata plus the assembled body. It
    /// replaces the cap derived from transport fragmentation or, when
    /// fragmentation is off, from sixteen times the codec's frame length after
    /// that length is clamped to the 16 MiB maximum, so it may be larger or
    /// smaller than either. An explicit
    /// [`MemoryBudgets::bytes_per_message`](crate::app::MemoryBudgets::bytes_per_message)
    /// still bounds it: the stricter of the two applies.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::num::NonZeroUsize;
    ///
    /// use wireframe::app::MessageAssemblyConfig;
    ///
    /// let cap = NonZeroUsize::new(64 * 1024).expect("non-zero");
    /// let config = MessageAssemblyConfig::new().with_max_message_size(cap);
    /// assert_eq!(config.max_message_size(), Some(cap));
    /// ```
    #[must_use]
    pub const fn with_max_message_size(mut self, max_message_size: NonZeroUsize) -> Self {
        self.max_message_size = Some(max_message_size);
        self
    }

    /// Set the age at which an incomplete assembly is evicted.
    ///
    /// The age is measured from the message's first frame, not from its most
    /// recent one. The value is clamped between
    /// [`MIN_MESSAGE_ASSEMBLY_EXPIRY`] and [`MAX_MESSAGE_ASSEMBLY_EXPIRY`];
    /// the expiry cannot be disabled.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use wireframe::app::{MAX_MESSAGE_ASSEMBLY_EXPIRY, MessageAssemblyConfig};
    ///
    /// let config = MessageAssemblyConfig::new().with_expiry(Duration::from_secs(5));
    /// assert_eq!(config.expiry(), Some(Duration::from_secs(5)));
    ///
    /// let clamped = MessageAssemblyConfig::new().with_expiry(Duration::MAX);
    /// assert_eq!(clamped.expiry(), Some(MAX_MESSAGE_ASSEMBLY_EXPIRY));
    /// ```
    #[must_use]
    pub const fn with_expiry(mut self, expiry: Duration) -> Self {
        self.expiry = Some(clamp_expiry(expiry));
        self
    }

    /// Cap the number of assemblies that may be in flight at once.
    ///
    /// Equivalent to
    /// [`WireframeApp::max_concurrent_assemblies`](crate::app::WireframeApp::max_concurrent_assemblies).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::num::NonZeroUsize;
    ///
    /// use wireframe::app::MessageAssemblyConfig;
    ///
    /// let cap = NonZeroUsize::new(8).expect("non-zero");
    /// let config = MessageAssemblyConfig::new().with_max_concurrent_assemblies(cap);
    /// assert_eq!(config.max_concurrent_assemblies(), Some(cap));
    /// ```
    #[must_use]
    pub const fn with_max_concurrent_assemblies(mut self, limit: NonZeroUsize) -> Self {
        self.max_concurrent_assemblies = Some(limit);
        self
    }

    /// Return the explicit assembled-size cap, or `None` when it is derived.
    #[must_use]
    pub const fn max_message_size(&self) -> Option<NonZeroUsize> { self.max_message_size }

    /// Return the explicit expiry, or `None` when it is derived.
    #[must_use]
    pub const fn expiry(&self) -> Option<Duration> { self.expiry }

    /// Return the explicit concurrent-assembly cap, or `None` when the default
    /// applies.
    #[must_use]
    pub const fn max_concurrent_assemblies(&self) -> Option<NonZeroUsize> {
        self.max_concurrent_assemblies
    }
}

/// Bring an expiry into the supported range.
///
/// `Ord::clamp` is not callable in a `const fn`, so the bounds are compared by
/// hand.
const fn clamp_expiry(expiry: Duration) -> Duration {
    if expiry.as_nanos() < MIN_MESSAGE_ASSEMBLY_EXPIRY.as_nanos() {
        MIN_MESSAGE_ASSEMBLY_EXPIRY
    } else if expiry.as_nanos() > MAX_MESSAGE_ASSEMBLY_EXPIRY.as_nanos() {
        MAX_MESSAGE_ASSEMBLY_EXPIRY
    } else {
        expiry
    }
}

#[cfg(test)]
mod tests {
    //! Coverage for the assembly configuration's defaults and expiry clamp.

    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;

    #[test]
    fn new_configuration_leaves_every_setting_derived() {
        let config = MessageAssemblyConfig::new();
        assert_eq!(config.max_message_size(), None);
        assert_eq!(config.expiry(), None);
        assert_eq!(config.max_concurrent_assemblies(), None);
    }

    #[rstest]
    #[case::zero_rises_to_the_minimum(Duration::ZERO, MIN_MESSAGE_ASSEMBLY_EXPIRY)]
    #[case::below_minimum(Duration::from_nanos(999_999), MIN_MESSAGE_ASSEMBLY_EXPIRY)]
    #[case::minimum_is_kept(MIN_MESSAGE_ASSEMBLY_EXPIRY, MIN_MESSAGE_ASSEMBLY_EXPIRY)]
    #[case::in_range_is_kept(Duration::from_secs(5), Duration::from_secs(5))]
    #[case::maximum_is_kept(MAX_MESSAGE_ASSEMBLY_EXPIRY, MAX_MESSAGE_ASSEMBLY_EXPIRY)]
    #[case::above_maximum(
        MAX_MESSAGE_ASSEMBLY_EXPIRY.saturating_add(Duration::from_nanos(1)),
        MAX_MESSAGE_ASSEMBLY_EXPIRY
    )]
    #[case::unbounded_falls_to_the_maximum(Duration::MAX, MAX_MESSAGE_ASSEMBLY_EXPIRY)]
    fn expiry_is_clamped_to_the_supported_range(
        #[case] requested: Duration,
        #[case] expected: Duration,
    ) {
        let config = MessageAssemblyConfig::new().with_expiry(requested);
        assert_eq!(config.expiry(), Some(expected));
    }

    proptest! {
        /// Whatever expiry is requested, the stored one is finite, non-zero,
        /// and equal to the request whenever the request was already in range.
        #[test]
        fn stored_expiry_is_always_in_range(secs in any::<u64>(), nanos in 0_u32..1_000_000_000) {
            let requested = Duration::new(secs, nanos);
            let stored = MessageAssemblyConfig::new()
                .with_expiry(requested)
                .expiry()
                .expect("an expiry was set");
            prop_assert!(stored >= MIN_MESSAGE_ASSEMBLY_EXPIRY);
            prop_assert!(stored <= MAX_MESSAGE_ASSEMBLY_EXPIRY);
            let in_range = (MIN_MESSAGE_ASSEMBLY_EXPIRY..=MAX_MESSAGE_ASSEMBLY_EXPIRY)
                .contains(&requested);
            prop_assert_eq!(stored == requested, in_range);
        }
    }
}
