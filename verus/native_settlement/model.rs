//! Abstract model of the native settlement ledger and its step relation.
//!
//! Define valid states, operation results and execution over finite traces.
//! The step and trace lemmas use this specification independently of Rust I/O.

use vstd::prelude::*;

verus! {
/// Largest ordinal production can issue.
pub open spec fn max_ordinal() -> nat { 18446744073709551615 }

/// Abstract ledger state.
pub struct State {
    /// Positive pending-operation capacity.
    pub cap: nat,
    /// Next ordinal to issue.
    pub next: nat,
    /// Issued and not yet settled ordinals.
    pub out: Set<nat>,
    /// Settled ordinals.
    pub done: Set<nat>,
    /// Whether new issues are accepted.
    pub open: bool,
}

/// Failure classes of one ledger operation.
pub enum LedgerError {
    /// The ledger is closed.
    Closed,
    /// Every pending slot is occupied.
    Saturated,
    /// The ordinal space is exhausted.
    Exhausted,
    /// The ticket was never issued.
    NeverIssued,
    /// The ticket was already settled.
    AlreadySettled,
    /// The ticket belongs to another generation.
    ForeignSession,
}

/// One abstract operation.
pub enum Op {
    /// Issue the next ordinal.
    Issue,
    /// Settle a ticket of ordinal `ticket`; `generation_matches` abstracts the
    /// production generation comparison.
    Settle { ticket: nat, generation_matches: bool },
    /// Stop accepting new issues.
    Close,
}

/// Result of one abstract step; the state is returned on both success and
/// failure, so a failing operation is explicitly the identity on state.
pub enum StepResult {
    /// Success, with the new state and an optional issued ticket.
    Ok(State, Option<nat>),
    /// Failure, with the unchanged state and its error class.
    Err(State, LedgerError),
}

/// Initial model state for a positive capacity.
pub open spec fn initial_state(cap: nat) -> State {
    State {
        cap,
        next: 0,
        out: Set::empty(),
        done: Set::empty(),
        open: true,
    }
}

/// The three invariants of the verification plan.
pub open spec fn valid_state(s: State) -> bool {
    s.cap >= 1
        && s.next <= max_ordinal()
        && s.out.finite()
        && s.done.finite()
        && s.out.len() <= s.cap
        && (forall|t: nat| #![auto] s.out.contains(t) ==> t < s.next && !s.done.contains(t))
        && (forall|t: nat| #![auto] s.done.contains(t) ==> t < s.next)
        && (forall|t: nat| #![auto] t < s.next ==> s.out.contains(t) || s.done.contains(t))
}

/// One abstract operation returning the resulting state either way.
pub open spec fn step(s: State, op: Op) -> StepResult {
    match op {
        Op::Issue => {
            if !s.open {
                StepResult::Err(s, LedgerError::Closed)
            } else if s.out.len() >= s.cap {
                StepResult::Err(s, LedgerError::Saturated)
            } else if s.next >= max_ordinal() {
                StepResult::Err(s, LedgerError::Exhausted)
            } else {
                let next = s.next;
                StepResult::Ok(
                    State {
                        cap: s.cap,
                        next: next + 1,
                        out: s.out.insert(next),
                        done: s.done,
                        open: s.open,
                    },
                    Some(next),
                )
            }
        },
        Op::Settle { ticket, generation_matches } => {
            if !generation_matches {
                StepResult::Err(s, LedgerError::ForeignSession)
            } else if ticket >= s.next {
                StepResult::Err(s, LedgerError::NeverIssued)
            } else if s.done.contains(ticket) {
                StepResult::Err(s, LedgerError::AlreadySettled)
            } else if s.out.contains(ticket) {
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
            } else {
                StepResult::Err(s, LedgerError::AlreadySettled)
            }
        },
        Op::Close => {
            StepResult::Ok(
                State {
                    cap: s.cap,
                    next: s.next,
                    out: s.out,
                    done: s.done,
                    open: false,
                },
                None,
            )
        },
    }
}

/// Whether one step succeeded.
pub open spec fn step_succeeds(s: State, op: Op) -> bool {
    match step(s, op) {
        StepResult::Ok(_, _) => true,
        StepResult::Err(_, _) => false,
    }
}

/// The state reached by one step, whether it succeeded or failed.
pub open spec fn step_state(s: State, op: Op) -> State {
    match step(s, op) {
        StepResult::Ok(s2, _) => s2,
        StepResult::Err(s2, _) => s2,
    }
}

/// The state after the first `steps` operations of `ops`.
pub open spec fn state_after(s: State, ops: Seq<Op>, steps: nat) -> State
    decreases steps,
{
    if steps == 0 || ops.len() == 0 {
        s
    } else {
        state_after(step_state(s, ops[0]), ops.drop_first(), (steps - 1) as nat)
    }
}

/// Whether `op` is a settle of `ticket`.
pub open spec fn is_settle_of(op: Op, ticket: nat) -> bool {
    match op {
        Op::Settle { ticket: other, generation_matches: _ } => other == ticket,
        _ => false,
    }
}

/// Whether `op` is an issue.
pub open spec fn is_issue(op: Op) -> bool {
    match op {
        Op::Issue => true,
        _ => false,
    }
}

/// Whether `op` is a close.
pub open spec fn is_close(op: Op) -> bool {
    match op {
        Op::Close => true,
        _ => false,
    }
}

/// How many times `ticket` settles successfully along `ops` from `s`.
pub open spec fn count_settles(s: State, ops: Seq<Op>, ticket: nat) -> nat
    decreases ops.len(),
{
    if ops.len() == 0 {
        0
    } else {
        let op = ops[0];
        let here: nat = if is_settle_of(op, ticket) && step_succeeds(s, op) { 1 } else { 0 };
        here + count_settles(step_state(s, op), ops.drop_first(), ticket)
    }
}


}
