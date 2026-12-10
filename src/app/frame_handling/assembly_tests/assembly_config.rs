//! Coverage for assembly limits set independently of transport fragmentation
//! (issue #1019).
//!
//! `new_message_assembly_state` is the single place where an explicit
//! [`MessageAssemblyConfig`] meets the values derived from fragmentation and
//! the codec frame length. These tests pin which one wins for the size cap and
//! the expiry, and how explicit and derived memory budgets bound the result.

use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use rstest::rstest;

use super::super::{assembly::new_message_assembly_state, resolve_effective_budgets};
use crate::{
    app::{BudgetBytes, MemoryBudgets, MessageAssemblyConfig},
    fragment::FragmentationConfig,
    message_assembler::{
        ContinuationFrameHeader,
        EnvelopeRouting,
        FirstFrameHeader,
        FirstFrameInput,
        FrameSequence,
        MessageAssemblyError,
        MessageAssemblyState,
        MessageKey,
    },
};

/// Wire-frame budget small enough that sixteen frames is a short message.
const FRAME_BUDGET: usize = 64;
/// Frames in the oversized message: more than the sixteen the default allows.
const FRAME_COUNT: usize = 20;
const KEY: MessageKey = MessageKey(7);

fn non_zero(value: usize) -> NonZeroUsize { NonZeroUsize::new(value).expect("non-zero test value") }

/// Build the state a connection would, with fragmentation disabled and
/// budgets derived rather than configured.
fn state_without_fragmentation(config: MessageAssemblyConfig) -> MessageAssemblyState {
    let budgets = resolve_effective_budgets(None, FRAME_BUDGET, config.max_message_size());
    new_message_assembly_state(None, FRAME_BUDGET, Some(budgets), config)
}

/// Open an assembly for [`KEY`] with one frame-sized body.
fn accept_first(
    state: &mut MessageAssemblyState,
    now: Instant,
) -> Result<(), MessageAssemblyError> {
    let body = [0_u8; FRAME_BUDGET];
    let header = FirstFrameHeader {
        message_key: KEY,
        metadata_len: 0,
        body_len: body.len(),
        total_body_len: None,
        is_last: false,
    };
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], &body)
        .expect("valid first-frame input");
    state.accept_first_frame_at(input, now).map(|_| ())
}

/// Feed one message of `frames` frame-sized bodies, returning the assembled
/// body length, or `None` if the final frame did not complete the message.
fn assemble_frames(
    state: &mut MessageAssemblyState,
    frames: usize,
) -> Result<Option<usize>, MessageAssemblyError> {
    let now = Instant::now();
    accept_first(state, now)?;
    let body = [0_u8; FRAME_BUDGET];
    for index in 1..frames {
        let sequence = u32::try_from(index).expect("frame index fits in u32");
        let header = ContinuationFrameHeader {
            message_key: KEY,
            sequence: Some(FrameSequence(sequence)),
            body_len: body.len(),
            is_last: index + 1 == frames,
        };
        if let Some(message) = state.accept_continuation_frame_at(&header, &body, now)? {
            return Ok(Some(message.body().len()));
        }
    }
    Ok(None)
}

#[test]
fn explicit_cap_assembles_a_message_spanning_more_than_sixteen_frames() {
    let cap = non_zero(FRAME_BUDGET * FRAME_COUNT);
    let config = MessageAssemblyConfig::new().with_max_message_size(cap);
    let mut state = state_without_fragmentation(config);

    let assembled = assemble_frames(&mut state, FRAME_COUNT);

    assert_eq!(assembled, Ok(Some(FRAME_BUDGET * FRAME_COUNT)));
}

/// Control for the test above: the same message fails on the derived cap, so
/// the explicit cap is what admitted it.
#[test]
fn derived_cap_still_rejects_a_message_spanning_more_than_sixteen_frames() {
    let mut state = state_without_fragmentation(MessageAssemblyConfig::new());

    let rejected = assemble_frames(&mut state, FRAME_COUNT);

    assert_eq!(
        rejected,
        Err(MessageAssemblyError::MessageTooLarge {
            key: KEY,
            attempted: FRAME_BUDGET * 17,
            limit: non_zero(FRAME_BUDGET * 16),
        })
    );
}

#[test]
fn explicit_cap_below_the_derived_one_lowers_the_limit() {
    let cap = non_zero(FRAME_BUDGET * 2);
    let config = MessageAssemblyConfig::new().with_max_message_size(cap);
    let mut state = state_without_fragmentation(config);

    let rejected = assemble_frames(&mut state, 3);

    assert_eq!(
        rejected,
        Err(MessageAssemblyError::MessageTooLarge {
            key: KEY,
            attempted: FRAME_BUDGET * 3,
            limit: cap,
        })
    );
}

#[test]
fn explicit_per_message_budget_still_bounds_an_explicit_cap() {
    let budget = non_zero(FRAME_BUDGET * 2);
    let roomy = BudgetBytes::new(non_zero(FRAME_BUDGET * 1024));
    let budgets = MemoryBudgets::new(BudgetBytes::new(budget), roomy, roomy);
    let config =
        MessageAssemblyConfig::new().with_max_message_size(non_zero(FRAME_BUDGET * FRAME_COUNT));
    let mut state = new_message_assembly_state(None, FRAME_BUDGET, Some(budgets), config);

    let rejected = assemble_frames(&mut state, 3);

    assert_eq!(
        rejected,
        Err(MessageAssemblyError::MessageTooLarge {
            key: KEY,
            attempted: FRAME_BUDGET * 3,
            limit: budget,
        })
    );
}

/// Fragmentation settings whose reassembly timeout differs from every other
/// expiry in these tests.
fn fragmentation(reassembly_timeout: Duration) -> FragmentationConfig {
    FragmentationConfig::for_frame_budget(1024, non_zero(16 * 1024), reassembly_timeout)
        .expect("the frame budget supports fragmentation")
}

/// The expiry in force is the explicit one when set, else the fragmentation
/// timeout, else the thirty-second default. The clock is injected, so the
/// eviction is observed at exactly the expected age and not one nanosecond
/// before it.
#[rstest]
#[case::explicit_without_fragmentation(None, Some(Duration::from_secs(5)), Duration::from_secs(5))]
#[case::explicit_overrides_fragmentation(
    Some(fragmentation(Duration::from_secs(7))),
    Some(Duration::from_secs(5)),
    Duration::from_secs(5)
)]
#[case::fragmentation_when_unset(
    Some(fragmentation(Duration::from_secs(7))),
    None,
    Duration::from_secs(7)
)]
#[case::default_when_nothing_is_configured(None, None, Duration::from_secs(30))]
fn stalled_partial_is_evicted_at_the_expiry_in_force(
    #[case] fragmentation: Option<FragmentationConfig>,
    #[case] explicit: Option<Duration>,
    #[case] expected: Duration,
) {
    let config = explicit.map_or_else(MessageAssemblyConfig::new, |expiry| {
        MessageAssemblyConfig::new().with_expiry(expiry)
    });
    let mut state = new_message_assembly_state(fragmentation, 1024, None, config);
    let started = Instant::now();
    accept_first(&mut state, started).expect("first frame admitted");

    let just_before = started + expected.saturating_sub(Duration::from_nanos(1));
    assert!(
        state.purge_expired_at(just_before).is_empty(),
        "the partial must survive until its expiry"
    );

    let purged = state.purge_expired_at(started + expected);
    assert_eq!(purged.buffered(), [KEY]);
    assert_eq!(state.buffered_count(), 0);
}

/// The eviction is observable through the expiry counter, not only through
/// the purge's return value.
#[cfg(all(feature = "metrics", not(loom)))]
#[test]
fn stalled_partial_eviction_is_counted_at_the_configured_expiry() {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};

    use crate::metrics::MESSAGE_ASSEMBLIES_EXPIRED;

    let expiry = Duration::from_secs(5);
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let expired = || -> u64 {
        snapshotter
            .snapshot()
            .into_vec()
            .into_iter()
            .filter(|(key, ..)| {
                key.key().name() == MESSAGE_ASSEMBLIES_EXPIRED
                    && key
                        .key()
                        .labels()
                        .any(|label| label.key() == "kind" && label.value() == "buffered")
            })
            .map(|(.., value)| match value {
                DebugValue::Counter(count) => count,
                other => panic!("expected a counter, got {other:?}"),
            })
            .sum()
    };

    ::metrics::with_local_recorder(&recorder, || {
        let mut state =
            state_without_fragmentation(MessageAssemblyConfig::new().with_expiry(expiry));
        let started = Instant::now();
        accept_first(&mut state, started).expect("first frame admitted");

        let just_before = started + expiry.saturating_sub(Duration::from_nanos(1));
        let _ = state.purge_expired_at(just_before);
        assert_eq!(expired(), 0, "nothing expires before the configured age");

        let _ = state.purge_expired_at(started + expiry);
        // The snapshot drains counters, so this reads the eviction alone.
        assert_eq!(expired(), 1, "the stalled partial is counted at its expiry");
    });
}
