//! Serialising a push's final enqueue with the drain that seals its lane.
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

#[cfg(not(loom))]
use std::sync::PoisonError;

use super::sync::{Arc, Mutex};

/// Gate held across a final enqueue and the drain's seal.
///
/// Loom resolves the mutex to its own when the crate is built with
/// `--cfg loom`, so a model of this race explores the interleavings rather
/// than treating the gate as opaque.
pub(crate) type SealGate = Mutex<()>;

/// Build a gate no producer or drain holds yet.
pub(crate) fn new_gate() -> Arc<SealGate> { Arc::new(Mutex::new(())) }

/// Hold the gate for the caller's scope.
///
/// The critical sections on both sides are non-blocking, so the guard is
/// never held across an await.
#[cfg(not(loom))]
pub(crate) fn enter(gate: &SealGate) -> impl Drop + '_ {
    gate.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hold the gate for the caller's scope.
#[cfg(loom)]
pub(crate) fn enter(gate: &SealGate) -> impl Drop + '_ { gate.lock() }
