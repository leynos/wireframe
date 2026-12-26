//! Generated stage-order coverage over fragmentation splits.

use std::{num::NonZeroUsize, time::Duration};

use proptest::{prelude::*, test_runner::TestCaseError};

use super::{
    stage_order::{Harness, expected_events, marked},
    *,
};
use crate::fragment::FragmentationConfig;

/// Logical message cap for generated splits.
const MESSAGE_CAP: usize = 4096;

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        ..ProptestConfig::default()
    })]

    /// Every fragment runs serialize, wrap, hook, then write, once.
    #[test]
    fn fragmented_envelope_keeps_stage_order_for_generated_splits(
        frame_budget in 64_usize..=160,
        fragment_count in 1_usize..=4,
        slack in 0_usize..=8,
    ) {
        futures::executor::block_on(check_split(frame_budget, fragment_count, slack))
            .map_err(|error| TestCaseError::fail(error.to_string()))?;
    }
}

/// Send one generated split and check its stage events and sink frames.
async fn check_split(
    frame_budget: usize,
    fragments: usize,
    slack: usize,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let message_cap = NonZeroUsize::new(MESSAGE_CAP).ok_or("message cap must be non-zero")?;
    let config =
        FragmentationConfig::for_frame_budget(frame_budget, message_cap, Duration::from_secs(30))
            .ok_or("budget must support fragmentation")?;
    let cap = config.fragment_payload_cap.get();
    let payload_len = fragments
        .checked_sub(1)
        .and_then(|prior| prior.checked_mul(cap))
        .and_then(|base| base.checked_add(slack.saturating_add(1)))
        .ok_or("payload length overflowed")?;
    let mut harness = Harness::new(Some(config));
    harness
        .send(Envelope::new(7, Some(9), vec![0x5a; payload_len]), None)
        .await?;
    if harness.events() != expected_events(fragments) {
        return Err("each stage must run once per fragment".into());
    }
    let observed = harness.observed();
    let expected: Vec<Bytes> = observed.iter().map(|f| marked(f.to_vec())).collect();
    if observed.len() != fragments || harness.sink_frames() != expected {
        return Err("each fragment must reach the sink once with the hook marker".into());
    }
    Ok(())
}
