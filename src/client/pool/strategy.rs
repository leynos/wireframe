//! Test-support selection between the actor-only and caller-fast-path acquire
//! strategies.
//!
//! Production always grants immediately from the calling task when the gate is
//! clear. Keeping the pre-#945 actor-only route selectable under `test-support`
//! lets one benchmark binary measure both routes in a single process, with one
//! build, runtime and host, instead of comparing two revisions captured on
//! different days.

/// Which acquisition route a pool uses.
///
/// The selector exists only under `cfg(test)` or the `test-support` feature.
/// A production build compiles the caller-side fast path unconditionally, with
/// no runtime branch on this value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PoolAcquisitionStrategy {
    /// Production behaviour: grant immediately from the calling task when no
    /// actor-routed acquisition is in flight, otherwise fall back to the actor.
    #[default]
    CallerFastPath,
    /// Pre-#945 behaviour: route every acquisition through the scheduler actor,
    /// registering each handle on its first acquisition.
    ActorOnly,
}

impl PoolAcquisitionStrategy {
    /// Short identifier used in benchmark labels.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::PoolAcquisitionStrategy;
    ///
    /// assert_eq!(
    ///     PoolAcquisitionStrategy::CallerFastPath.label(),
    ///     "caller_fast_path"
    /// );
    /// assert_eq!(PoolAcquisitionStrategy::ActorOnly.label(), "actor_only");
    /// ```
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CallerFastPath => "caller_fast_path",
            Self::ActorOnly => "actor_only",
        }
    }
}
