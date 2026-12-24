//! Kani inductive-step harnesses for the settlement ledger.
//!
//! Each harness starts from an arbitrary invariant-satisfying state at
//! capacity 3, performs one symbolic operation, and checks that every
//! invariant is preserved and every failed operation left the state unchanged.
//! The `kani::cover!` properties keep the proofs non-vacuous: they assert that
//! each failure class and the interesting successes are reachable.

use super::{LedgerError, SettlementLedger};
use crate::adapter::ticket::OperationTicket;

/// Capacity instantiated for every harness in this module.
const CAP: usize = 3;

/// Snapshot of the complete ledger state, compared to detect change.
///
/// The runtime limit and the generation are the model's `cap` and ticket
/// generation predicate, so changing either is detected even with equal slots.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Snapshot {
    /// Next ordinal to issue.
    next: u64,
    /// Runtime pending limit, the model's `cap`.
    limit: usize,
    /// Ledger generation.
    generation: u64,
    /// Occupied ordinals.
    slots: [Option<u64>; CAP],
    /// Whether new issues are accepted.
    open: bool,
}

/// Copy the complete ledger state into a comparable snapshot.
fn snapshot(ledger: &SettlementLedger<CAP>) -> Snapshot {
    Snapshot {
        next: ledger.next_ordinal,
        limit: ledger.limit,
        generation: ledger.generation,
        slots: ledger.slots,
        open: ledger.open,
    }
}

/// Build an arbitrary state satisfying the ledger invariants.
///
/// The runtime limit is symbolic in `1..=CAP` so the capacity test is exercised
/// when the limit is below the compile-time slot array: a limit of `CAP` makes
/// the capacity check redundant with the slot search and would let a `>`
/// mutation survive. The generation is symbolic over all `u64`, so the
/// generation predicate is checked for every value rather than a fixed one.
fn any_state() -> SettlementLedger<CAP> {
    let next_ordinal: u64 = kani::any();
    let open: bool = kani::any();
    let generation: u64 = kani::any();
    let limit: usize = kani::any();
    kani::assume(limit >= 1 && limit <= CAP);
    let slots: [Option<u64>; CAP] = kani::any();
    for slot in &slots {
        if let Some(ordinal) = *slot {
            kani::assume(ordinal < next_ordinal);
        }
    }
    for (index, first) in slots.iter().enumerate() {
        assume_distinct_later(*first, index, &slots);
    }
    kani::assume(occupied_in(&slots) <= limit);
    SettlementLedger {
        generation,
        limit,
        next_ordinal,
        slots,
        open,
    }
}

/// Assume each slot differs from every slot after it.
fn assume_distinct_later(first: Option<u64>, index: usize, slots: &[Option<u64>; CAP]) {
    for (later_index, second) in slots.iter().enumerate() {
        if later_index > index {
            assume_distinct_ordinals(first, *second);
        }
    }
}

/// Assume two occupied slots hold different ordinals.
fn assume_distinct_ordinals(first: Option<u64>, second: Option<u64>) {
    if let (Some(a), Some(b)) = (first, second) {
        kani::assume(a != b);
    }
}

/// Assert every ledger invariant on a reached state.
fn assert_invariants(ledger: &SettlementLedger<CAP>) {
    assert!(ledger.occupied_count() <= ledger.limit());
    for (index, slot) in ledger.slots.iter().enumerate() {
        if let Some(ordinal) = *slot {
            assert!(ordinal < ledger.next_ordinal);
            assert_distinct_later(ordinal, index, &ledger.slots);
        }
    }
}

/// Count occupied slots without iterator adapters, keeping CBMC's unwind
/// bound small.
fn occupied_in(slots: &[Option<u64>; CAP]) -> usize {
    let mut count = 0_usize;
    for slot in slots {
        if slot.is_some() {
            count += 1;
        }
    }
    count
}

/// Whether `slots` holds `ordinal` in some occupied slot.
fn holds_ordinal(slots: &[Option<u64>; CAP], ordinal: u64) -> bool {
    let mut found = false;
    for slot in slots {
        if let Some(held) = *slot {
            if held == ordinal {
                found = true;
            }
        }
    }
    found
}

/// Assert every ordinal in `earlier` is also present in `later`.
fn assert_preserves_ordinals(earlier: &[Option<u64>; CAP], later: &[Option<u64>; CAP]) {
    for slot in earlier {
        if let Some(ordinal) = *slot {
            assert!(holds_ordinal(later, ordinal));
        }
    }
}

/// Assert the issue step matches the abstract model's transition.
fn assert_issue_matches_model(
    before: &Snapshot,
    after: &SettlementLedger<CAP>,
    ticket: OperationTicket,
) {
    assert!(before.open);
    assert!(before.next < u64::MAX);
    assert_eq!(ticket.ordinal(), before.next);
    assert_eq!(ticket.generation(), before.generation);
    assert_eq!(after.limit, before.limit);
    assert_eq!(after.generation, before.generation);
    assert_eq!(after.next_ordinal, before.next + 1);
    assert_eq!(after.open, before.open);
    assert_eq!(occupied_in(&after.slots), occupied_in(&before.slots) + 1);
    assert!(holds_ordinal(&after.slots, before.next));
    assert_preserves_ordinals(&before.slots, &after.slots);
}

/// Assert the successful settle step matches the abstract model's transition.
fn assert_settle_matches_model(before: &Snapshot, after: &SettlementLedger<CAP>, ordinal: u64) {
    assert_eq!(after.limit, before.limit);
    assert_eq!(after.generation, before.generation);
    assert_eq!(after.next_ordinal, before.next);
    assert_eq!(after.open, before.open);
    assert!(holds_ordinal(&before.slots, ordinal));
    assert!(!holds_ordinal(&after.slots, ordinal));
    assert_eq!(occupied_in(&before.slots), occupied_in(&after.slots) + 1);
    for slot in &before.slots {
        if let Some(held) = *slot {
            if held != ordinal {
                assert!(holds_ordinal(&after.slots, held));
            }
        }
    }
}

/// Assert `ordinal` differs from every slot after `index`.
fn assert_distinct_later(ordinal: u64, index: usize, slots: &[Option<u64>; CAP]) {
    for (later_index, slot) in slots.iter().enumerate() {
        if later_index > index {
            assert_other_ordinal(ordinal, *slot);
        }
    }
}

/// Assert two occupied slots hold different ordinals.
fn assert_other_ordinal(ordinal: u64, later: Option<u64>) {
    if let Some(other) = later {
        assert_ne!(ordinal, other);
    }
}

/// Return the first occupied ordinal in `slots`, if any.
fn first_occupied(slots: &[Option<u64>; CAP]) -> Option<u64> {
    let mut first = None;
    for slot in slots {
        if first.is_none() {
            first = *slot;
        }
    }
    first
}

/// Return the error the abstract model predicts for `issue` from `before`,
/// or `None` when the model says the issue succeeds.
///
/// Precedence matches the production ledger: closed, then saturated, then
/// ordinal exhaustion. The model's `cap` is the snapshot's runtime limit.
fn expected_issue_error(before: &Snapshot) -> Option<LedgerError> {
    if !before.open {
        return Some(LedgerError::Closed);
    }
    if occupied_in(&before.slots) >= before.limit {
        return Some(LedgerError::Saturated {
            capacity: before.limit,
        });
    }
    if before.next == u64::MAX {
        return Some(LedgerError::Exhausted);
    }
    None
}

/// The ticket a settle harness is about to present to the ledger.
#[derive(Clone, Copy, Debug)]
struct SettleProbe {
    /// Ordinal carried by the ticket.
    ordinal: u64,
    /// Generation carried by the ticket.
    generation: u64,
}

impl SettleProbe {
    /// Build a probe for `ordinal` and `generation`.
    const fn new(ordinal: u64, generation: u64) -> Self {
        Self {
            ordinal,
            generation,
        }
    }

    /// Return the error the abstract model predicts for this settle from
    /// `before`, or `None` when the model says the settle succeeds.
    ///
    /// Precedence matches the production ledger: foreign generation, never
    /// issued, then already settled.
    fn expected(self, before: &Snapshot) -> Option<LedgerError> {
        if self.generation != before.generation {
            return Some(LedgerError::ForeignSession);
        }
        if self.ordinal >= before.next {
            return Some(LedgerError::NeverIssued);
        }
        if !holds_ordinal(&before.slots, self.ordinal) {
            return Some(LedgerError::AlreadySettled);
        }
        None
    }
}

/// Assert a refused operation reports the model's predicted error class and
/// leaves the complete state unchanged.
fn assert_refused(
    before: &Snapshot,
    after: &SettlementLedger<CAP>,
    expected: Option<LedgerError>,
    error: LedgerError,
) {
    assert_eq!(Some(error), expected);
    assert_eq!(snapshot(after), *before);
}

/// Issue preserves the invariants, matches the model's outcome and error
/// class, and a refused issue changes nothing.
#[kani::proof]
fn verify_issue_preserves_invariant() {
    let mut ledger = any_state();
    let before = snapshot(&ledger);
    let result = ledger.issue();
    assert_invariants(&ledger);
    match result {
        Ok(ticket) => {
            assert!(expected_issue_error(&before).is_none());
            assert_issue_matches_model(&before, &ledger, ticket);
            kani::cover!(ledger.occupied_count() == CAP);
        }
        Err(error) => {
            assert_refused(&before, &ledger, expected_issue_error(&before), error);
            kani::cover!(matches!(error, LedgerError::Closed));
            kani::cover!(matches!(error, LedgerError::Saturated { .. }));
            kani::cover!(matches!(error, LedgerError::Exhausted));
        }
    }
}

/// Settle preserves the invariants, matches the model's outcome and error
/// class, and a refused settle changes nothing.
#[kani::proof]
fn verify_settle_preserves_invariant() {
    let mut ledger = any_state();
    let ordinal: u64 = kani::any();
    let foreign: bool = kani::any();
    let local_generation = ledger.generation();
    let generation = if foreign {
        local_generation.wrapping_add(1)
    } else {
        local_generation
    };
    let probe = SettleProbe::new(ordinal, generation);
    let ticket = OperationTicket::new(probe.ordinal, probe.generation);
    let before = snapshot(&ledger);
    let result = ledger.settle(ticket);
    assert_invariants(&ledger);
    match result {
        Ok(()) => {
            assert!(probe.expected(&before).is_none());
            assert_eq!(
                probe.generation, before.generation,
                "a foreign ticket must be refused"
            );
            assert_settle_matches_model(&before, &ledger, probe.ordinal);
            kani::cover!(ledger.occupied_count() == 0);
        }
        Err(error) => {
            assert_refused(&before, &ledger, probe.expected(&before), error);
            kani::cover!(matches!(error, LedgerError::NeverIssued));
            kani::cover!(matches!(error, LedgerError::AlreadySettled));
            kani::cover!(matches!(error, LedgerError::ForeignSession));
        }
    }
}

/// Close preserves the invariants, changes only the open flag, refuses new
/// issues with the model's error and still allows settlement; a drained closed
/// ledger is reachable.
#[kani::proof]
fn verify_close_preserves_invariant() {
    let mut ledger = any_state();
    let before = snapshot(&ledger);
    ledger.close();
    let after_close = snapshot(&ledger);
    let expected_close = Snapshot {
        open: false,
        ..before
    };
    assert_eq!(after_close, expected_close);
    assert!(!ledger.is_open());
    assert_invariants(&ledger);
    let issue = ledger.issue();
    assert_eq!(issue.err(), expected_issue_error(&after_close));
    assert_eq!(snapshot(&ledger), after_close);
    if let Some(ordinal) = first_occupied(&after_close.slots) {
        let probe = SettleProbe::new(ordinal, after_close.generation);
        let ticket = OperationTicket::new(probe.ordinal, probe.generation);
        let result = ledger.settle(ticket);
        assert!(result.is_ok(), "settling a held local ticket must succeed");
        assert!(probe.expected(&after_close).is_none());
        assert_settle_matches_model(&after_close, &ledger, probe.ordinal);
    }
    assert_invariants(&ledger);
    kani::cover!(!ledger.is_open() && ledger.occupied_count() == 0);
}

/// One symbolic operation: a refused operation is the identity and reports
/// the model's error class.
#[kani::proof]
fn verify_failed_operation_is_identity() {
    let mut ledger = any_state();
    let kind: u8 = kani::any();
    kani::assume(kind < 3);
    let before = snapshot(&ledger);
    match kind {
        0 => {
            if let Err(error) = ledger.issue() {
                assert_refused(&before, &ledger, expected_issue_error(&before), error);
                kani::cover!(matches!(error, LedgerError::Closed));
                kani::cover!(matches!(error, LedgerError::Saturated { .. }));
                kani::cover!(matches!(error, LedgerError::Exhausted));
            }
        }
        1 => {
            let ordinal: u64 = kani::any();
            let probe = SettleProbe::new(ordinal, before.generation);
            let ticket = OperationTicket::new(probe.ordinal, probe.generation);
            if let Err(error) = ledger.settle(ticket) {
                assert_refused(&before, &ledger, probe.expected(&before), error);
                kani::cover!(matches!(error, LedgerError::NeverIssued));
                kani::cover!(matches!(error, LedgerError::AlreadySettled));
            }
        }
        _ => {
            let ordinal: u64 = kani::any();
            let probe = SettleProbe::new(ordinal, before.generation.wrapping_add(1));
            let ticket = OperationTicket::new(probe.ordinal, probe.generation);
            let result = ledger.settle(ticket);
            assert_eq!(result.err(), probe.expected(&before));
            assert_eq!(snapshot(&ledger), before);
            kani::cover!(matches!(result, Err(LedgerError::ForeignSession)));
        }
    }
    assert_invariants(&ledger);
}
