//! Witness trace and weak-guard negative control for the settlement model.
//!
//! Exhibit a valid execution and show that weakening the settlement guard
//! admits a duplicate settlement, testing the premise of the trace proof.

use super::lemmas_step::{lemma_state_after_valid};
use super::lemmas_trace::{lemma_trace_settles_at_most_once};
use super::model::{LedgerError, Op, State, StepResult, count_settles, initial_state, step, step_state, step_succeeds, valid_state};
use vstd::prelude::*;

verus! {
/// Witness trace satisfying the preconditions of the trace theorem.
pub open spec fn witness_ops() -> Seq<Op> {
    Seq::empty()
        .push(Op::Issue)
        .push(Op::Issue)
        .push(Op::Settle { ticket: 0, generation_matches: true })
        .push(Op::Close)
        .push(Op::Settle { ticket: 1, generation_matches: true })
}

/// Non-vacuity: the witness trace settles both issued tickets once and
/// satisfies the trace theorem at its boundary.
pub proof fn lemma_witness_trace()
    ensures
        valid_state(initial_state(2)),
        count_settles(initial_state(2), witness_ops(), 0) == 1,
        count_settles(initial_state(2), witness_ops(), 1) == 1,
        count_settles(initial_state(2), witness_ops(), 0) <= 1,
        count_settles(initial_state(2), witness_ops(), 1) <= 1,
{
    broadcast use vstd::seq::group_seq_axioms;
    broadcast use vstd::set::group_set_axioms;
    reveal_with_fuel(count_settles, 8);
    let s0 = initial_state(2);
    let ops = witness_ops();
    let s1 = step_state(s0, Op::Issue);
    let s2 = step_state(s1, Op::Issue);
    let s3 = step_state(s2, Op::Settle { ticket: 0, generation_matches: true });
    let s4 = step_state(s3, Op::Close);
    assert(ops.len() == 5);
    assert(ops[0] == Op::Issue);
    assert(ops[1] == Op::Issue);
    assert(ops[2] == Op::Settle { ticket: 0, generation_matches: true });
    assert(ops[3] == Op::Close);
    assert(ops[4] == Op::Settle { ticket: 1, generation_matches: true });
    assert(step_succeeds(s0, Op::Issue));
    assert(step_succeeds(s1, Op::Issue));
    assert(step_succeeds(s2, Op::Settle { ticket: 0, generation_matches: true }));
    assert(step_succeeds(s3, Op::Close));
    assert(step_succeeds(s4, Op::Settle { ticket: 1, generation_matches: true }));
    assert(valid_state(s0));
    lemma_trace_settles_at_most_once(s0, ops, 0);
    lemma_trace_settles_at_most_once(s0, ops, 1);
    lemma_state_after_valid(s0, ops, 5);
}

/// Faulty settle step that guards on `ticket < next` instead of membership
/// in `out`; this is the negative control for `L-trace-once`.
pub open spec fn step_with_weak_guard(s: State, op: Op) -> StepResult {
    match op {
        Op::Settle { ticket, generation_matches } => {
            if !generation_matches {
                StepResult::Err(s, LedgerError::ForeignSession)
            } else if ticket >= s.next {
                StepResult::Err(s, LedgerError::NeverIssued)
            } else {
                StepResult::Ok(
                    State {
                        cap: s.cap,
                        next: s.next,
                        out: s.out.remove(ticket),
                        done: s.done.insert(ticket),
                        open: s.open,
                    },
                    None,
                )
            }
        },
        _ => step(s, op),
    }
}

/// Whether a step under the weakened guard succeeded.
pub open spec fn weak_guard_succeeds(s: State, op: Op) -> bool {
    match step_with_weak_guard(s, op) {
        StepResult::Ok(_, _) => true,
        StepResult::Err(_, _) => false,
    }
}

/// Faulty state transition helper for the negative control.
pub open spec fn weak_guard_state(s: State, op: Op) -> State {
    match step_with_weak_guard(s, op) {
        StepResult::Ok(s2, _) => s2,
        StepResult::Err(s2, _) => s2,
    }
}

/// Negative control: under the weakened guard the same ticket settles twice.
pub proof fn lemma_negative_control_settles_twice()
    ensures
        {
            let s0 = initial_state(2);
            let s1 = weak_guard_state(s0, Op::Issue);
            let settle = Op::Settle { ticket: 0, generation_matches: true };
            let s2 = weak_guard_state(s1, settle);
            let s3 = weak_guard_state(s2, settle);
            weak_guard_succeeds(s1, settle) && weak_guard_succeeds(s2, settle)
                && s3.done.contains(0)
                && !s3.out.contains(0)
        },
{
    broadcast use vstd::set::group_set_axioms;
    let s0 = initial_state(2);
    let s1 = weak_guard_state(s0, Op::Issue);
    let settle = Op::Settle { ticket: 0, generation_matches: true };
    let s2 = weak_guard_state(s1, settle);
    let s3 = weak_guard_state(s2, settle);
    assert(s1.next == 1);
    assert(s1.out.contains(0));
    assert(!s1.done.contains(0));
    assert(weak_guard_succeeds(s1, settle));
    vstd::set::axiom_set_remove_same(s1.out, 0);
    vstd::set::axiom_set_insert_same(s1.done, 0);
    assert(s2.done.contains(0));
    assert(!s2.out.contains(0));
    assert(!s2.done.contains(0) == false);
    assert(s2.next == 1);
    assert(weak_guard_succeeds(s2, settle));
    vstd::set::axiom_set_remove_same(s2.out, 0);
    vstd::set::axiom_set_insert_same(s2.done, 0);
    assert(s3.done.contains(0));
    assert(!s3.out.contains(0));
}


}
