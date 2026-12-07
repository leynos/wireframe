//! Budget enforcement helpers for message assembly.
//!
//! This module provides the per-message size limit and the aggregate budget
//! checks applied during frame acceptance. Every sum that decides admission is
//! checked: a total `usize` cannot represent is refused rather than saturated,
//! because saturating it to a limit of `usize::MAX` would admit the very total
//! no limit can express.

use std::num::NonZeroUsize;

use super::{MessageKey, error::MessageAssemblyError};

/// Fixed per-entry charge applied to aggregate budgets.
///
/// An assembly costs memory beyond the bytes it carries: the map entry, its
/// routing metadata, the ordering state, and the deadline record. Charging a
/// flat minimum keeps an empty assembly from counting as zero bytes, so a peer
/// cannot create unbounded in-flight entries while staying below the aggregate
/// limits.
pub const MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES: usize = 64;

/// Paired connection and in-flight budget limits.
///
/// Bundled into a struct so call-sites pass a single value instead of two
/// `Option<NonZeroUsize>` parameters.
#[derive(Clone, Copy, Debug)]
pub(super) struct AggregateBudgets {
    /// Maximum bytes retained across all assemblies on one connection.
    pub(super) connection: Option<NonZeroUsize>,
    /// Maximum bytes retained for frames currently awaiting completion.
    pub(super) in_flight: Option<NonZeroUsize>,
}

/// Charged bytes for `payload_bytes` retained across `entry_count` assemblies.
///
/// Every live buffered assembly costs
/// [`MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES`] on top of the payload it retains.
/// Returns `None` when either the multiplication or the addition is
/// unrepresentable, so admission can refuse the total instead of saturating
/// it.
pub(super) const fn checked_charged_total(
    payload_bytes: usize,
    entry_count: usize,
) -> Option<usize> {
    match entry_count.checked_mul(MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES) {
        Some(overhead) => payload_bytes.checked_add(overhead),
        None => None,
    }
}

/// Charged bytes for a first frame that retains `metadata_len` metadata bytes
/// and `body_len` body bytes.
///
/// The charge covers everything the new partial retains plus its own entry
/// overhead. Returns `None` when the sum is unrepresentable.
pub(super) const fn checked_first_frame_charge(
    metadata_len: usize,
    body_len: usize,
) -> Option<usize> {
    match metadata_len.checked_add(body_len) {
        Some(retained) => retained.checked_add(MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES),
        None => None,
    }
}

/// The error reported when an aggregate total is unrepresentable.
///
/// The variant follows the same precedence as a limit comparison: the
/// connection budget first, then the in-flight budget. With neither budget
/// configured, the total is still refused; the connection variant with a
/// [`NonZeroUsize::MAX`] limit reports that fail-closed policy. Every case
/// carries `attempted: usize::MAX`, because no representable total triggered
/// it.
pub(super) const fn aggregate_overflow_error(
    key: MessageKey,
    budgets: &AggregateBudgets,
) -> MessageAssemblyError {
    match (budgets.connection, budgets.in_flight) {
        (Some(limit), _) => MessageAssemblyError::ConnectionBudgetExceeded {
            key,
            attempted: usize::MAX,
            limit,
        },
        (None, Some(limit)) => MessageAssemblyError::InFlightBudgetExceeded {
            key,
            attempted: usize::MAX,
            limit,
        },
        (None, None) => MessageAssemblyError::ConnectionBudgetExceeded {
            key,
            attempted: usize::MAX,
            limit: NonZeroUsize::MAX,
        },
    }
}

/// The overflow error for a ledger with no configured aggregate budgets.
pub(super) const fn uncapped_overflow_error(key: MessageKey) -> MessageAssemblyError {
    aggregate_overflow_error(
        key,
        &AggregateBudgets {
            connection: None,
            in_flight: None,
        },
    )
}

/// Every limit that governs whether a continuation body may be buffered.
///
/// Bundled so admission receives one value rather than a growing list of
/// parameters, and so a caller cannot pair the per-message cap with the wrong
/// aggregate budgets.
#[derive(Clone, Copy, Debug)]
pub(super) struct ContinuationLimits {
    /// Per-message body cap.
    pub(super) max_message_size: NonZeroUsize,
    /// Aggregate budgets across in-flight assemblies.
    pub(super) budgets: AggregateBudgets,
}

/// Check whether accepting `additional_bytes` for `key` would exceed
/// the connection budget or in-flight budget.
///
/// Both budgets are checked against the same `current_total` because,
/// at this layer, all charged bytes are assembly bytes. Callers pass charged
/// totals: retained payload plus [`MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES`] for
/// every live partial, and a new entry's charge includes one overhead. The
/// dimensions are kept separate so future work (streaming body buffers,
/// transport buffering) can diverge them.
///
/// Admission uses checked addition. Equality with a limit is admitted; a total
/// one byte beyond it is rejected; a sum `usize` cannot represent is rejected
/// with `attempted: usize::MAX`, even when no budget is configured. When both
/// budgets apply, the connection budget is reported first, matching the
/// comparison order.
///
/// # Errors
///
/// Returns [`MessageAssemblyError::ConnectionBudgetExceeded`] or
/// [`MessageAssemblyError::InFlightBudgetExceeded`] when the respective
/// limit would be exceeded, or [`aggregate_overflow_error`]'s variant when the
/// total is unrepresentable.
pub(super) const fn check_aggregate_budgets(
    key: MessageKey,
    current_total: usize,
    additional_bytes: usize,
    budgets: &AggregateBudgets,
) -> Result<(), MessageAssemblyError> {
    let Some(new_total) = current_total.checked_add(additional_bytes) else {
        return Err(aggregate_overflow_error(key, budgets));
    };

    if let Some(limit) = budgets.connection
        && new_total > limit.get()
    {
        return Err(MessageAssemblyError::ConnectionBudgetExceeded {
            key,
            attempted: new_total,
            limit,
        });
    }

    if let Some(limit) = budgets.in_flight
        && new_total > limit.get()
    {
        return Err(MessageAssemblyError::InFlightBudgetExceeded {
            key,
            attempted: new_total,
            limit,
        });
    }

    Ok(())
}

/// Check if `accumulated` plus `body_len` would exceed the per-message size
/// limit.
///
/// Callers pass everything the assembly retains as `accumulated` — metadata
/// plus buffered body — so the cap bounds memory, not merely body bytes.
/// Returns the new total size on success.
///
/// # Errors
///
/// Returns [`MessageAssemblyError::MessageTooLarge`] when the new total would
/// exceed `max_message_size`. A sum that `usize` cannot represent is reported
/// with `attempted: usize::MAX`, which is also rejected when the limit is
/// `usize::MAX`: no representable message could satisfy the cap.
pub(super) const fn check_size_limit(
    max_message_size: NonZeroUsize,
    key: MessageKey,
    accumulated: usize,
    body_len: usize,
) -> Result<usize, MessageAssemblyError> {
    let Some(new_len) = accumulated.checked_add(body_len) else {
        return Err(MessageAssemblyError::MessageTooLarge {
            key,
            attempted: usize::MAX,
            limit: max_message_size,
        });
    };

    if new_len > max_message_size.get() {
        return Err(MessageAssemblyError::MessageTooLarge {
            key,
            attempted: new_len,
            limit: max_message_size,
        });
    }

    Ok(new_len)
}
