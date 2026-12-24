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

/// Issue preserves the invariants and a refused issue changes nothing.
#[kani::proof]
fn verify_issue_preserves_invariant() {
    let mut ledger = any_state();
    let before = snapshot(&ledger);
    let result = ledger.issue();
    assert_invariants(&ledger);
    match result {
        Ok(ticket) => {
            assert_issue_matches_model(&before, &ledger, ticket);
            kani::cover!(ledger.occupied_count() == CAP);
        }
        Err(error) => {
            assert_eq!(snapshot(&ledger), before);
            kani::cover!(matches!(error, LedgerError::Closed));
            kani::cover!(matches!(error, LedgerError::Saturated { .. }));
            kani::cover!(matches!(error, LedgerError::Exhausted));
        }
    }
}

/// Settle preserves the invariants and a refused settle changes nothing.
#[kani::proof]
fn verify_settle_preserves_invariant() {
    let mut ledger = any_state();
    let ordinal: u64 = kani::any();
    let foreign: bool = kani::any();
    let generation = if foreign { GENERATION + 1 } else { GENERATION };
    let ticket = OperationTicket::new(ordinal, generation);
    let before = snapshot(&ledger);
    let result = ledger.settle(ticket);
    assert_invariants(&ledger);
    match result {
        Ok(()) => {
            assert_eq!(
                ticket.generation(),
                GENERATION,
                "a foreign ticket must be refused"
            );
            assert_settle_matches_model(&before, &ledger, ordinal);
            kani::cover!(ledger.occupied_count() == 0);
        }
        Err(error) => {
            assert_eq!(snapshot(&ledger), before);
            kani::cover!(matches!(error, LedgerError::NeverIssued));
            kani::cover!(matches!(error, LedgerError::AlreadySettled));
            kani::cover!(matches!(error, LedgerError::ForeignSession));
        }
    }
}

/// Close preserves the invariants, refuses new issues and still allows
/// settlement; a drained closed ledger is reachable.
#[kani::proof]
fn verify_close_preserves_invariant() {
    let mut ledger = any_state();
    ledger.close();
    assert!(!ledger.is_open());
    assert_invariants(&ledger);
    let before = snapshot(&ledger);
    let issue = ledger.issue();
    assert!(matches!(issue, Err(LedgerError::Closed)));
    assert_eq!(snapshot(&ledger), before);
    if let Some(ordinal) = first_occupied(&ledger.slots) {
        let before_settle = snapshot(&ledger);
        let ticket = OperationTicket::new(ordinal, GENERATION);
        assert!(ledger.settle(ticket).is_ok());
        assert_settle_matches_model(&before_settle, &ledger, ordinal);
    }
    assert_invariants(&ledger);
    kani::cover!(!ledger.is_open() && ledger.occupied_count() == 0);
}

/// One symbolic operation: a refused operation is the identity.
#[kani::proof]
fn verify_failed_operation_is_identity() {
    let mut ledger = any_state();
    let kind: u8 = kani::any();
    kani::assume(kind < 3);
    let before = snapshot(&ledger);
    match kind {
        0 => {
            if let Err(error) = ledger.issue() {
                assert_eq!(snapshot(&ledger), before);
                kani::cover!(matches!(error, LedgerError::Closed));
                kani::cover!(matches!(error, LedgerError::Saturated { .. }));
                kani::cover!(matches!(error, LedgerError::Exhausted));
            }
        }
        1 => {
            let ticket = OperationTicket::new(kani::any(), GENERATION);
            if let Err(error) = ledger.settle(ticket) {
                assert_eq!(snapshot(&ledger), before);
                kani::cover!(matches!(error, LedgerError::NeverIssued));
                kani::cover!(matches!(error, LedgerError::AlreadySettled));
            }
        }
        _ => {
            let ticket = OperationTicket::new(kani::any(), GENERATION + 1);
            assert!(matches!(
                ledger.settle(ticket),
                Err(LedgerError::ForeignSession)
            ));
            assert_eq!(snapshot(&ledger), before);
            kani::cover!(matches!(
                ledger.settle(ticket),
                Err(LedgerError::ForeignSession)
            ));
        }
    }
    assert_invariants(&ledger);
}
