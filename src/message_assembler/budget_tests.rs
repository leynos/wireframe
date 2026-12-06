//! Unit tests for aggregate budget enforcement (8.3.2).
//!
//! Helpers, fixtures, and `total_buffered_bytes` accounting tests live here.
//! Enforcement tests (connection, in-flight, dual, isolation, headroom,
//! single-frame bypass) are in the `enforcement` sub-module.

use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use proptest::prelude::*;
use rstest::{fixture, rstest};

use crate::message_assembler::{
    EnvelopeRouting,
    FirstFrameInput,
    MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
    MessageAssemblyError,
    MessageAssemblyState,
    MessageKey,
    budget::{AggregateBudgets, check_aggregate_budgets, check_size_limit},
    test_helpers::{continuation_header, first_header},
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

include!("../../tests/support/non_zero.rs");

/// Payload bytes an aggregate budget must admit alongside one entry's charge.
const SINGLE_ENTRY_PAYLOAD: usize = 20;
/// Budget that exactly fits one entry carrying [`SINGLE_ENTRY_PAYLOAD`] bytes.
const SINGLE_ENTRY_BUDGET: usize = MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + SINGLE_ENTRY_PAYLOAD;
/// Budget that exactly fits two entries carrying 20 payload bytes in total.
const TWO_ENTRY_BUDGET: usize = 2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 20;

/// Build a [`FirstFrameHeader`] and [`FirstFrameInput`] in the caller's
/// scope from a key, body slice, and finality flag.
///
/// Encapsulates the header construction and input validation common to all
/// first-frame submission helpers.  The macro expands to two `let` bindings
/// (`$hdr` for the header, `$inp` for the input) so the header lives long
/// enough for the input's borrow.
macro_rules! create_first_frame_input {
    ($hdr:ident, $inp:ident, $key:expr, $body:expr, $is_last:expr) => {
        let $hdr = first_header($key, $body.len(), $is_last);
        let $inp = FirstFrameInput::new(&$hdr, EnvelopeRouting::default(), vec![], $body).unwrap();
    };
}

/// Submit a first frame with `body_len` bytes of body data.
fn submit_first(
    state: &mut MessageAssemblyState,
    key: u64,
    body: &[u8],
    is_last: bool,
) -> Result<Option<crate::message_assembler::AssembledMessage>, MessageAssemblyError> {
    create_first_frame_input!(_header, input, key, body, is_last);
    state.accept_first_frame(input)
}

/// Submit a first frame at a specific timestamp.
fn submit_first_at(
    state: &mut MessageAssemblyState,
    key: u64,
    body: &[u8],
    now: Instant,
) -> Result<Option<crate::message_assembler::AssembledMessage>, MessageAssemblyError> {
    create_first_frame_input!(_header, input, key, body, false);
    state.accept_first_frame_at(input, now)
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

/// State with no budgets — backwards-compatibility baseline.
#[fixture]
fn unbounded_state() -> MessageAssemblyState {
    MessageAssemblyState::new(nz!(1024), Duration::from_secs(30))
}

/// State whose connection budget fits exactly one 20-byte entry.
#[fixture]
fn connection_budgeted_state() -> MessageAssemblyState {
    MessageAssemblyState::with_budgets(
        nz!(1024),
        Duration::from_secs(30),
        Some(nz!(SINGLE_ENTRY_BUDGET)),
        None,
    )
}

/// State whose in-flight budget fits exactly one 20-byte entry.
#[fixture]
fn in_flight_budgeted_state() -> MessageAssemblyState {
    MessageAssemblyState::with_budgets(
        nz!(1024),
        Duration::from_secs(30),
        None,
        Some(nz!(SINGLE_ENTRY_BUDGET)),
    )
}

/// State with connection headroom for 30 payload bytes and in-flight headroom
/// for 20, each alongside one entry's fixed charge.
#[fixture]
fn dual_budgeted_state() -> MessageAssemblyState {
    MessageAssemblyState::with_budgets(
        nz!(1024),
        Duration::from_secs(30),
        Some(nz!(MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 30)),
        Some(nz!(MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + 20)),
    )
}

// =============================================================================
// total_buffered_bytes accounting
// =============================================================================

#[rstest]
fn total_buffered_bytes_starts_at_zero(#[from(unbounded_state)] state: MessageAssemblyState) {
    assert_eq!(state.total_buffered_bytes(), 0);
}

#[rstest]
fn total_buffered_bytes_tracks_single_assembly(
    #[from(unbounded_state)] mut state: MessageAssemblyState,
) {
    submit_first(&mut state, 1, b"hello", false).expect("first frame");
    assert_eq!(state.total_buffered_bytes(), 5);
}

#[rstest]
fn total_buffered_bytes_tracks_multiple_assemblies(
    #[from(unbounded_state)] mut state: MessageAssemblyState,
) {
    submit_first(&mut state, 1, b"aaa", false).expect("first");
    submit_first(&mut state, 2, b"bbbbb", false).expect("second");
    assert_eq!(state.total_buffered_bytes(), 8); // 3 + 5
}

#[rstest]
fn total_buffered_bytes_decreases_after_completion(
    #[from(unbounded_state)] mut state: MessageAssemblyState,
) {
    submit_first(&mut state, 1, b"aaa", false).expect("first");
    submit_first(&mut state, 2, b"bb", false).expect("second");
    assert_eq!(state.total_buffered_bytes(), 5);

    // Complete key 1
    let cont = continuation_header(1, 1, 2, true);
    state
        .accept_continuation_frame(&cont, b"xx")
        .expect("cont")
        .expect("complete");
    assert_eq!(state.total_buffered_bytes(), 2); // only key 2 remains
}

#[rstest]
fn total_buffered_bytes_decreases_after_purge(
    #[from(unbounded_state)] mut state: MessageAssemblyState,
) {
    let now = Instant::now();
    submit_first_at(&mut state, 1, b"data", now).expect("first");
    assert_eq!(state.total_buffered_bytes(), 4);

    let future = now + Duration::from_secs(31);
    state.purge_expired_at(future);
    assert_eq!(state.total_buffered_bytes(), 0);
}

#[rstest]
fn single_frame_message_not_counted_in_buffered_bytes(
    #[from(unbounded_state)] mut state: MessageAssemblyState,
) {
    submit_first(&mut state, 1, b"complete", true)
        .expect("first")
        .expect("complete");
    assert_eq!(state.total_buffered_bytes(), 0);
    assert_eq!(state.buffered_count(), 0);
}

// =============================================================================
// Size-limit helper boundaries (issue #825)
// =============================================================================

/// Lengths from the ordinary range and from the top of `usize`, where addition
/// stops being representable.
///
/// A uniform generator almost never lands within a few bytes of `usize::MAX`,
/// which is exactly where `accumulated + body_len` overflows.
fn near_max_lengths() -> impl Strategy<Value = usize> {
    prop_oneof![
        0usize..=64,
        (0usize..=3).prop_map(|offset| usize::MAX - offset)
    ]
}

/// Turn a generated length into a limit, substituting one for zero.
///
/// A generated zero cannot be a limit, and biasing it to `NonZeroUsize::MIN`
/// keeps every case under the smallest legal cap.
fn generated_limit(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).unwrap_or(NonZeroUsize::MIN)
}

proptest! {
    /// Admission succeeds exactly when the sum is representable and within the
    /// limit, and every rejection reports the length that triggered it.
    ///
    /// `check_size_limit` is the single helper both admission paths use, so
    /// pinning it here covers the first-frame and continuation callers at once.
    #[test]
    fn size_limit_admits_only_representable_sums_within_the_limit(
        cap_bytes in near_max_lengths(),
        accumulated in near_max_lengths(),
        body_len in near_max_lengths(),
    ) {
        let cap = generated_limit(cap_bytes);
        let key = MessageKey(1);
        let outcome = check_size_limit(cap, key, accumulated, body_len);

        match accumulated.checked_add(body_len) {
            None => prop_assert_eq!(
                outcome,
                Err(MessageAssemblyError::MessageTooLarge {
                    key,
                    attempted: usize::MAX,
                    limit: cap,
                })
            ),
            Some(total) if total > cap.get() => prop_assert_eq!(
                outcome,
                Err(MessageAssemblyError::MessageTooLarge {
                    key,
                    attempted: total,
                    limit: cap,
                })
            ),
            Some(total) => prop_assert_eq!(outcome, Ok(total)),
        }
    }
}

// =============================================================================
// Aggregate-check overflow and precedence
// =============================================================================

/// Equality fits; one byte more is rejected under the connection category.
#[test]
fn aggregate_check_accepts_equality_and_rejects_one_more() {
    let budgets = AggregateBudgets {
        connection: Some(nz!(10)),
        in_flight: None,
    };
    let key = MessageKey(1);

    assert_eq!(check_aggregate_budgets(key, 5, 5, &budgets), Ok(()));
    assert_eq!(
        check_aggregate_budgets(key, 5, 6, &budgets),
        Err(MessageAssemblyError::ConnectionBudgetExceeded {
            key,
            attempted: 11,
            limit: nz!(10),
        })
    );
}

/// The connection budget is checked first, so it wins when both dimensions
/// would reject the same frame.
#[test]
fn aggregate_check_prefers_the_connection_budget() {
    let budgets = AggregateBudgets {
        connection: Some(nz!(5)),
        in_flight: Some(nz!(5)),
    };

    assert!(matches!(
        check_aggregate_budgets(MessageKey(2), 4, 2, &budgets),
        Err(MessageAssemblyError::ConnectionBudgetExceeded { .. })
    ));
}

/// Which configured budget must report an unrepresentable total.
#[derive(Clone, Copy, Debug)]
enum OverflowCase {
    /// Both aggregate budgets are configured; connection wins.
    Connection,
    /// Only the in-flight budget is configured.
    InFlight,
    /// Neither budget is configured.
    Uncapped,
}

impl OverflowCase {
    /// Build the aggregate budgets this case exercises.
    fn budgets(self) -> AggregateBudgets {
        match self {
            Self::Connection => AggregateBudgets {
                connection: Some(nz!(10)),
                in_flight: Some(nz!(20)),
            },
            Self::InFlight => AggregateBudgets {
                connection: None,
                in_flight: Some(nz!(20)),
            },
            Self::Uncapped => AggregateBudgets {
                connection: None,
                in_flight: None,
            },
        }
    }

    /// The error that must win for this configuration.
    fn expected(self, key: MessageKey) -> MessageAssemblyError {
        match self {
            Self::Connection => MessageAssemblyError::ConnectionBudgetExceeded {
                key,
                attempted: usize::MAX,
                limit: nz!(10),
            },
            Self::InFlight => MessageAssemblyError::InFlightBudgetExceeded {
                key,
                attempted: usize::MAX,
                limit: nz!(20),
            },
            Self::Uncapped => MessageAssemblyError::ConnectionBudgetExceeded {
                key,
                attempted: usize::MAX,
                limit: NonZeroUsize::MAX,
            },
        }
    }
}

/// An unrepresentable total is reported under the configured budget, or under
/// the uncapped connection sentinel when neither dimension is configured.
#[rstest]
#[case::connection(OverflowCase::Connection)]
#[case::in_flight(OverflowCase::InFlight)]
#[case::uncapped(OverflowCase::Uncapped)]
fn aggregate_check_reports_overflow_under_the_expected_budget(#[case] case: OverflowCase) {
    let key = MessageKey(3);

    assert_eq!(
        check_aggregate_budgets(key, usize::MAX, 1, &case.budgets()),
        Err(case.expected(key)),
        "an unrepresentable total must report the configured budget"
    );
}

// =============================================================================
// Budget enforcement tests — see budget_enforcement_tests.rs
// =============================================================================

#[path = "budget_enforcement_tests.rs"]
mod enforcement;

// =============================================================================
// First-frame domain-overflow admission — see overflow_admission_tests.rs
// =============================================================================

#[path = "overflow_admission_tests.rs"]
mod overflow_admission;

// =============================================================================
// Concurrent-assembly cap tests — see concurrency_cap_tests.rs
// =============================================================================

#[path = "concurrency_cap_tests.rs"]
mod concurrency_cap;
