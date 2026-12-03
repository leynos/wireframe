//! Tests for the concurrent-assembly cap and per-entry budget charge.
//!
//! The cap closes the flood vector where a peer starts many cheap, empty
//! assemblies: the fixed charge makes each entry cost budget, and the cap
//! bounds how many can exist even when the payload is empty.

use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use rstest::rstest;

use super::{submit_first, submit_first_at};
use crate::message_assembler::{
    EnvelopeRouting,
    FirstFrameInput,
    MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
    MessageAssemblyError,
    MessageAssemblyState,
    MessageKey,
    MessageSeriesError,
    test_helpers::{continuation_header, first_header},
};

/// State capped at `cap` concurrent assemblies with no aggregate budgets.
fn capped_state(cap: usize) -> MessageAssemblyState {
    MessageAssemblyState::new(nz!(1024), Duration::from_secs(30))
        .with_max_concurrent_assemblies(Some(non_zero(cap)))
}

/// Build a non-zero limit from a runtime value.
fn non_zero(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("test limit must be non-zero")
}

/// State capped at one assembly with a per-message size limit of `max`.
fn capped_state_with_max(max: usize) -> MessageAssemblyState {
    MessageAssemblyState::new(non_zero(max), Duration::from_secs(30))
        .with_max_concurrent_assemblies(Some(nz!(1)))
}

/// Submit a first frame built from `header` and `body`.
fn submit_header(
    state: &mut MessageAssemblyState,
    header: &crate::message_assembler::FirstFrameHeader,
    body: &[u8],
) -> Result<Option<crate::message_assembler::AssembledMessage>, MessageAssemblyError> {
    let input = FirstFrameInput::new(header, EnvelopeRouting::default(), vec![], body)
        .expect("valid first-frame input");
    state.accept_first_frame(input)
}

/// Submit a streaming first frame built from `header` and `body`.
fn submit_streaming_header(
    state: &mut MessageAssemblyState,
    header: &crate::message_assembler::FirstFrameHeader,
    body: &[u8],
) -> Result<(), MessageAssemblyError> {
    let input = FirstFrameInput::new(header, EnvelopeRouting::default(), vec![], body)
        .expect("valid streaming first-frame input");
    state.accept_streaming_first_frame(input).map(|_| ())
}

#[rstest]
fn cap_admits_limit_then_rejects_the_next_key() {
    let mut state = capped_state(2);
    submit_first(&mut state, 1, b"", false).expect("first empty assembly");
    submit_first(&mut state, 2, b"", false).expect("second empty assembly");

    let err = submit_first(&mut state, 3, b"", false).expect_err("cap must reject a new key");
    assert_eq!(
        err,
        MessageAssemblyError::TooManyConcurrentAssemblies {
            key: MessageKey(3),
            attempted: 3,
            limit: non_zero(2),
        },
        "rejection must report the key, attempted count and limit"
    );
    assert_eq!(state.buffered_count(), 2, "rejected key is not buffered");
}

#[rstest]
fn cap_preserves_duplicate_key_errors() {
    let mut state = capped_state(1);
    submit_first(&mut state, 1, b"", false).expect("first assembly");

    let err = submit_first(&mut state, 1, b"", false).expect_err("duplicate must be reported");
    assert!(
        matches!(
            err,
            MessageAssemblyError::DuplicateFirstFrame { key: MessageKey(1) }
        ),
        "duplicate key is reported before the cap"
    );
}

#[rstest]
fn single_frame_messages_bypass_the_cap() {
    let mut state = capped_state(1);
    submit_first(&mut state, 1, b"", false).expect("assembly fills the cap");

    let message = submit_first(&mut state, 2, b"single", true)
        .expect("single-frame message bypasses the cap")
        .expect("single-frame message completes immediately");
    assert_eq!(message.body(), b"single", "single-frame body survives");
    assert_eq!(
        state.buffered_count(),
        1,
        "single-frame message is unbuffered"
    );
}

#[rstest]
fn completing_an_assembly_frees_cap_capacity() {
    let mut state = capped_state(1);
    submit_first(&mut state, 1, b"ab", false).expect("first assembly");

    let cont = continuation_header(1, 1, 2, true);
    state
        .accept_continuation_frame(&cont, b"cd")
        .expect("completion is admitted")
        .expect("message completes");

    submit_first(&mut state, 2, b"", false).expect("completed key frees capacity");
    assert_eq!(state.buffered_count(), 1, "the new key is buffered");
}

#[rstest]
fn rejected_continuation_frees_cap_capacity() {
    let mut state = MessageAssemblyState::with_budgets(nz!(4), Duration::from_secs(30), None, None)
        .with_max_concurrent_assemblies(Some(nz!(1)));
    submit_first(&mut state, 1, b"ab", false).expect("first assembly");

    // Five continuation bytes exceed the four-byte per-message limit, so the
    // offending assembly is removed and its cap slot becomes reusable.
    let cont = continuation_header(1, 1, 5, true);
    state
        .accept_continuation_frame(&cont, b"cdefg")
        .expect_err("oversized continuation is rejected");
    assert_eq!(state.buffered_count(), 0, "offending assembly is freed");

    submit_first(&mut state, 2, b"", false).expect("freed capacity is reusable");
}

#[rstest]
fn body_length_mismatch_retains_the_assembly_for_retry() {
    let mut state = capped_state(1);
    submit_first(&mut state, 1, b"ab", false).expect("first assembly fills the cap");

    // The header claims three body bytes but the frame carries two.
    let mismatch = continuation_header(1, 1, 3, true);
    let err = state
        .accept_continuation_frame(&mismatch, b"cd")
        .expect_err("the mismatch is reported");
    assert!(
        matches!(
            err,
            MessageAssemblyError::Series(MessageSeriesError::ContinuationBodyLengthMismatch {
                key: MessageKey(1),
                ..
            })
        ),
        "expected ContinuationBodyLengthMismatch, got {err:?}"
    );
    assert_eq!(
        state.buffered_count(),
        1,
        "the malformed continuation retains the assembly, as before the cap"
    );

    // A retry with a consistent length completes the original assembly.
    let valid = continuation_header(1, 2, 2, true);
    let message = state
        .accept_continuation_frame(&valid, b"cd")
        .expect("the retry is admitted")
        .expect("the retry completes the message");
    assert_eq!(message.body(), b"abcd", "the retried body is assembled");
    assert_eq!(state.buffered_count(), 0, "completion releases the slot");

    submit_first(&mut state, 2, b"", false).expect("the freed slot is reusable");
}

#[rstest]
fn purge_frees_cap_capacity() {
    let mut state = capped_state(2);
    let now = Instant::now();
    submit_first_at(&mut state, 1, b"", now).expect("first assembly");
    submit_first_at(&mut state, 2, b"", now).expect("second assembly");

    let evicted = state.purge_expired_at(now + Duration::from_secs(31));
    assert_eq!(
        evicted.buffered().len(),
        2,
        "both expired assemblies are evicted"
    );

    submit_first(&mut state, 3, b"", false).expect("purged capacity is reusable");
    submit_first(&mut state, 4, b"", false).expect("both slots are reusable");
}

/// Which first-frame entry point a precedence case exercises.
#[derive(Clone, Copy, Debug)]
enum AdmissionPath {
    /// Buffered assembly admission.
    Buffered,
    /// Immediate streaming admission.
    Streaming,
}

/// Which admission error must win over the cap.
#[derive(Clone, Copy, Debug)]
enum PrecedenceCase {
    /// The per-message size limit.
    Size,
    /// The declared-total validation.
    DeclaredTotal,
}

/// Submit a non-final first frame through the named entry point.
fn submit_path(
    state: &mut MessageAssemblyState,
    path: AdmissionPath,
    header: &crate::message_assembler::FirstFrameHeader,
    body: &[u8],
) -> Result<Option<crate::message_assembler::AssembledMessage>, MessageAssemblyError> {
    match path {
        AdmissionPath::Buffered => submit_header(state, header, body),
        AdmissionPath::Streaming => submit_streaming_header(state, header, body).map(|()| None),
    }
}

#[rstest]
#[case(AdmissionPath::Buffered, PrecedenceCase::Size)]
#[case(AdmissionPath::Buffered, PrecedenceCase::DeclaredTotal)]
#[case(AdmissionPath::Streaming, PrecedenceCase::Size)]
#[case(AdmissionPath::Streaming, PrecedenceCase::DeclaredTotal)]
fn cap_does_not_mask_admission_errors(
    #[case] path: AdmissionPath,
    #[case] scenario: PrecedenceCase,
) {
    let (mut state, filling, offending, body) = match scenario {
        PrecedenceCase::Size => (
            capped_state_with_max(4),
            first_header(1, 0, false),
            first_header(2, 5, false),
            vec![0_u8; 5],
        ),
        PrecedenceCase::DeclaredTotal => (
            capped_state(1),
            first_header(1, 0, false),
            crate::message_assembler::test_helpers::first_header_with_total(2, 2, 1),
            vec![0_u8; 2],
        ),
    };
    submit_path(&mut state, path, &filling, b"").expect("cap is full");
    let err = submit_path(&mut state, path, &offending, &body)
        .expect_err("the earlier check wins over the cap");
    match scenario {
        PrecedenceCase::Size => assert!(
            matches!(err, MessageAssemblyError::MessageTooLarge { .. }),
            "{path:?} expected MessageTooLarge, got {err:?}"
        ),
        PrecedenceCase::DeclaredTotal => assert!(
            matches!(
                err,
                MessageAssemblyError::DeclaredTotalTooSmall {
                    key: MessageKey(2),
                    ..
                }
            ),
            "{path:?} expected DeclaredTotalTooSmall, got {err:?}"
        ),
    }
}

#[rstest]
fn cap_counts_buffered_and_streaming_assemblies_together() {
    let mut state = capped_state(1);
    let header = first_header(1, 0, false);
    submit_streaming_header(&mut state, &header, b"")
        .expect("streaming first frame uses the only slot");

    let err = submit_first(&mut state, 2, b"", false).expect_err("buffered entry shares the cap");
    assert_eq!(
        err,
        MessageAssemblyError::TooManyConcurrentAssemblies {
            key: MessageKey(2),
            attempted: 2,
            limit: non_zero(1),
        },
        "the streaming partial counts towards the cap"
    );

    let header3 = first_header(3, 0, false);
    let streaming_err = submit_streaming_header(&mut state, &header3, b"")
        .expect_err("a second streaming partial shares the same cap");
    assert!(
        matches!(
            streaming_err,
            MessageAssemblyError::TooManyConcurrentAssemblies {
                key: MessageKey(3),
                attempted: 2,
                ..
            }
        ),
        "streaming admission is capped too, got {streaming_err:?}"
    );
}

#[rstest]
fn direct_constructor_state_is_uncapped() {
    let mut state = MessageAssemblyState::new(nz!(1024), Duration::from_secs(30));
    for key in 0_u64..100 {
        submit_first(&mut state, key, b"", false).expect("uncapped state admits every key");
    }
    assert_eq!(
        state.buffered_count(),
        100,
        "all empty assemblies are retained"
    );
}

#[rstest]
fn empty_entries_are_charged_against_the_budget() {
    let mut state = MessageAssemblyState::with_budgets(
        nz!(1024),
        Duration::from_secs(30),
        Some(non_zero(MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES)),
        None,
    );

    submit_first(&mut state, 1, b"", false).expect("one empty entry exactly fits");
    assert_eq!(
        state.total_buffered_bytes(),
        0,
        "an empty entry retains no payload bytes"
    );
    assert_eq!(
        state.total_charged_bytes(),
        MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES,
        "an empty entry is charged the fixed overhead"
    );

    let err = submit_first(&mut state, 2, b"", false).expect_err("a second empty entry cannot fit");
    assert!(
        matches!(
            err,
            MessageAssemblyError::ConnectionBudgetExceeded { attempted, .. }
                if attempted == 2 * MESSAGE_ASSEMBLY_ENTRY_OVERHEAD_BYTES
        ),
        "the rejection reports both entries' charges"
    );
}
