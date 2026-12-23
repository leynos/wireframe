//! Checked aggregate-admission arithmetic tests (issue #991).
//!
//! These cover the numeric contract shared by the per-message, aggregate and
//! reassembly checks: equality is admitted, one byte beyond is rejected, and
//! an unrepresentable total is rejected even at `usize::MAX`. The
//! configuration matrix names both budget dimensions; the shared oracle
//! drives arbitrary cases.

use std::num::NonZeroUsize;

use proptest::prelude::*;
use rstest::rstest;

use crate::{
    message_assembler::{
        MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        MessageAssemblyError,
        MessageKey,
        budget::{
            AggregateBudgets,
            check_aggregate_budgets,
            check_size_limit,
            checked_charged_total,
            checked_first_frame_charge,
        },
    },
    test_helpers::budget_cases::{Admission, boundary_case},
};

include!("../../tests/support/non_zero.rs");

// =============================================================================
// Checked-arithmetic helpers
// =============================================================================

#[test]
fn checked_charged_total_stops_at_the_representable_maximum() {
    assert_eq!(
        checked_charged_total(usize::MAX - MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES, 1),
        Some(usize::MAX),
        "one entry's charge may reach usize::MAX exactly"
    );
    assert_eq!(
        checked_charged_total(usize::MAX - MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 1, 1),
        None,
        "one byte past the maximum is unrepresentable"
    );
}

#[test]
fn checked_charged_total_rejects_an_unrepresentable_entry_product() {
    assert_eq!(
        checked_charged_total(0, usize::MAX),
        None,
        "the per-entry multiplication itself can overflow"
    );
}

#[test]
fn checked_first_frame_charge_stops_at_the_representable_maximum() {
    assert_eq!(
        checked_first_frame_charge(
            usize::MAX - 2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
            MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        ),
        Some(usize::MAX),
        "metadata, body, and overhead may reach usize::MAX exactly"
    );
    assert_eq!(
        checked_first_frame_charge(
            usize::MAX - 2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 1,
            MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        ),
        None,
        "one byte past the maximum is unrepresentable"
    );
    assert_eq!(
        checked_first_frame_charge(usize::MAX, 1),
        None,
        "the metadata and body addition itself can overflow"
    );
}

// =============================================================================
// Aggregate configuration matrix
// =============================================================================

/// Which optional aggregate limits a trial configures.
#[derive(Clone, Copy, Debug)]
enum AggregateConfig {
    /// No aggregate limit.
    None,
    /// A connection limit only.
    Connection,
    /// An in-flight limit only.
    InFlight,
    /// Both limits, each set to the same value.
    Both,
}

impl AggregateConfig {
    /// The budgets this configuration installs at `limit`.
    const fn budgets(self, limit: NonZeroUsize) -> AggregateBudgets {
        AggregateBudgets {
            connection: match self {
                Self::Connection | Self::Both => Some(limit),
                Self::None | Self::InFlight => None,
            },
            in_flight: match self {
                Self::InFlight | Self::Both => Some(limit),
                Self::None | Self::Connection => None,
            },
        }
    }

    /// The error a refusal reports under this configuration.
    ///
    /// The connection budget is reported first when both are configured; with
    /// no budget, an unrepresentable total fails closed against
    /// `NonZeroUsize::MAX`.
    const fn exceeded(
        self,
        key: MessageKey,
        attempted: usize,
        limit: NonZeroUsize,
    ) -> MessageAssemblyError {
        match self {
            Self::InFlight => MessageAssemblyError::InFlightBudgetExceeded {
                key,
                attempted,
                limit,
            },
            Self::None => MessageAssemblyError::ConnectionBudgetExceeded {
                key,
                attempted,
                limit: NonZeroUsize::MAX,
            },
            Self::Connection | Self::Both => MessageAssemblyError::ConnectionBudgetExceeded {
                key,
                attempted,
                limit,
            },
        }
    }
}

#[rstest]
#[case::none(AggregateConfig::None)]
#[case::connection(AggregateConfig::Connection)]
#[case::in_flight(AggregateConfig::InFlight)]
#[case::both(AggregateConfig::Both)]
fn aggregate_admits_a_total_equal_to_the_limit(#[case] config: AggregateConfig) {
    let limit = nz!(128);
    let budgets = config.budgets(limit);
    let outcome = check_aggregate_budgets(MessageKey(1), 100, 28, &budgets);
    assert_eq!(
        outcome,
        Ok(()),
        "a total equal to the limit is admitted: {config:?}"
    );
}

#[rstest]
#[case::connection(AggregateConfig::Connection)]
#[case::in_flight(AggregateConfig::InFlight)]
#[case::both(AggregateConfig::Both)]
fn aggregate_rejects_one_byte_beyond_the_limit(#[case] config: AggregateConfig) {
    let limit = nz!(128);
    let budgets = config.budgets(limit);
    let err = check_aggregate_budgets(MessageKey(1), 100, 29, &budgets)
        .expect_err("one byte past the limit is rejected");
    assert_eq!(
        err,
        config.exceeded(MessageKey(1), 129, limit),
        "the report names the sum that crossed the limit: {config:?}"
    );
}

#[rstest]
#[case::none(AggregateConfig::None)]
#[case::connection(AggregateConfig::Connection)]
#[case::in_flight(AggregateConfig::InFlight)]
#[case::both(AggregateConfig::Both)]
fn aggregate_rejects_unrepresentable_totals_at_a_max_limit(#[case] config: AggregateConfig) {
    let limit = nz!(usize::MAX);
    let budgets = config.budgets(limit);
    let err = check_aggregate_budgets(MessageKey(1), usize::MAX, 1, &budgets)
        .expect_err("an unrepresentable total is rejected even at the maximum limit");
    assert_eq!(
        err,
        config.exceeded(MessageKey(1), usize::MAX, limit),
        "an overflow is never saturated into the limit: {config:?}"
    );
}

/// Which aggregate budget is reported when both are configured.
#[derive(Clone, Copy, Debug)]
enum ReportedBudget {
    /// The connection budget.
    Connection,
    /// The in-flight assembly budget.
    InFlight,
}

impl ReportedBudget {
    /// The error this budget reports for `key` and `attempted`.
    const fn error(
        self,
        key: MessageKey,
        attempted: usize,
        limit: NonZeroUsize,
    ) -> MessageAssemblyError {
        match self {
            Self::Connection => MessageAssemblyError::ConnectionBudgetExceeded {
                key,
                attempted,
                limit,
            },
            Self::InFlight => MessageAssemblyError::InFlightBudgetExceeded {
                key,
                attempted,
                limit,
            },
        }
    }
}

/// A limit wider than the charge used by the precedence cases.
const WIDER_LIMIT: NonZeroUsize = match NonZeroUsize::new(20) {
    Some(limit) => limit,
    None => panic!("twenty is non-zero"),
};

/// A connection limit that the precedence charge still exceeds.
const CONNECTION_LIMIT: NonZeroUsize = match NonZeroUsize::new(10) {
    Some(limit) => limit,
    None => panic!("ten is non-zero"),
};

/// An in-flight limit tighter than [`CONNECTION_LIMIT`] and the charge.
const TIGHTER_LIMIT: NonZeroUsize = match NonZeroUsize::new(5) {
    Some(limit) => limit,
    None => panic!("five is non-zero"),
};

#[rstest]
#[case::connection_first(
    NonZeroUsize::MIN,
    NonZeroUsize::MIN,
    ReportedBudget::Connection,
    NonZeroUsize::MIN
)]
#[case::in_flight_only(
    WIDER_LIMIT,
    NonZeroUsize::MIN,
    ReportedBudget::InFlight,
    NonZeroUsize::MIN
)]
#[case::both_exceeded_in_flight_tighter(
    CONNECTION_LIMIT,
    TIGHTER_LIMIT,
    ReportedBudget::Connection,
    CONNECTION_LIMIT
)]
fn aggregate_reports_the_documented_precedence(
    #[case] connection_limit: NonZeroUsize,
    #[case] in_flight_limit: NonZeroUsize,
    #[case] reported: ReportedBudget,
    #[case] expected_limit: NonZeroUsize,
) {
    let budgets = AggregateBudgets {
        connection: Some(connection_limit),
        in_flight: Some(in_flight_limit),
    };
    let err = check_aggregate_budgets(MessageKey(1), 10, 1, &budgets)
        .expect_err("the charge crosses an applicable limit");
    assert_eq!(
        err,
        reported.error(MessageKey(1), 11, expected_limit),
        "the documented budget is reported first: {reported:?}"
    );
}

// =============================================================================
// Shared boundary-oracle properties
// =============================================================================

proptest! {
    /// `check_size_limit` agrees with the shared checked-addition oracle.
    #[test]
    fn size_limit_follows_the_shared_boundary_oracle(case in boundary_case()) {
        let key = MessageKey(1);
        let outcome = check_size_limit(case.limit, key, case.accumulated, case.additional);
        match case.expected() {
            Admission::Accepted { total } => prop_assert_eq!(outcome, Ok(total)),
            Admission::Exceeded { attempted } => prop_assert_eq!(
                outcome,
                Err(MessageAssemblyError::MessageTooLarge {
                    key,
                    attempted,
                    limit: case.limit,
                })
            ),
            Admission::Unrepresentable => prop_assert_eq!(
                outcome,
                Err(MessageAssemblyError::MessageTooLarge {
                    key,
                    attempted: usize::MAX,
                    limit: case.limit,
                })
            ),
        }
    }

    /// The aggregate check agrees with the same oracle for every enabled
    /// dimension, and never saturates an overflow into the limit.
    #[test]
    fn aggregate_check_follows_the_shared_boundary_oracle(
        case in boundary_case(),
        config in prop_oneof![
            Just(AggregateConfig::Connection),
            Just(AggregateConfig::InFlight),
            Just(AggregateConfig::Both),
        ],
    ) {
        let budgets = config.budgets(case.limit);
        let outcome = check_aggregate_budgets(
            MessageKey(1),
            case.accumulated,
            case.additional,
            &budgets,
        );
        match case.expected() {
            Admission::Accepted { .. } => prop_assert_eq!(outcome, Ok(())),
            Admission::Exceeded { attempted } => prop_assert_eq!(
                outcome,
                Err(config.exceeded(MessageKey(1), attempted, case.limit))
            ),
            Admission::Unrepresentable => prop_assert_eq!(
                outcome,
                Err(config.exceeded(MessageKey(1), usize::MAX, case.limit))
            ),
        }
    }

    /// With no budget configured, only an unrepresentable total is refused.
    #[test]
    fn unbudgeted_aggregate_check_fails_closed_on_overflow(case in boundary_case()) {
        let budgets = AggregateConfig::None.budgets(case.limit);
        let outcome = check_aggregate_budgets(
            MessageKey(1),
            case.accumulated,
            case.additional,
            &budgets,
        );
        if case.expected() == Admission::Unrepresentable {
            prop_assert_eq!(
                outcome,
                Err(MessageAssemblyError::ConnectionBudgetExceeded {
                    key: MessageKey(1),
                    attempted: usize::MAX,
                    limit: NonZeroUsize::MAX,
                })
            );
        } else {
            prop_assert_eq!(outcome, Ok(()));
        }
    }
}
