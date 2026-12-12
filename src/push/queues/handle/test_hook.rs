//! Test-only synchronization hooks for `try_push`.
//!
//! A unit test cannot otherwise prove that a producer had reserved capacity
//! before the lanes were sealed, or that the drain reached the gate while a
//! producer held it: a signal sent before the call can always be overtaken by a
//! descheduled thread. A test installs a hook and parks the producer at a named
//! point inside `try_push`, which forces the interleaving instead of racing for
//! it. Nothing here is compiled into a non-test build.

use std::sync::PoisonError;

use super::{FrameLike, PushHandle};

/// Callback installed by a test to synchronize a `try_push` interleaving.
pub(crate) type TestHook = super::super::sync::Arc<dyn Fn(&'static str) + Send + Sync>;

impl<F: FrameLike> PushHandle<F> {
    /// Install a test hook invoked at named points inside `try_push`.
    ///
    /// Reserved for forcing the reservation-versus-seal interleavings in unit
    /// tests; the hook is never compiled into a non-test build.
    pub(crate) fn set_test_hook(&self, hook: Option<TestHook>) {
        *self
            .0
            .test_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hook;
    }

    /// Run the installed test hook for `point`, if there is one.
    ///
    /// The hook is cloned out before it runs, so a hook that blocks does not
    /// hold the install lock while a test inspects or replaces it.
    pub(super) fn run_test_hook(&self, point: &'static str) {
        let installed = self
            .0
            .test_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(callback) = installed {
            callback(point);
        }
    }
}
