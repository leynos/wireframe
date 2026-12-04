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
        equality_or_beyond_case(),
        unrepresentable_case(),
        headroom_case(),
        near_max_additional_equality_case(),
        near_max_additional_overflow_case(),
        near_max_additional_headroom_case(),
        both_near_max_unrepresentable_case(),
    ]
}

/// Build a limit that is always non-zero.
fn non_zero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("generated limits are non-zero")
}

/// Build a case whose sum sits `distance` bytes past its limit.
///
/// The caller guarantees that both subtractions are representable.
fn case_at_sum(sum: usize, additional: usize, distance: usize, boundary: Boundary) -> BudgetCase {
    BudgetCase {
        accumulated: sum - additional,
        additional,
        limit: non_zero(sum - distance),
        boundary,
    }
}

/// Generate a sum exactly at the limit or one byte past it, including at the
/// top of `usize`.
fn equality_or_beyond_case() -> impl Strategy<Value = BudgetCase> {
    (0usize..=64, 0usize..=1, 0usize..=64, any::<bool>()).prop_map(
        |(additional, distance, headroom, at_max)| {
            let sum = if at_max {
                usize::MAX
            } else {
                additional + distance + headroom + 1
            };
            let boundary = if distance == 0 {
                Boundary::Equality
            } else {
                Boundary::OneBeyond
            };
            case_at_sum(sum, additional, distance, boundary)
        },
    )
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

/// Generate a near-maximum addend whose sum exactly reaches the maximum limit.
///
/// The removed size-limit property generated both operands near the top of the
/// range. These three generators keep that coverage for the addend without
/// duplicating the general generator.
fn near_max_additional_equality_case() -> impl Strategy<Value = BudgetCase> {
    (0usize..=3).prop_map(|offset| BudgetCase {
        accumulated: offset,
        additional: usize::MAX - offset,
        limit: NonZeroUsize::MAX,
        boundary: Boundary::Equality,
    })
}

/// Generate a near-maximum addend whose sum is unrepresentable.
fn near_max_additional_overflow_case() -> impl Strategy<Value = BudgetCase> {
    (0usize..=3, prop_oneof![1usize..=8, Just(usize::MAX)]).prop_map(|(offset, limit)| BudgetCase {
        accumulated: offset + 1,
        additional: usize::MAX - offset,
        limit: non_zero(limit),
        boundary: Boundary::Unrepresentable,
    })
}

/// Generate a near-maximum addend with a little representable headroom.
fn near_max_additional_headroom_case() -> impl Strategy<Value = BudgetCase> {
    (0usize..=3, 1usize..=3).prop_map(|(offset, headroom)| BudgetCase {
        accumulated: offset,
        additional: usize::MAX - offset - headroom,
        limit: NonZeroUsize::MAX,
        boundary: Boundary::Headroom,
    })
}

/// Generate both operands near `usize::MAX`, which cannot be represented.
///
/// The removed independent generators could draw both lengths from the top of
/// the range at once. Their sum always overflows, so this is the only class
/// that can arise from two large operands.
fn both_near_max_unrepresentable_case() -> impl Strategy<Value = BudgetCase> {
    (
        0usize..=3,
        0usize..=3,
        prop_oneof![1usize..=8, Just(usize::MAX)],
    )
        .prop_map(
            |(accumulated_offset, additional_offset, limit)| BudgetCase {
                accumulated: usize::MAX - accumulated_offset,
                additional: usize::MAX - additional_offset,
                limit: non_zero(limit),
                boundary: Boundary::Unrepresentable,
            },
        )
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
