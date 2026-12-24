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
/// Ledger generation used by these harnesses.
const GENERATION: u64 = 1;
/// Snapshot of the mutable ledger state, compared to detect change.
type Snapshot = (u64, [Option<u64>; CAP], bool);

/// Copy the mutable ledger state into a comparable snapshot.
fn snapshot(ledger: &SettlementLedger<CAP>) -> Snapshot {
    (ledger.next_ordinal, ledger.slots, ledger.open)
}

/// Build an arbitrary state satisfying the ledger invariants.
///
/// The runtime limit is symbolic in `1..=CAP` so the capacity test is exercised
/// when the limit is below the compile-time slot array: a limit of `CAP` makes
/// the capacity check redundant with the slot search and would let a `>`
/// mutation survive.
fn any_state() -> SettlementLedger<CAP> {
    let next_ordinal: u64 = kani::any();
    let open: bool = kani::any();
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
        generation: GENERATION,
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
    let (before_next, before_slots, before_open) = *before;
    assert!(before_open);
    assert!(before_next < u64::MAX);
    assert_eq!(ticket.ordinal(), before_next);
    assert_eq!(ticket.generation(), GENERATION);
    assert_eq!(after.next_ordinal, before_next + 1);
    assert_eq!(after.open, before_open);
    assert_eq!(occupied_in(&after.slots), occupied_in(&before_slots) + 1);
    assert!(holds_ordinal(&after.slots, before_next));
    assert_preserves_ordinals(&before_slots, &after.slots);
}

/// Assert the successful settle step matches the abstract model's transition.
fn assert_settle_matches_model(before: &Snapshot, after: &SettlementLedger<CAP>, ordinal: u64) {
    let (before_next, before_slots, before_open) = *before;
    assert_eq!(after.next_ordinal, before_next);
    assert_eq!(after.open, before_open);
    assert!(holds_ordinal(&before_slots, ordinal));
    assert!(!holds_ordinal(&after.slots, ordinal));
    assert_eq!(occupied_in(&before_slots), occupied_in(&after.slots) + 1);
    for slot in &before_slots {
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
/// ordinal exhaustion.
fn expected_issue_error(before: &Snapshot, limit: usize) -> Option<LedgerError> {
    let (next_ordinal, slots, open) = *before;
    if !open {
        return Some(LedgerError::Closed);
    }
    if occupied_in(&slots) >= limit {
        return Some(LedgerError::Saturated { capacity: limit });
    }
    if next_ordinal == u64::MAX {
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
        let (next_ordinal, slots, _) = *before;
        if self.generation != GENERATION {
            return Some(LedgerError::ForeignSession);
        }
        if self.ordinal >= next_ordinal {
            return Some(LedgerError::NeverIssued);
        }
        if !holds_ordinal(&slots, self.ordinal) {
            return Some(LedgerError::AlreadySettled);
        }
        None
    }
}

/// Assert a successful `issue` was predicted by the model.
fn assert_issue_succeeds(before: &Snapshot, limit: usize) {
    assert!(expected_issue_error(before, limit).is_none());
}

/// Assert a successful `settle` was predicted by the model.
fn assert_settle_succeeds(before: &Snapshot, probe: SettleProbe) {
    assert!(probe.expected(before).is_none());
}

/// Assert a refused `issue` reports exactly the model's error class and
/// leaves the state unchanged.
fn assert_issue_fails(
    before: &Snapshot,
    after: &SettlementLedger<CAP>,
    limit: usize,
    error: LedgerError,
) {
    let expected = expected_issue_error(before, limit);
    assert_eq!(Some(error), expected);
    assert_eq!(snapshot(after), *before);
}

/// Assert a refused `settle` reports exactly the model's error class and
/// leaves the state unchanged.
fn assert_settle_fails(
    before: &Snapshot,
    after: &SettlementLedger<CAP>,
    probe: SettleProbe,
    error: LedgerError,
) {
    assert_eq!(Some(error), probe.expected(before));
    assert_eq!(snapshot(after), *before);
}

/// Issue preserves the invariants, matches the model's outcome and error
/// class, and a refused issue changes nothing.
#[kani::proof]
fn verify_issue_preserves_invariant() {
    let mut ledger = any_state();
    let limit = ledger.limit();
    let before = snapshot(&ledger);
    let result = ledger.issue();
    assert_invariants(&ledger);
    match result {
        Ok(ticket) => {
            assert_issue_succeeds(&before, limit);
            assert_issue_matches_model(&before, &ledger, ticket);
            kani::cover!(ledger.occupied_count() == CAP);
        }
        Err(error) => {
            assert_issue_fails(&before, &ledger, limit, error);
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
    let generation = if foreign { GENERATION + 1 } else { GENERATION };
    let probe = SettleProbe::new(ordinal, generation);
    let ticket = OperationTicket::new(probe.ordinal, probe.generation);
    let before = snapshot(&ledger);
    let result = ledger.settle(ticket);
    assert_invariants(&ledger);
    match result {
        Ok(()) => {
            assert_settle_succeeds(&before, probe);
            assert_eq!(
                ticket.generation(),
                GENERATION,
                "a foreign ticket must be refused"
            );
            assert_settle_matches_model(&before, &ledger, probe.ordinal);
            kani::cover!(ledger.occupied_count() == 0);
        }
        Err(error) => {
            assert_settle_fails(&before, &ledger, probe, error);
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
    assert_eq!(after_close, (before.0, before.1, false));
    assert!(!ledger.is_open());
    assert_invariants(&ledger);
    let issue = ledger.issue();
    assert_eq!(issue.err(), Some(LedgerError::Closed));
    assert_eq!(snapshot(&ledger), after_close);
    if let Some(ordinal) = first_occupied(&ledger.slots) {
        let before_settle = snapshot(&ledger);
        let probe = SettleProbe::new(ordinal, GENERATION);
        let ticket = OperationTicket::new(probe.ordinal, probe.generation);
        let result = ledger.settle(ticket);
        assert!(result.is_ok(), "settling a held local ticket must succeed");
        assert_settle_succeeds(&before_settle, probe);
        assert_settle_matches_model(&before_settle, &ledger, probe.ordinal);
    }
    assert_invariants(&ledger);
    kani::cover!(!ledger.is_open() && ledger.occupied_count() == 0);
}

/// One symbolic operation: a refused operation is the identity and reports
/// the model's error class.
#[kani::proof]
fn verify_failed_operation_is_identity() {
    let mut ledger = any_state();
    let limit = ledger.limit();
    let kind: u8 = kani::any();
    kani::assume(kind < 3);
    let before = snapshot(&ledger);
    match kind {
        0 => {
            if let Err(error) = ledger.issue() {
                assert_issue_fails(&before, &ledger, limit, error);
                kani::cover!(matches!(error, LedgerError::Closed));
                kani::cover!(matches!(error, LedgerError::Saturated { .. }));
                kani::cover!(matches!(error, LedgerError::Exhausted));
            }
        }
        1 => {
            let ordinal: u64 = kani::any();
            let probe = SettleProbe::new(ordinal, GENERATION);
            let ticket = OperationTicket::new(probe.ordinal, probe.generation);
            if let Err(error) = ledger.settle(ticket) {
                assert_settle_fails(&before, &ledger, probe, error);
                kani::cover!(matches!(error, LedgerError::NeverIssued));
                kani::cover!(matches!(error, LedgerError::AlreadySettled));
            }
        }
        _ => {
            let ordinal: u64 = kani::any();
            let probe = SettleProbe::new(ordinal, GENERATION + 1);
            let ticket = OperationTicket::new(probe.ordinal, probe.generation);
            let result = ledger.settle(ticket);
            assert_eq!(result.err(), probe.expected(&before));
            assert_eq!(snapshot(&ledger), before);
            kani::cover!(matches!(result, Err(LedgerError::ForeignSession)));
        }
    }
    assert_invariants(&ledger);
}
