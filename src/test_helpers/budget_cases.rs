//! Shared numeric cases for byte-budget admission checks.
//!
//! The per-message size cap, the aggregate message-assembly budgets, and the
//! fragment reassembly cap all decide whether a checked sum fits a limit.
//! These cases generate the four boundary relationships those checks must
//! agree on and model the expected decision once, so every check is held to
//! the same arithmetic contract without allocating payload buffers.

use std::num::NonZeroUsize;

use proptest::prelude::*;

/// The relationship a generated case holds between its sum and its limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Boundary {
    /// The sum equals the limit exactly.
    Equality,
    /// The sum is one byte past the limit.
    OneBeyond,
    /// `usize` cannot represent the sum.
    Unrepresentable,
    /// The sum is representable and within the limit.
    Headroom,
}

/// A numeric admission trial: two addends and the limit they are compared to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BudgetCase {
    /// Bytes already retained or charged.
    pub(crate) accumulated: usize,
    /// Bytes the trial would add.
    pub(crate) additional: usize,
    /// The limit the sum is compared against.
    pub(crate) limit: NonZeroUsize,
    /// The boundary relationship this case was generated to exercise.
    pub(crate) boundary: Boundary,
}

/// The decision a checked addition implies for a single limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Admission {
    /// The sum is representable and does not exceed the limit.
    Accepted {
        /// The representable sum.
        total: usize,
    },
    /// The sum is representable and exceeds the limit.
    Exceeded {
        /// The representable sum that exceeded the limit.
        attempted: usize,
    },
    /// The sum is not representable; the reported attempt is `usize::MAX`.
    Unrepresentable,
}

impl BudgetCase {
    /// The decision implied by this case's arithmetic.
    ///
    /// Computed independently of [`Self::boundary`], so a property can use the
    /// label as a self-check rather than as the expected result.
    pub(crate) const fn expected(self) -> Admission {
        expected_admission(self.accumulated, self.additional, self.limit)
    }
}

/// Model the decision a single-limit admission check must reach.
pub(crate) const fn expected_admission(
    accumulated: usize,
    additional: usize,
    limit: NonZeroUsize,
) -> Admission {
    match accumulated.checked_add(additional) {
        None => Admission::Unrepresentable,
        Some(total) if total > limit.get() => Admission::Exceeded { attempted: total },
        Some(total) => Admission::Accepted { total },
    }
}

/// Generate an admission trial at one of the four boundary relationships.
pub(crate) fn boundary_case() -> impl Strategy<Value = BudgetCase> {
    prop_oneof![
        equality_case(),
        one_beyond_case(),
        unrepresentable_case(),
        headroom_case(),
    ]
}

/// Build a limit that is always non-zero.
fn non_zero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("generated limits are non-zero")
}

/// Generate `accumulated + additional == limit`, including a limit of
/// `usize::MAX`.
fn equality_case() -> impl Strategy<Value = BudgetCase> {
    (0usize..=64, 0usize..=64, any::<bool>()).prop_map(|(headroom, additional, at_max)| {
        let total = if at_max {
            usize::MAX
        } else {
            headroom + additional + 1
        };
        BudgetCase {
            accumulated: total - additional,
            additional,
            limit: non_zero(total),
            boundary: Boundary::Equality,
        }
    })
}

/// Generate `accumulated + additional == limit + 1`, including when `limit` is
/// `usize::MAX - 1`.
fn one_beyond_case() -> impl Strategy<Value = BudgetCase> {
    (0usize..=64, 0usize..=64, any::<bool>()).prop_map(|(additional, headroom, at_max)| {
        let limit = if at_max {
            usize::MAX - 1
        } else {
            additional + headroom + 1
        };
        BudgetCase {
            accumulated: limit + 1 - additional,
            additional,
            limit: non_zero(limit),
            boundary: Boundary::OneBeyond,
        }
    })
}

/// Generate a sum that `usize` cannot represent.
fn unrepresentable_case() -> impl Strategy<Value = BudgetCase> {
    (1usize..=64, prop_oneof![1usize..=128, Just(usize::MAX)]).prop_map(|(additional, limit)| {
        BudgetCase {
            accumulated: usize::MAX - (additional - 1),
            additional,
            limit: non_zero(limit),
            boundary: Boundary::Unrepresentable,
        }
    })
}

/// Generate a representable sum strictly below the limit.
fn headroom_case() -> impl Strategy<Value = BudgetCase> {
    (0usize..=64, 0usize..=64, 1usize..=128).prop_map(|(accumulated, additional, headroom)| {
        BudgetCase {
            accumulated,
            additional,
            limit: non_zero(accumulated + additional + headroom),
            boundary: Boundary::Headroom,
        }
    })
}

proptest! {
    /// The generated labels agree with the independent oracle.
    #[test]
    fn boundary_labels_match_the_oracle(case in boundary_case()) {
        match (case.boundary, case.expected()) {
            (Boundary::Equality, Admission::Accepted { total }) => {
                prop_assert_eq!(
                    total,
                    case.limit.get(),
                    "an equality case must sum to its limit"
                );
            }
            (Boundary::OneBeyond, Admission::Exceeded { attempted }) => {
                prop_assert_eq!(
                    attempted,
                    case.limit.get() + 1,
                    "a one-beyond case must sum one past its limit"
                );
            }
            (Boundary::Unrepresentable, Admission::Unrepresentable) => {}
            (Boundary::Headroom, Admission::Accepted { total }) => {
                prop_assert!(
                    total < case.limit.get(),
                    "a headroom case must stay inside its limit"
                );
            }
            (boundary, admission) => prop_assert!(
                false,
                "case labelled {boundary:?} produced {admission:?}"
            ),
        }
    }
}
