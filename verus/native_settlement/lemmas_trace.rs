//! Trace lemmas for the native settlement model.
//!
//! Lift single-step invariants to finite operation sequences and show why
//! a settled ticket cannot settle again later in the same trace.

use super::lemmas_step::{lemma_close_sets_closed, lemma_insert_member, lemma_issue_closed_unchanged, lemma_state_after_step, lemma_state_after_valid, lemma_step_preserves_invariants};
use super::model::{LedgerError, Op, State, StepResult, count_settles, is_close, is_issue, is_settle_of, max_ordinal, state_after, step, step_state, step_succeeds, valid_state};
use vstd::prelude::*;

verus! {
/// **L-trace-once, helper.** A settled ticket is in `done`.
pub proof fn lemma_successful_settle_adds_done(s: State, op: Op, ticket: nat)
    requires
        valid_state(s),
        is_settle_of(op, ticket),
        step_succeeds(s, op),
    ensures
        step_state(s, op).done.contains(ticket),
{
    match op {
        Op::Settle { ticket: other, generation_matches } => {
            if other != ticket {
            } else {
                if !generation_matches {
                } else if ticket >= s.next {
                } else if s.done.contains(ticket) {
                } else if s.out.contains(ticket) {
                    broadcast use vstd::set::group_set_axioms;
                    lemma_insert_member(s.done, ticket, ticket);
                } else {
                }
            }
        },
        _ => {
        },
    }
}

/// **L-trace-once, helper.** `done` never shrinks.
pub proof fn lemma_done_monotone(s: State, op: Op)
    requires
        valid_state(s),
    ensures
        s.done.subset_of(step_state(s, op).done),
{
    match op {
        Op::Issue => {
            if !s.open {
            } else if s.out.len() >= s.cap {
            } else if s.next >= max_ordinal() {
            } else {
            }
        },
        Op::Settle { ticket, generation_matches } => {
            if !generation_matches {
            } else if ticket >= s.next {
            } else if s.done.contains(ticket) {
            } else if s.out.contains(ticket) {
                broadcast use vstd::set::group_set_axioms;
                assert forall|t: nat| #![auto] s.done.contains(t) implies step_state(
                    s,
                    Op::Settle { ticket, generation_matches: true },
                ).done.contains(t) by {
                    lemma_insert_member(s.done, ticket, t);
                }
            } else {
            }
        },
        Op::Close => {
        },
    }
}

/// **L-trace-once, helper.** A closed ticket cannot settle again.
pub proof fn lemma_done_member_blocks_settle(s: State, ticket: nat, generation_matches: bool)
    requires
        valid_state(s),
        s.done.contains(ticket),
    ensures
        !step_succeeds(s, Op::Settle { ticket, generation_matches }),
{
    if !generation_matches {
    } else if ticket >= s.next {
    } else if s.done.contains(ticket) {
    } else if s.out.contains(ticket) {
    } else {
    }
}

/// **L-trace-once, helper.** A state whose `done` contains `ticket` never
/// settles it again along any remaining trace.
pub proof fn lemma_no_settle_after_done(s: State, ops: Seq<Op>, ticket: nat)
    requires
        valid_state(s),
        s.done.contains(ticket),
    ensures
        count_settles(s, ops, ticket) == 0,
    decreases ops.len(),
{
    if ops.len() == 0 {
    } else {
        let op = ops[0];
        lemma_done_member_blocks_settle(s, ticket, match op {
            Op::Settle { ticket: _, generation_matches } => generation_matches,
            _ => true,
        });
        lemma_step_preserves_invariants(s, op);
        lemma_done_monotone(s, op);
        let s2 = step_state(s, op);
        assert(s2.done.contains(ticket));
        lemma_no_settle_after_done(s2, ops.drop_first(), ticket);
        if is_settle_of(op, ticket) {
            assert(!step_succeeds(s, op));
        }
    }
}

/// **L-trace-once.** Over any finite trace from a valid state, each ticket
/// settles successfully at most once.
pub proof fn lemma_trace_settles_at_most_once(s: State, ops: Seq<Op>, ticket: nat)
    requires
        valid_state(s),
    ensures
        count_settles(s, ops, ticket) <= 1,
    decreases ops.len(),
{
    if ops.len() == 0 {
    } else {
        let op = ops[0];
        lemma_step_preserves_invariants(s, op);
        let s2 = step_state(s, op);
        if is_settle_of(op, ticket) && step_succeeds(s, op) {
            lemma_successful_settle_adds_done(s, op, ticket);
            lemma_no_settle_after_done(s2, ops.drop_first(), ticket);
        } else {
            lemma_trace_settles_at_most_once(s2, ops.drop_first(), ticket);
        }
    }
}

/// **L-no-issue-after-close, helper.** Once closed, the ledger stays closed.
pub proof fn lemma_closed_at(s: State, ops: Seq<Op>, close_index: int, index: int)
    requires
        valid_state(s),
        0 <= close_index < index <= ops.len(),
        is_close(ops[close_index]),
    ensures
        !state_after(s, ops, index as nat).open,
    decreases index,
{
    if index == close_index + 1 {
        lemma_state_after_valid(s, ops, close_index as nat);
        lemma_state_after_step(s, ops, close_index);
        lemma_close_sets_closed(state_after(s, ops, close_index as nat), ops[close_index]);
    } else {
        lemma_closed_at(s, ops, close_index, index - 1);
        lemma_state_after_valid(s, ops, (index - 1) as nat);
        lemma_state_after_step(s, ops, index - 1);
        lemma_closed_stays_closed(
            state_after(s, ops, (index - 1) as nat),
            ops[index - 1],
        );
    }
}

/// **L-no-issue-after-close.** Every issue after a close fails with `Closed`.
pub proof fn lemma_no_issue_after_close(
    s: State,
    ops: Seq<Op>,
    close_index: int,
    issue_index: int,
)
    requires
        valid_state(s),
        0 <= close_index < issue_index < ops.len(),
        is_close(ops[close_index]),
        is_issue(ops[issue_index]),
    ensures
        step(state_after(s, ops, issue_index as nat), ops[issue_index])
            == StepResult::Err(state_after(s, ops, issue_index as nat), LedgerError::Closed),
{
    lemma_state_after_valid(s, ops, issue_index as nat);
    lemma_closed_at(s, ops, close_index, issue_index);
    lemma_issue_closed_unchanged(state_after(s, ops, issue_index as nat));
}

/// Helper: `open == false` survives one step.
pub proof fn lemma_closed_stays_closed(s: State, op: Op)
    requires
        valid_state(s),
        !s.open,
    ensures
        !step_state(s, op).open,
{
    lemma_close_sets_closed(s, op);
}

/// **L-drain-total.** A closed, empty ledger has settled every issued ticket.
pub proof fn lemma_drain_total(s: State)
    requires
        valid_state(s),
        !s.open,
        s.out.len() == 0,
    ensures
        forall|t: nat| t < s.next ==> s.done.contains(t),
{
    broadcast use vstd::set::group_set_axioms;
    assert forall|t: nat| t < s.next implies s.done.contains(t) by {
        if s.out.contains(t) {
            vstd::set::axiom_set_contains_len(s.out, t);
            assert(false);
        }
        assert(s.out.contains(t) || s.done.contains(t));
    }
}


}
