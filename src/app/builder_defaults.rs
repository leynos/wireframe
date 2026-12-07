//! Defaults and helpers for Wireframe application configuration.

use std::{num::NonZeroUsize, time::Duration};

use crate::{
    app::memory_budgets::{BudgetBytes, MemoryBudgets},
    codec::clamp_frame_length,
    fragment::FragmentationConfig,
};

/// Smallest permitted read timeout, preventing a busy loop on zero duration.
pub(super) const MIN_READ_TIMEOUT_MS: u64 = 1;
/// Largest permitted idle-read wake-up interval. A wake-up purges stale
/// partial state before the connection waits again; the interval does not
/// bound how long expired partial messages linger, and it does not close an
/// idle connection.
pub(super) const MAX_READ_TIMEOUT_MS: u64 = 86_400_000;
/// Default inbound frame/stream read timeout in milliseconds, used by
/// [`WireframeApp::default`] and the connection-local inbound read loop for
/// every `framed.next()` read.
pub(super) const DEFAULT_READ_TIMEOUT_MS: u64 = 100;
/// Timeout after which incomplete fragment assemblies are evicted.
const DEFAULT_FRAGMENT_TIMEOUT: Duration = Duration::from_secs(30);
/// Multiplier used to derive a logical-message cap from the frame cap.
const DEFAULT_MESSAGE_SIZE_MULTIPLIER: usize = 16;
/// Multiplier keeping the message-memory budget aligned with fragmentation.
const DEFAULT_MESSAGE_BUDGET_MULTIPLIER: usize = DEFAULT_MESSAGE_SIZE_MULTIPLIER;
/// Multiplier limiting aggregate bytes retained by one connection.
const DEFAULT_CONNECTION_BUDGET_MULTIPLIER: usize = 64;
/// Multiplier limiting bytes retained by concurrent in-flight assemblies.
const DEFAULT_IN_FLIGHT_BUDGET_MULTIPLIER: usize = 64;
/// Headroom the derived aggregate budgets keep over an explicit assembly cap.
///
/// Matches the ratio of the frame-derived aggregate budgets (64 frames) to the
/// frame-derived per-message budget (16 frames), so a connection assembling
/// one maximum-size message stays below the 80% soft-pressure threshold. A
/// test pins the ratio so the constants cannot drift apart.
const ASSEMBLY_CAP_AGGREGATE_MULTIPLIER: usize = 4;
/// Default cap on concurrently in-flight message assemblies per connection.
///
/// Matches the fragment reassembler's default concurrency cap. Callers can
/// raise it with `WireframeApp::max_concurrent_assemblies`; a direct
/// `MessageAssemblyState` is uncapped unless configured explicitly.
pub(super) const DEFAULT_MAX_CONCURRENT_ASSEMBLIES: usize = 64;

/// Derive safe fragmentation defaults from the codec's frame budget.
pub(super) fn default_fragmentation(frame_budget: usize) -> Option<FragmentationConfig> {
    let clamped_frame_budget = clamp_frame_length(frame_budget);
    let max_message =
        NonZeroUsize::new(clamped_frame_budget.saturating_mul(DEFAULT_MESSAGE_SIZE_MULTIPLIER))
            .or_else(|| NonZeroUsize::new(clamped_frame_budget));
    max_message.and_then(|limit| {
        FragmentationConfig::for_frame_budget(clamped_frame_budget, limit, DEFAULT_FRAGMENT_TIMEOUT)
    })
}

/// Derive a single [`BudgetBytes`] value from a frame budget and multiplier.
///
/// The `unwrap_or(NonZeroUsize::MIN)` fallback is effectively unreachable
/// because [`clamp_frame_length`] guarantees `frame_budget >= 64`, but it
/// satisfies the `NonZeroUsize` invariant without using the forbidden
/// `.unwrap()` lint.
fn derive_budget(frame_budget: usize, multiplier: usize) -> BudgetBytes {
    let bytes =
        NonZeroUsize::new(frame_budget.saturating_mul(multiplier)).unwrap_or(NonZeroUsize::MIN);
    BudgetBytes::new(bytes)
}

/// Derive sensible memory budgets from the codec frame budget.
///
/// Mirrors the pattern of [`default_fragmentation`], which derives
/// fragmentation settings from the same frame budget. The frame budget is
/// clamped to [`crate::codec::MIN_FRAME_LENGTH`]..=
/// [`crate::codec::MAX_FRAME_LENGTH`] before applying multipliers.
///
/// The per-message multiplier (16) is deliberately aligned with
/// `DEFAULT_MESSAGE_SIZE_MULTIPLIER` used by fragmentation defaults so
/// that the two guards agree on the maximum logical message size.
///
/// `assembly_size_cap` is an explicit assembled-message cap. Budgets nobody
/// configured must not contradict a cap somebody did, so a cap above the
/// frame-derived per-message budget raises that budget to the cap and raises
/// each aggregate budget to [`ASSEMBLY_CAP_AGGREGATE_MULTIPLIER`] times the
/// cap. A smaller cap leaves the derived budgets alone: they are never
/// lowered.
#[must_use]
pub(super) fn default_memory_budgets(
    frame_budget: usize,
    assembly_size_cap: Option<NonZeroUsize>,
) -> MemoryBudgets {
    let clamped_frame_budget = clamp_frame_length(frame_budget);
    let cap = assembly_size_cap.map_or(0, NonZeroUsize::get);
    let aggregate_floor = cap.saturating_mul(ASSEMBLY_CAP_AGGREGATE_MULTIPLIER);
    let budget = |multiplier: usize, floor: usize| {
        let derived = derive_budget(clamped_frame_budget, multiplier);
        NonZeroUsize::new(floor).map_or(derived, |minimum| {
            BudgetBytes::new(derived.get().max(minimum))
        })
    };
    MemoryBudgets::new(
        budget(DEFAULT_MESSAGE_BUDGET_MULTIPLIER, cap),
        budget(DEFAULT_CONNECTION_BUDGET_MULTIPLIER, aggregate_floor),
        budget(DEFAULT_IN_FLIGHT_BUDGET_MULTIPLIER, aggregate_floor),
    )
}

#[cfg(test)]
mod tests {
    //! Coverage for derived default memory budgets.

    use proptest::prelude::*;
    use rstest::rstest;

    use super::*;
    use crate::{
        codec::{MAX_FRAME_LENGTH, MIN_FRAME_LENGTH},
        fragment::config::DEFAULT_MAX_CONCURRENT_PARTIALS,
    };

    /// Each derived budget scales the codec frame budget after clamping it to
    /// the supported range.
    ///
    /// The in-range cases show the budget passes through unchanged; the
    /// boundary cases pin both ends of the clamp, so a regression in
    /// [`clamp_frame_length`](crate::codec::clamp_frame_length) cannot shrink
    /// or inflate a budget unnoticed.
    #[rstest]
    #[case::in_range(1024, 1024)]
    #[case::larger_in_range(4096, 4096)]
    #[case::below_the_minimum(10, MIN_FRAME_LENGTH)]
    #[case::above_the_maximum(MAX_FRAME_LENGTH + 1, MAX_FRAME_LENGTH)]
    fn default_budgets_derive_from_the_clamped_frame_budget(
        #[case] frame_budget: usize,
        #[case] expected_frame_budget: usize,
    ) {
        let budgets = default_memory_budgets(frame_budget, None);
        assert_eq!(
            expected_frame_budget * DEFAULT_MESSAGE_BUDGET_MULTIPLIER,
            budgets.bytes_per_message().as_usize(),
            "per-message budget should scale the clamped frame budget"
        );
        assert_eq!(
            expected_frame_budget * DEFAULT_CONNECTION_BUDGET_MULTIPLIER,
            budgets.bytes_per_connection().as_usize(),
            "connection budget should scale the clamped frame budget"
        );
        assert_eq!(
            expected_frame_budget * DEFAULT_IN_FLIGHT_BUDGET_MULTIPLIER,
            budgets.bytes_in_flight().as_usize(),
            "in-flight budget should scale the clamped frame budget"
        );
    }

    #[test]
    fn default_budgets_message_budget_aligns_with_fragmentation() {
        let frame_budget = 2048_usize;
        let budgets = default_memory_budgets(frame_budget, None);
        let expected = frame_budget * DEFAULT_MESSAGE_SIZE_MULTIPLIER;
        assert_eq!(
            expected,
            budgets.bytes_per_message().as_usize(),
            "per-message budget does not match fragmentation multiplier"
        );
    }

    /// An explicit assembly cap raises derived budgets that would contradict
    /// it and never lowers the ones that already admit it.
    #[rstest]
    #[case::cap_above_the_derived_budget(102_400, 102_400, 409_600)]
    #[case::cap_just_above_the_derived_budget(16_385, 16_385, 65_540)]
    #[case::cap_equal_to_the_derived_budget(16_384, 16_384, 65_536)]
    #[case::cap_below_the_derived_budget(2048, 16_384, 65_536)]
    fn explicit_assembly_cap_only_raises_derived_budgets(
        #[case] cap: usize,
        #[case] per_message: usize,
        #[case] aggregate: usize,
    ) {
        let budgets = default_memory_budgets(1024, NonZeroUsize::new(cap));
        assert_eq!(budgets.bytes_per_message().as_usize(), per_message);
        assert_eq!(budgets.bytes_per_connection().as_usize(), aggregate);
        assert_eq!(budgets.bytes_in_flight().as_usize(), aggregate);
    }

    #[test]
    fn assembly_cap_headroom_matches_the_frame_derived_ratio() {
        assert_eq!(
            DEFAULT_MESSAGE_BUDGET_MULTIPLIER * ASSEMBLY_CAP_AGGREGATE_MULTIPLIER,
            DEFAULT_CONNECTION_BUDGET_MULTIPLIER
        );
        assert_eq!(
            DEFAULT_MESSAGE_BUDGET_MULTIPLIER * ASSEMBLY_CAP_AGGREGATE_MULTIPLIER,
            DEFAULT_IN_FLIGHT_BUDGET_MULTIPLIER
        );
    }

    #[test]
    fn derived_budgets_saturate_for_an_unrepresentable_aggregate() {
        let budgets = default_memory_budgets(1024, NonZeroUsize::new(usize::MAX));
        assert_eq!(budgets.bytes_per_message().as_usize(), usize::MAX);
        assert_eq!(budgets.bytes_per_connection().as_usize(), usize::MAX);
        assert_eq!(budgets.bytes_in_flight().as_usize(), usize::MAX);
    }

    #[rstest]
    #[case(1024)]
    #[case(4096)]
    fn default_fragmentation_derives_aggregate_caps(#[case] frame_budget: usize) {
        let config =
            default_fragmentation(frame_budget).expect("frame budget should support fragmentation");

        assert_eq!(
            config.max_concurrent_partials,
            NonZeroUsize::new(DEFAULT_MAX_CONCURRENT_PARTIALS),
            "config.max_concurrent_partials should equal \
             NonZeroUsize::new(DEFAULT_MAX_CONCURRENT_PARTIALS)"
        );
        assert_eq!(
            config.max_buffered_bytes,
            NonZeroUsize::new(frame_budget * DEFAULT_CONNECTION_BUDGET_MULTIPLIER),
            "config.max_buffered_bytes should equal NonZeroUsize::new(frame_budget * \
             DEFAULT_CONNECTION_BUDGET_MULTIPLIER)"
        );
    }
    // A derived budget admits any explicit cap and is never lowered by it.
    // The frame budget is clamped before the multipliers apply, so the
    // generated values may lie far outside the supported range. The cap is
    // arbitrary, including `usize::MAX`, where the aggregate floors saturate.
    proptest! {
        #[test]
        fn derived_budgets_admit_any_cap_without_lowering(
            frame_budget in 1_usize..=MAX_FRAME_LENGTH.saturating_mul(2),
            cap in proptest::option::of(1_usize..=usize::MAX),
        ) {
            let cap_nz = cap.and_then(NonZeroUsize::new);
            let baseline = default_memory_budgets(frame_budget, None);
            let budgets = default_memory_budgets(frame_budget, cap_nz);

            prop_assert!(
                budgets.bytes_per_message().as_usize()
                    >= baseline.bytes_per_message().as_usize()
            );
            prop_assert!(
                budgets.bytes_per_connection().as_usize()
                    >= baseline.bytes_per_connection().as_usize()
            );
            prop_assert!(
                budgets.bytes_in_flight().as_usize()
                    >= baseline.bytes_in_flight().as_usize()
            );

            if let Some(limited) = cap_nz {
                let cap_bytes = limited.get();
                let aggregate = cap_bytes.saturating_mul(ASSEMBLY_CAP_AGGREGATE_MULTIPLIER);
                prop_assert!(budgets.bytes_per_message().as_usize() >= cap_bytes);
                prop_assert!(budgets.bytes_per_connection().as_usize() >= aggregate);
                prop_assert!(budgets.bytes_in_flight().as_usize() >= aggregate);
            }
        }
    }
}
