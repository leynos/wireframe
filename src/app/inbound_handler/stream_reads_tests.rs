//! Tests for how the inactivity deadline bounds one inbound read.
//!
//! The deadline ends the wait for the transport and nothing after it. Once an
//! item has been read, resolving it may hold the connection in a decoder
//! quarantine, and an expiry must not cut that pause short.

use std::time::Duration;

use futures::{StreamExt, stream};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{ReadBounds, read_event};
use crate::{
    app::{
        codec_driver::FramePipeline,
        inbound_handler::{
            frames::InboundFrames,
            recovery::{
                RecoveryCoordinator,
                test_support::{RecordingHook, protocol_failure},
            },
            stream_types::Event,
        },
        recovery_codec::DecodedItem,
    },
    codec::{RecoveryConfig, RecoveryPolicy},
    inactivity::{InactivityConfig, InactivityHandle},
};

/// Read timeout long enough that it never ends a read in these tests.
const READ_TIMEOUT_MS: u64 = 3_600_000;

/// Inactivity period, which falls due part-way through the quarantine.
const PERIOD: Duration = Duration::from_millis(5);

/// Quarantine the recovery hook imposes on a decoder failure.
const QUARANTINE: Duration = Duration::from_millis(100);

/// Build inbound state with nothing buffered.
fn idle_inbound() -> InboundFrames<DecodedItem<u8>, u8> {
    InboundFrames {
        pending: None,
        pending_since: None,
        pipeline: FramePipeline::new(None),
        message_assembly: None,
        read_deadline: None,
        evicted_streams: Vec::new(),
    }
}

#[tokio::test(start_paused = true)]
async fn an_expiry_does_not_cut_a_decoder_quarantine_short() {
    let hook = RecordingHook::new(RecoveryPolicy::Quarantine, QUARANTINE);
    let mut recovery = RecoveryCoordinator::new(Some(&hook), RecoveryConfig::default());
    let shutdown = CancellationToken::new();
    let mut inbound = idle_inbound();
    // The failure is ready at once, so the quarantine starts before the
    // deadline and is still running when the deadline passes.
    let failure = stream::iter([Ok(DecodedItem::Failure(protocol_failure()))]);
    let mut reader = failure.chain(stream::pending());
    let mut timer = InactivityHandle::armed(InactivityConfig::new(PERIOD)).timer();
    let bounds = ReadBounds::new(READ_TIMEOUT_MS, &shutdown).with_inactivity(Some(&mut timer));
    let started = Instant::now();

    let event = read_event(&mut inbound, &mut reader, &mut recovery, bounds).await;

    assert!(
        matches!(event, Event::Tick),
        "a quarantined failure resumes the read as an ordinary wake-up"
    );
    assert_eq!(started.elapsed(), QUARANTINE, "the pause runs to its end");
}

#[tokio::test(start_paused = true)]
async fn an_expiry_ends_the_wait_for_a_silent_transport() {
    let mut recovery = RecoveryCoordinator::new(None, RecoveryConfig::default());
    let shutdown = CancellationToken::new();
    let mut inbound = idle_inbound();
    let mut reader = stream::pending::<std::io::Result<DecodedItem<u8>>>();
    let mut timer = InactivityHandle::armed(InactivityConfig::new(PERIOD)).timer();
    let bounds = ReadBounds::new(READ_TIMEOUT_MS, &shutdown).with_inactivity(Some(&mut timer));
    let started = Instant::now();

    let event = read_event(&mut inbound, &mut reader, &mut recovery, bounds).await;

    assert!(matches!(event, Event::InactivityDue));
    assert_eq!(started.elapsed(), PERIOD);
}
