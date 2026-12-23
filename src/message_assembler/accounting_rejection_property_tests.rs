//! Property tests for accounting after aggregate-budget rejection.
//!
//! A rejected first frame must leave the running totals and the deadline index
//! untouched. A rejected continuation must free the offending partial and
//! release its charge exactly once, leaving no residue behind.

use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use proptest::prelude::*;

use crate::message_assembler::{
    ContinuationFrameHeader,
    EnvelopeRouting,
    FirstFrameHeader,
    FirstFrameInput,
    MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
    MessageAssemblyError,
    MessageAssemblyState,
    MessageKey,
};

/// Build a non-zero limit from a generated value.
fn nz(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("generated limits are non-zero")
}

proptest! {
    /// A first frame rejected by the connection budget leaves every running
    /// total and the deadline index exactly as they were.
    #[test]
    fn rejected_first_frame_preserves_accounting(
        retained in 0_usize..=8,
        extra in 1_usize..=8,
    ) {
        let budget = MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + retained;
        let mut state = MessageAssemblyState::with_budgets(
            nz(1024),
            Duration::from_secs(30),
            Some(nz(budget)),
            None,
        );
        let base = Instant::now();

        let first_body = vec![0_u8; retained];
        let first_header = FirstFrameHeader {
            message_key: MessageKey(1),
            metadata_len: 0,
            body_len: retained,
            total_body_len: None,
            is_last: false,
        };
        let first = FirstFrameInput::new(
            &first_header,
            EnvelopeRouting::default(),
            Vec::new(),
            &first_body,
        )
        .expect("header lengths match");
        state
            .accept_first_frame_at(first, base)
            .expect("the exact budget fits");

        let before = (
            state.total_buffered_bytes(),
            state.total_charged_bytes(),
            state.buffered_count(),
            state.indexed_deadlines(),
        );

        let second_body = vec![0_u8; extra];
        let second_header = FirstFrameHeader {
            message_key: MessageKey(2),
            metadata_len: 0,
            body_len: extra,
            total_body_len: None,
            is_last: false,
        };
        let second = FirstFrameInput::new(
            &second_header,
            EnvelopeRouting::default(),
            Vec::new(),
            &second_body,
        )
        .expect("header lengths match");
        let error = state
            .accept_first_frame_at(second, base)
            .expect_err("the second entry exceeds the exact budget");
        let is_budget_error =
            matches!(error, MessageAssemblyError::ConnectionBudgetExceeded { .. });
        prop_assert!(is_budget_error);
        prop_assert_eq!(
            (
                state.total_buffered_bytes(),
                state.total_charged_bytes(),
                state.buffered_count(),
                state.indexed_deadlines(),
            ),
            before,
            "a rejected first frame must not mutate accounting"
        );
        prop_assert!(state.buffered_index_matches_live_keys());
    }

    /// A continuation rejected by the connection budget frees the offending
    /// partial and leaves no accounting residue.
    #[test]
    fn rejected_continuation_releases_the_offending_partial(
        retained in 0_usize..=8,
        extra in 1_usize..=8,
    ) {
        let budget = MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES + retained;
        let mut state = MessageAssemblyState::with_budgets(
            nz(1024),
            Duration::from_secs(30),
            Some(nz(budget)),
            None,
        );
        let base = Instant::now();

        let body = vec![0_u8; retained];
        let first_header = FirstFrameHeader {
            message_key: MessageKey(1),
            metadata_len: 0,
            body_len: retained,
            total_body_len: None,
            is_last: false,
        };
        let first =
            FirstFrameInput::new(&first_header, EnvelopeRouting::default(), Vec::new(), &body)
                .expect("header lengths match");
        state
            .accept_first_frame_at(first, base)
            .expect("the exact budget fits");

        let extra_body = vec![0_u8; extra];
        let continuation = ContinuationFrameHeader {
            message_key: MessageKey(1),
            sequence: None,
            body_len: extra,
            is_last: false,
        };
        let error = state
            .accept_continuation_frame_at(&continuation, &extra_body, base)
            .expect_err("the continuation exceeds the exact budget");
        let is_budget_error =
            matches!(error, MessageAssemblyError::ConnectionBudgetExceeded { .. });
        prop_assert!(is_budget_error);
        prop_assert_eq!(state.buffered_count(), 0);
        prop_assert_eq!(state.total_buffered_bytes(), 0);
        prop_assert_eq!(state.total_charged_bytes(), 0);
        prop_assert_eq!(state.indexed_deadlines(), 0);
        prop_assert!(state.buffered_index_matches_live_keys());
    }
}
