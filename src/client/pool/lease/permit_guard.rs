//! Cancellation guard for a lease's protocol-gate permit.
//!
//! A lease keeps one protocol permit for the whole span between a split-phase
//! `send` and its matching `receive`. Completing operations release the permit
//! through the lease's normal completion path, but a cancelled operation
//! unwinds without reaching it. This module supplies the RAII guard that
//! releases the permit on that path when no reply is still owed.

use std::{
    ops::{Deref, DerefMut},
    sync::atomic::{AtomicUsize, Ordering},
};

use tokio::sync::{MutexGuard, OwnedSemaphorePermit};

/// Returns the lease-owned protocol permit once no reply is still pending.
///
/// The guard owns the mutex entry that stores the permit and inspects the
/// lease's unread-reply count when it drops. Outside an active operation the
/// invariant is that a lease holds the permit only while
/// `pending_responses > 0`. A zero count therefore means the permit must
/// return to the slot. A positive count means a valid reply is still owed, so
/// the cancellation may have interrupted a blocked checkout rather than an
/// in-flight exchange, and the reservation must survive.
///
/// Declaration order is part of the contract: `dispatch_on_connection` creates
/// this guard before the checkout binding, so cancellation first drops the
/// armed `SlotConnection`, which marks the socket broken and clears the count,
/// and only then drops this guard.
pub(super) struct ProtocolPermitGuard<'a> {
    /// The lease's stored permit, locked for the duration of one operation.
    permit: MutexGuard<'a, Option<OwnedSemaphorePermit>>,
    /// The lease's unread-reply counter, inspected when the guard drops.
    pending_responses: &'a AtomicUsize,
}

impl<'a> ProtocolPermitGuard<'a> {
    /// Store the lease's locked permit slot and arm the cancellation guard.
    pub(super) const fn new(
        permit: MutexGuard<'a, Option<OwnedSemaphorePermit>>,
        pending_responses: &'a AtomicUsize,
    ) -> Self {
        Self {
            permit,
            pending_responses,
        }
    }
}

impl Deref for ProtocolPermitGuard<'_> {
    type Target = Option<OwnedSemaphorePermit>;

    fn deref(&self) -> &Self::Target { &self.permit }
}

impl DerefMut for ProtocolPermitGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.permit }
}

impl Drop for ProtocolPermitGuard<'_> {
    fn drop(&mut self) {
        // Reaching here without the completion path means the operation was
        // cancelled. An armed checkout has already cleared the count by now,
        // so a zero count releases the permit; a positive count keeps the
        // reservation for the reply the lease still owns.
        if self.pending_responses.load(Ordering::Acquire) == 0 {
            drop(self.permit.take());
        }
    }
}
