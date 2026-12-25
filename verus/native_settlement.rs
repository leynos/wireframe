//! Verus proofs for the native settlement ledger's unbounded trace theorem.
//!
//! ## What is proved, and what is trusted
//!
//! This file proves properties of an **independent model** of one
//! connection's settlement ledger, not of the Rust source. The production
//! ledger is `wireframe::adapter::ledger::SettlementLedger<CAP>`, whose private
//! state is `(generation, limit, next_ordinal, slots, open)`. The abstraction
//! function α maps that state to the model as follows:
//!
//! - `cap` is `limit` (always positive and at most `CAP`);
//! - `next` is `next_ordinal` as a mathematical natural number;
//! - `out` is the set of ordinals stored in occupied `slots`;
//! - `done` is `{ ordinal | ordinal < next && ordinal ∉ out }`;
//! - `open` is the production `open` flag;
//! - a ticket's `generation_matches` flag is
//!   `ticket.generation() == ledger.generation()`.
//!
//! The model's `max_ordinal()` is `u64::MAX`; production `next_ordinal` is a
//! `u64` and `checked_add` refuses to advance past it, which is the model's
//! `Exhausted` branch.
//!
//! The link between model and production is established by:
//!
//! - the four Kani harnesses in `src/adapter/ledger/kani.rs`:
//!   `verify_issue_preserves_invariant`, `verify_settle_preserves_invariant`,
//!   `verify_close_preserves_invariant` and
//!   `verify_failed_operation_is_identity`, which check α's step for capacity
//!   three over all `u64` ordinals, capacity-3 runtime limits and independently
//!   symbolic `u64` ledger and ticket generations, including the exact issue
//!   and settle transitions, the returned ticket and the generation check;
//! - the `proptest` oracle in `src/adapter/ledger/properties.rs`, which
//!   compares production with an independent `BTreeSet` model for capacities
//!   one to sixty-four over traces of up to two hundred steps, including
//!   ordinal exhaustion;
//! - the driver fault-script tests in `tests/native_driver/`, which observe
//!   every reply context settled exactly once through the public adapter path.
//!
//! What is **not** proved: the Rust implementation's refinement of α, the
//! asynchronous driver's ownership transfer, or the atomic generation counter.
//! Those are tested as listed above and rely on the stated trusted boundaries:
//! Rust ownership and unwind semantics, Tokio's ordered stream delivery, the
//! atomic counter's distinctness and fail-closed exhaustion, and the soundness
//! of the pinned Kani and Verus releases.
//!
//! Negative control: the faulty settle step in
//! [`step_with_weak_guard`] drops both the `done` and `out` membership
//! checks and succeeds whenever `ticket < next`, so a ticket can settle twice;
//! the concrete trace `issue, settle 0, settle 0` settles ordinal zero twice
//! under that step, and `lemma_negative_control_settles_twice` exhibits it.
//! The negative-control run recorded in the ExecPlan instead removed both
//! membership checks from the production model's `step`; the proof of
//! [`lemma_trace_settles_at_most_once`] then fails because
//! `lemma_done_member_blocks_settle` can no longer discharge its
//! postcondition. Weakening only the `out` guard would not reproduce that
//! failure, because the preceding `done` check still refuses a settled ticket.

use vstd::prelude::*;

fn main() {}

verus! {
#[path = "native_settlement/model.rs"]
mod model;
#[path = "native_settlement/lemmas_step.rs"]
mod lemmas_step;
#[path = "native_settlement/lemmas_trace.rs"]
mod lemmas_trace;
#[path = "native_settlement/negative.rs"]
mod negative;

} // verus!
