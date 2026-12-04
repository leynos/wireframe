//! Unit and property tests for reassembly budget admission arithmetic.
//!
//! `add_bytes` is the fragment-reassembly counterpart of the message
//! assembler's aggregate check. It must accept a representable total within
//! the cap, reject one byte beyond it, and reject an unrepresentable total
//! even when the cap is `usize::MAX`. The shared boundary oracle drives the
//! same cases as the other checks.

use std::num::NonZeroUsize;

use proptest::prelude::*;

use super::budget::ReassemblyBudget;
use crate::{
    fragment::ReassemblyError,
    test_helpers::budget_cases::{Admission, boundary_case},
};

/// Build a limit that is always non-zero.
fn non_zero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("test limits are non-zero")
}

/// Build a budget with only the aggregate byte cap configured.
fn budget_with_limit(limit: NonZeroUsize) -> ReassemblyBudget {
    ReassemblyBudget::new(non_zero(usize::MAX), None, Some(limit))
}

proptest! {
    /// `add_bytes` agrees with the shared checked-addition oracle and leaves
    /// the counter untouched when it refuses.
    #[test]
    fn add_bytes_follows_the_shared_boundary_oracle(case in boundary_case()) {
        let mut budget = budget_with_limit(case.limit);
        budget.seed_buffered_bytes(case.accumulated);
        let outcome = budget.add_bytes(case.additional);
        match case.expected() {
            Admission::Accepted { total } => {
                prop_assert_eq!(outcome, Ok(()));
                prop_assert_eq!(budget.buffered_bytes(), total);
            }
            Admission::Exceeded { attempted } => {
                prop_assert_eq!(
                    outcome,
                    Err(ReassemblyError::AggregateBufferCapExceeded {
                        attempted,
                        limit: case.limit,
                    })
                );
                prop_assert_eq!(budget.buffered_bytes(), case.accumulated);
            }
            Admission::Unrepresentable => {
                prop_assert_eq!(
                    outcome,
                    Err(ReassemblyError::AggregateBufferCapExceeded {
                        attempted: usize::MAX,
                        limit: case.limit,
                    })
                );
                prop_assert_eq!(budget.buffered_bytes(), case.accumulated);
            }
        }
    }

    /// With no aggregate cap, any representable total is admitted and only an
    /// unrepresentable total fails closed.
    #[test]
    fn unbounded_add_bytes_fails_closed_only_on_overflow(case in boundary_case()) {
        let mut budget = ReassemblyBudget::new(non_zero(usize::MAX), None, None);
        budget.seed_buffered_bytes(case.accumulated);
        let outcome = budget.add_bytes(case.additional);
        match case.expected() {
            Admission::Unrepresentable => {
                prop_assert_eq!(
                    outcome,
                    Err(ReassemblyError::AggregateBufferCapExceeded {
                        attempted: usize::MAX,
                        limit: NonZeroUsize::MAX,
                    })
                );
                prop_assert_eq!(budget.buffered_bytes(), case.accumulated);
            }
            Admission::Accepted { total } | Admission::Exceeded { attempted: total } => {
                prop_assert_eq!(outcome, Ok(()));
                prop_assert_eq!(budget.buffered_bytes(), total);
            }
        }
    }
}
