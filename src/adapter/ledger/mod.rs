//! Settlement ledger for outstanding operation tickets.
//!
//! The ledger is a small pure state machine: a positive limit, the next
//! ordinal to issue, a fixed array of slots holding outstanding ordinals, and
//! an open flag. Issuing adds the next ordinal to a free slot; settling moves
//! an outstanding ordinal out; closing stops further issues without preventing
//! settlement. Its properties are proved within bounds by Kani
//! (`verus/native_settlement.rs` proves the unbounded trace theorem on an
//! abstract model that refines to this code).

use thiserror::Error;

use super::{
    error::{AdapterContractError, NativeSessionError, ResourceKind},
    ticket::OperationTicket,
};

#[cfg(kani)]
mod kani;

#[cfg(test)]
#[path = "properties.rs"]
mod properties;

/// Failures a ledger operation can report.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub(crate) enum LedgerError {
    /// The ledger is closed and refuses new issues.
    #[error("ledger is closed")]
    Closed,
    /// Every pending slot is occupied.
    #[error("pending capacity {capacity} is saturated")]
    Saturated {
        /// Configured pending limit.
        capacity: usize,
    },
    /// The ordinal space has reached its maximum.
    #[error("operation ticket ordinals are exhausted")]
    Exhausted,
    /// The ticket ordinal was never issued by this ledger.
    #[error("operation was never issued")]
    NeverIssued,
    /// The ticket was already settled.
    #[error("operation was already settled")]
    AlreadySettled,
    /// The ticket belongs to a different ledger generation.
    #[error("operation ticket belongs to another session")]
    ForeignSession,
}

impl From<LedgerError> for NativeSessionError {
    fn from(error: LedgerError) -> Self {
        match error {
            LedgerError::Saturated { .. } => Self::ResourceExhausted {
                kind: ResourceKind::PendingOperations,
            },
            LedgerError::Exhausted => Self::ResourceExhausted {
                kind: ResourceKind::FrameOrdinal,
            },
            LedgerError::Closed => Self::Contract(AdapterContractError::ActionAfterClose),
            LedgerError::NeverIssued => Self::Contract(AdapterContractError::UnknownOperation),
            LedgerError::AlreadySettled => {
                Self::Contract(AdapterContractError::DuplicateCompletion)
            }
            LedgerError::ForeignSession => Self::Contract(AdapterContractError::ForeignSession),
        }
    }
}

/// Outstanding-ticket table for one connection.
///
/// `CAP` is the compile-time slot capacity allocated once per connection; the
/// runtime limit is at most `CAP`. The invariants are: every occupied slot
/// holds a distinct ordinal below `next_ordinal`, and the occupied count never
/// exceeds the limit.
pub(crate) struct SettlementLedger<const CAP: usize> {
    /// Generation stamped on every ticket this ledger issues.
    generation: u64,
    /// Runtime pending limit, at most `CAP`.
    limit: usize,
    /// Next ordinal to issue.
    next_ordinal: u64,
    /// Occupied ordinals, one per outstanding ticket.
    slots: [Option<u64>; CAP],
    /// Whether new issues are accepted.
    open: bool,
}

impl<const CAP: usize> SettlementLedger<CAP> {
    /// Create an open ledger with generation `generation` and pending limit.
    ///
    /// The limit is clamped into `1..=CAP`; callers validate the configured
    /// value before constructing the ledger.
    pub(crate) fn new(generation: u64, limit: usize) -> Self {
        Self {
            generation,
            limit: limit.clamp(1, CAP.max(1)),
            next_ordinal: 0,
            slots: [None; CAP],
            open: true,
        }
    }

    /// Build a test ledger starting at `next_ordinal` with no occupied slots.
    #[cfg(test)]
    pub(crate) fn with_next_ordinal(generation: u64, limit: usize, next_ordinal: u64) -> Self {
        let mut ledger = Self::new(generation, limit);
        ledger.next_ordinal = next_ordinal;
        ledger
    }

    /// Issue the next ordinal, failing without changing state when refused.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::Closed`] when the ledger is closed,
    /// [`LedgerError::Saturated`] when the pending limit is reached, and
    /// [`LedgerError::Exhausted`] when no ordinal remains.
    pub(crate) fn issue(&mut self) -> Result<OperationTicket, LedgerError> {
        if !self.open {
            return Err(LedgerError::Closed);
        }
        if self.occupied_count() >= self.limit {
            return Err(LedgerError::Saturated {
                capacity: self.limit,
            });
        }
        let Some(next) = self.next_ordinal.checked_add(1) else {
            return Err(LedgerError::Exhausted);
        };
        let Some(slot) = self.slots.iter_mut().find(|slot| slot.is_none()) else {
            return Err(LedgerError::Saturated {
                capacity: self.limit,
            });
        };
        let ordinal = self.next_ordinal;
        *slot = Some(ordinal);
        self.next_ordinal = next;
        Ok(OperationTicket::new(ordinal, self.generation))
    }

    /// Settle one outstanding ticket, failing without changing state when
    /// refused.
    ///
    /// # Errors
    ///
    /// Returns [`LedgerError::ForeignSession`] when the ticket belongs to
    /// another ledger generation, [`LedgerError::NeverIssued`] when its ordinal
    /// was not issued here, and [`LedgerError::AlreadySettled`] when it has
    /// already been settled.
    pub(crate) fn settle(&mut self, ticket: OperationTicket) -> Result<(), LedgerError> {
        if ticket.generation() != self.generation {
            return Err(LedgerError::ForeignSession);
        }
        if ticket.ordinal() >= self.next_ordinal {
            return Err(LedgerError::NeverIssued);
        }
        let ordinal = ticket.ordinal();
        let mut found = false;
        for slot in &mut self.slots {
            if *slot == Some(ordinal) {
                *slot = None;
                found = true;
                break;
            }
        }
        if found {
            Ok(())
        } else {
            Err(LedgerError::AlreadySettled)
        }
    }

    /// Stop accepting new issues. Settlement remains possible.
    pub(crate) const fn close(&mut self) { self.open = false; }

    /// Number of outstanding tickets.
    pub(crate) fn occupied_count(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    /// Generation stamped on tickets issued by this ledger.
    #[cfg(any(test, kani))]
    pub(crate) const fn generation(&self) -> u64 { self.generation }

    /// Whether the ledger still accepts issues.
    #[cfg(any(test, kani))]
    pub(crate) const fn is_open(&self) -> bool { self.open }

    /// Runtime pending limit.
    pub(crate) const fn limit(&self) -> usize { self.limit }
}
