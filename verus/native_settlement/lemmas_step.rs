//! Step and state-after lemmas for the native settlement model.
//!
//! Establish that individual operations preserve valid ledger states.
//! The trace proofs use these facts to reason about successive prefixes.

use super::model::{LedgerError, Op, State, StepResult, max_ordinal, state_after, step, step_state, step_succeeds, valid_state};
use vstd::prelude::*;

verus! {
/// Membership in `out.insert(a)`: either the inserted value or prior member.
pub proof fn lemma_insert_member(s: Set<nat>, a: nat, t: nat)
    ensures
        s.insert(a).contains(t) <==> (t == a || s.contains(t)),
{
    broadcast use vstd::set::group_set_axioms;
}

/// Membership in `out.remove(a)` for a different value.
pub proof fn lemma_remove_member(s: Set<nat>, a: nat, t: nat)
    requires
        t != a,
    ensures
        s.remove(a).contains(t) <==> s.contains(t),
{
    broadcast use vstd::set::group_set_axioms;
}

/// A closed ledger refuses every issue unchanged.
pub proof fn lemma_issue_closed_unchanged(s: State)
    requires
        valid_state(s),
        !s.open,
    ensures
        step(s, Op::Issue) == StepResult::Err(s, LedgerError::Closed),
{
}

/// **L-step, issue branch.** A successful issue preserves all invariants.
pub proof fn lemma_issue_preserves(s: State)
    requires
        valid_state(s),
        s.open,
        s.out.len() < s.cap,
        s.next < max_ordinal(),
    ensures
        valid_state(step_state(s, Op::Issue)),
{
    broadcast use vstd::set::group_set_axioms;
    let next = s.next;
    let s2 = step_state(s, Op::Issue);
    assert(s2 == State {
        cap: s.cap,
        next: next + 1,
        out: s.out.insert(next),
        done: s.done,
        open: s.open,
    });
    assert(s2.out.finite());
    assert(s2.done.finite());
    lemma_fresh_ticket(s);
    vstd::set::axiom_set_insert_len(s.out, next);
    assert(s2.out.len() == s.out.len() + 1);
    assert(s2.out.len() <= s2.cap);
    assert forall|t: nat| s2.out.contains(t) implies t < s2.next && !s2.done.contains(t) by {
        lemma_insert_member(s.out, next, t);
        if t == next {
            assert(!s.done.contains(next)) by {
                if s.done.contains(next) {
                    assert(next < s.next);
                }
            }
        } else {
            assert(s.out.contains(t));
        }
    }
    assert forall|t: nat| s2.done.contains(t) implies t < s2.next by {
        assert(s.done.contains(t));
    }
    assert forall|t: nat| t < s2.next implies s2.out.contains(t) || s2.done.contains(t) by {
        if t < next {
            assert(s.out.contains(t) || s.done.contains(t));
            if s.out.contains(t) {
                lemma_insert_member(s.out, next, t);
            }
        } else {
            assert(t == next);
            lemma_insert_member(s.out, next, t);
        }
    }
}

/// **L-step, settle branch.** A successful settle preserves all invariants.
pub proof fn lemma_settle_preserves(s: State, ticket: nat)
    requires
        valid_state(s),
        ticket < s.next,
        !s.done.contains(ticket),
        s.out.contains(ticket),
    ensures
        valid_state(step_state(s, Op::Settle { ticket, generation_matches: true })),
{
    broadcast use vstd::set::group_set_axioms;
    let s2 = step_state(s, Op::Settle { ticket, generation_matches: true });
    assert(s2 == State {
        cap: s.cap,
        next: s.next,
        out: s.out.remove(ticket),
        done: s.done.insert(ticket),
        open: s.open,
    });
    assert(s2.out.finite());
    assert(s2.done.finite());
    vstd::set::axiom_set_remove_len(s.out, ticket);
    assert(s2.out.len() <= s.out.len());
    assert(s2.out.len() <= s2.cap);
    assert forall|t: nat| s2.out.contains(t) implies t < s2.next && !s2.done.contains(t) by {
        if t == ticket {
            lemma_insert_member(s.done, ticket, ticket);
            assert(s2.done.contains(ticket));
        } else {
            lemma_remove_member(s.out, ticket, t);
            lemma_insert_member(s.done, ticket, t);
            assert(s.out.contains(t));
            assert(t < s.next);
            assert(!s.done.contains(t));
        }
    }
    assert forall|t: nat| s2.done.contains(t) implies t < s2.next by {
        lemma_insert_member(s.done, ticket, t);
        if t == ticket {
        } else {
            assert(s.done.contains(t));
        }
    }
    assert forall|t: nat| t < s2.next implies s2.out.contains(t) || s2.done.contains(t) by {
        if t == ticket {
            lemma_insert_member(s.done, ticket, t);
        } else if s.out.contains(t) {
            lemma_remove_member(s.out, ticket, t);
            assert(s2.out.contains(t));
        } else {
            assert(s.done.contains(t));
            lemma_insert_member(s.done, ticket, t);
            assert(s2.done.contains(t));
        }
    }
}

/// **L-step.** Every operation preserves the invariants, and a failing
/// operation leaves the state unchanged.
pub proof fn lemma_step_preserves_invariants(s: State, op: Op)
    requires
        valid_state(s),
    ensures
        match step(s, op) {
            StepResult::Ok(s2, _) => valid_state(s2),
            StepResult::Err(s2, _) => s2 == s && valid_state(s2),
        },
{
    match op {
        Op::Issue => {
            if !s.open {
            } else if s.out.len() >= s.cap {
            } else if s.next >= max_ordinal() {
            } else {
                lemma_issue_preserves(s);
            }
        },
        Op::Settle { ticket, generation_matches } => {
            if !generation_matches {
            } else if ticket >= s.next {
            } else if s.done.contains(ticket) {
            } else if s.out.contains(ticket) {
                lemma_settle_preserves(s, ticket);
            } else {
            }
        },
        Op::Close => {
        },
    }
}

/// **L-fresh.** The next ordinal is in neither set.
pub proof fn lemma_fresh_ticket(s: State)
    requires
        valid_state(s),
    ensures
        !s.out.contains(s.next),
        !s.done.contains(s.next),
{
    if s.out.contains(s.next) {
        assert(s.next < s.next);
    }
    if s.done.contains(s.next) {
        assert(s.next < s.next);
    }
}

/// **L-fresh**, stated on the step result.
pub proof fn lemma_issue_returns_fresh_ticket(s: State)
    requires
        valid_state(s),
        step_succeeds(s, Op::Issue),
    ensures
        match step(s, Op::Issue) {
            StepResult::Ok(s2, Some(ticket)) => {
                ticket == s.next
                    && !s.out.contains(ticket)
                    && !s.done.contains(ticket)
                    && s2.out.contains(ticket)
                    && !s2.done.contains(ticket)
            },
            _ => false,
        },
{
    lemma_fresh_ticket(s);
    broadcast use vstd::set::group_set_axioms;
    let ticket = s.next;
    lemma_insert_member(s.out, ticket, ticket);
}

/// **L-no-issue-after-close**, single step: closing sets `open` false.
pub proof fn lemma_close_sets_closed(s: State, op: Op)
    requires
        valid_state(s),
    ensures
        !step_state(s, Op::Close).open,
        !s.open ==> !step_state(s, op).open,
{
    match op {
        Op::Issue => {
            if !s.open {
            }
        },
        Op::Settle { ticket, generation_matches } => {
            if !s.open {
                if !generation_matches {
                } else if ticket >= s.next {
                } else if s.done.contains(ticket) {
                } else if s.out.contains(ticket) {
                } else {
                }
            }
        },
        Op::Close => {
        },
    }
}

/// **L-step on a trace.** Every reachable state satisfies the invariants.
pub proof fn lemma_state_after_valid(s: State, ops: Seq<Op>, steps: nat)
    requires
        valid_state(s),
        steps <= ops.len(),
    ensures
        valid_state(state_after(s, ops, steps)),
    decreases steps,
{
    if steps == 0 || ops.len() == 0 {
    } else {
        lemma_step_preserves_invariants(s, ops[0]);
        lemma_state_after_valid(step_state(s, ops[0]), ops.drop_first(), (steps - 1) as nat);
    }
}

/// The state after `index + 1` steps is one step from the state after
/// `index`.
pub proof fn lemma_state_after_step(s: State, ops: Seq<Op>, index: int)
    requires
        0 <= index < ops.len(),
    ensures
        step_state(state_after(s, ops, index as nat), ops[index])
            == state_after(s, ops, (index + 1) as nat),
    decreases index,
{
    broadcast use vstd::seq::group_seq_axioms;
    if index == 0 {
        assert(ops.len() > 0);
        reveal_with_fuel(state_after, 2);
        assert(state_after(s, ops, 0) == s);
        assert(state_after(s, ops, 1) == step_state(s, ops[0]));
    } else {
        let s1 = step_state(s, ops[0]);
        let rest = ops.drop_first();
        lemma_state_after_step(s1, rest, index - 1);
        assert(rest[index - 1] == ops[index]);
        assert(state_after(s, ops, index as nat) == state_after(s1, rest, (index - 1) as nat));
        assert(state_after(s, ops, (index + 1) as nat) == state_after(s1, rest, index as nat));
    }
}


}
