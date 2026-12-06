//! Serializing a push's final enqueue with the drain that seals its lane.
//!
//! A producer reserves queue capacity, optionally waits for a rate permit, and
//! then sends. If the connection closes the lanes between the producer's
//! closure check and its send, the channel accepts a frame that nothing will
//! read again, so the push reports success for output that never reaches the
//! transport.
//!
//! The gate makes that choice atomic. A producer holds it across the final
//! closure check and send; the drain holds it across closing the lanes and
//! taking the frames they already hold. Either the frame is buffered before
//! the snapshot and is written, or the producer observes the closed lane and
//! reports [`PushError::Closed`](crate::push::PushError::Closed).

use std::sync::PoisonError;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use super::sync::{Arc, Mutex};

/// Gate held across a final enqueue and the drain's seal.
///
/// Loom resolves the mutex to its own when the crate is built with
/// `--cfg loom`, so a model of this race explores the interleavings rather
/// than treating the gate as opaque. Loom's mutex mirrors the standard
/// library's `LockResult`, so one implementation serves both builds.
///
/// A unit-test build wraps the mutex so a test can observe that another
/// thread reached the gate. The counter is absent from production and loom
/// builds, so neither pays for it.
#[cfg(not(test))]
pub(crate) type SealGate = Mutex<()>;

/// Gate held across a final enqueue and the drain's seal.
#[cfg(test)]
pub(crate) struct SealGate {
    /// The mutex that actually serializes the two critical sections.
    lock: Mutex<()>,
    /// How many threads have reached [`enter`], including those blocked.
    attempts: AtomicUsize,
}

/// Build a gate no producer or drain holds yet.
#[cfg(not(test))]
pub(crate) fn new_gate() -> Arc<SealGate> { Arc::new(Mutex::new(())) }

/// Build a gate no producer or drain holds yet.
#[cfg(test)]
pub(crate) fn new_gate() -> Arc<SealGate> {
    Arc::new(SealGate {
        lock: Mutex::new(()),
        attempts: AtomicUsize::new(0),
    })
}

/// Hold the gate for the caller's scope.
///
/// The critical sections on both sides are non-blocking, so the guard is
/// never held across an await.
#[cfg(not(test))]
pub(crate) fn enter(gate: &SealGate) -> impl Drop + '_ {
    gate.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hold the gate for the caller's scope, recording the attempt first.
#[cfg(test)]
pub(crate) fn enter(gate: &SealGate) -> impl Drop + '_ {
    gate.attempts.fetch_add(1, Ordering::SeqCst);
    gate.lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many threads have reached [`enter`] on this gate.
#[cfg(test)]
pub(crate) fn attempts(gate: &SealGate) -> usize { gate.attempts.load(Ordering::SeqCst) }
