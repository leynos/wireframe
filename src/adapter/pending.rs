//! Pending reply-context ownership for one connection.
//!
//! A [`Pending`] record is created when an action is accepted, not when it is
//! dispatched, so every later action's context is owned from the moment the
//! sink took it. The table is owned by the lifecycle shell, outside the
//! cancellable processing future, so a dropped or panicking future leaves the
//! shell able to abandon every remaining context with a matching cause.

use std::array::from_fn;

use super::{
    ledger::{LedgerError, SettlementLedger},
    ticket::{GenerationSource, OperationTicket},
};
use crate::adapter::contract::Operation;

/// Compile-time capacity of one connection's pending table.
pub(crate) const PENDING_CAPACITY: usize = 64;

/// Default pending-operation limit applied when none is configured.
pub const DEFAULT_MAX_PENDING_OPERATIONS: usize = 16;

/// One accepted dispatch whose reply context has not yet been settled.
struct Pending<C> {
    /// Ticket issued for this dispatch.
    ticket: OperationTicket,
    /// Adapter-owned reply context.
    context: C,
}

/// Owns every outstanding reply context for one connection.
///
/// Not `Clone`: a context has exactly one owner until `take` or `drain` moves
/// it into an [`Operation`].
pub(crate) struct PendingOperations<C> {
    /// Ledger that issues and settles the tickets.
    ledger: SettlementLedger<PENDING_CAPACITY>,
    /// Context records aligned with the ledger's occupied slots.
    entries: [Option<Pending<C>>; PENDING_CAPACITY],
}

impl<C> PendingOperations<C> {
    /// Build an empty table with a fresh ledger generation from `source`.
    ///
    /// `limit` is the pending-operation cap, clamped into
    /// `1..=PENDING_CAPACITY`. Production passes [`super::ticket::next_generation`],
    /// the process-wide counter; returns `None` once that source is exhausted,
    /// so no two live tables ever share a generation.
    pub(crate) fn new(limit: usize, source: GenerationSource) -> Option<Self> {
        let generation = source()?;
        Some(Self {
            ledger: SettlementLedger::new(generation, limit),
            entries: from_fn(|_| None),
        })
    }

    /// Issue a ticket for `context` and store the pending record.
    ///
    /// # Errors
    ///
    /// Returns the ledger's refusal when the table is closed, saturated or out
    /// of ordinals.
    pub(crate) fn reserve(&mut self, context: C) -> Result<OperationTicket, LedgerError> {
        let ticket = self.ledger.issue()?;
        let Some(slot) = self.entries.iter_mut().find(|entry| entry.is_none()) else {
            // The ledger only issues below its limit, so a free entry always
            // exists; settle the just-issued ticket to keep both sides equal.
            let _settled = self.ledger.settle(ticket);
            return Err(LedgerError::Saturated {
                capacity: self.ledger.limit(),
            });
        };
        *slot = Some(Pending { ticket, context });
        Ok(ticket)
    }

    /// Mark `ticket` settled and return the owned operation.
    ///
    /// The ledger is marked before the context is released, so a failure
    /// leaves the pending record untouched for a later abandonment.
    ///
    /// # Errors
    ///
    /// Returns the ledger's refusal for an unknown, foreign or already-settled
    /// ticket.
    pub(crate) fn take(&mut self, ticket: OperationTicket) -> Result<Operation<C>, LedgerError> {
        self.ledger.settle(ticket)?;
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.as_ref().is_some_and(|p| p.ticket == ticket))
        else {
            return Err(LedgerError::NeverIssued);
        };
        let Some(pending) = entry.take() else {
            return Err(LedgerError::AlreadySettled);
        };
        Ok(Operation::new(pending.ticket, pending.context))
    }

    /// Settle and return every remaining pending operation, in slot order.
    ///
    /// The shell calls this after processing stops for any reason, then passes
    /// each operation to [`NativeAdapter::abandon`](super::NativeAdapter::abandon).
    pub(crate) fn drain(&mut self) -> Vec<Operation<C>> {
        let mut drained = Vec::new();
        for entry in &mut self.entries {
            if let Some(pending) = entry.take()
                && self.ledger.settle(pending.ticket).is_ok()
            {
                drained.push(Operation::new(pending.ticket, pending.context));
            }
        }
        drained
    }

    /// Stop the ledger from issuing further tickets.
    pub(crate) const fn close(&mut self) { self.ledger.close(); }

    /// Number of pending operations still outstanding.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.iter().filter(|entry| entry.is_some()).count()
    }

    /// Ledger generation used by this table.
    #[cfg(test)]
    pub(crate) const fn generation(&self) -> u64 { self.ledger.generation() }
}
