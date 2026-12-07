//! Tests for what a quarantine pause must observe and purge.
//!
//! A pause is the only recovery action that mutates connection state while the
//! connection stays alive, so it owns the tests for shutdown interleaving and
//! for discarding state that expired while it ran. The decision tests live in
//! [`super`].

use std::{num::NonZeroUsize, time::Duration};

use super::*;
use crate::{
    app::Envelope,
    fragment::{
        FragmentHeader,
        FragmentIndex,
        FragmentationConfig,
        MessageId,
        encode_fragment_payload,
    },
    message_assembler::{
        EnvelopeId,
        EnvelopeRouting,
        FirstFrameHeader,
        FirstFrameInput,
        MessageKey,
    },
};

/// Apply one quarantine pause over empty state and return its outcome.
///
/// The pipeline is empty and no assembly is live, so the pause observes only
/// its own deadline, shutdown, and the absence of anything to purge.
async fn apply_empty_pause(
    pause: Duration,
    shutdown: &CancellationToken,
) -> Option<std::io::Error> {
    let hook = RecordingHook::new(RecoveryPolicy::Quarantine, pause);
    let mut coordinator = RecoveryCoordinator::new(Some(&hook), RecoveryConfig::default());
    let mut pipeline: FramePipeline<Envelope> = FramePipeline::new(None);
    let mut message_assembly = None;
    let mut evicted = Vec::new();
    coordinator
        .apply(
            protocol_failure(),
            RecoveryState {
                pipeline: &mut pipeline,
                message_assembly: &mut message_assembly,
                evicted_streams: &mut evicted,
                shutdown,
            },
        )
        .await
}

#[tokio::test]
async fn shutdown_ends_a_quarantine_pause_early() {
    let shutdown = CancellationToken::new();
    shutdown.cancel();

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        apply_empty_pause(Duration::from_secs(3600), &shutdown),
    )
    .await;

    assert!(
        matches!(result, Ok(None)),
        "a cancelled shutdown must end the pause without a disconnect"
    );
}

#[tokio::test]
async fn quarantine_pause_completes_without_shutdown() {
    let shutdown = CancellationToken::new();

    let result = apply_empty_pause(Duration::from_millis(5), &shutdown).await;

    assert!(result.is_none(), "quarantine keeps the connection alive");
}

/// Run one quarantine pause over `assembly` and report what it evicted.
///
/// Every purge case shares this setup: a coordinator whose hook selects a
/// quarantine, a pause of zero length, and the state the pause mutates. The
/// cases then differ only in the fixture and the assertion.
async fn apply_quarantine(
    assembly: Option<MessageAssemblyState>,
) -> (
    Option<std::io::Error>,
    Option<MessageAssemblyState>,
    Vec<crate::message_assembler::StreamingAssemblyId>,
) {
    let hook = RecordingHook::new(RecoveryPolicy::Quarantine, Duration::ZERO);
    let mut coordinator = RecoveryCoordinator::new(Some(&hook), RecoveryConfig::default());
    let shutdown = CancellationToken::new();
    let mut pipeline: FramePipeline<Envelope> = FramePipeline::new(None);
    let mut message_assembly = assembly;
    let mut evicted = Vec::new();
    let error = coordinator
        .apply(
            protocol_failure(),
            RecoveryState {
                pipeline: &mut pipeline,
                message_assembly: &mut message_assembly,
                evicted_streams: &mut evicted,
                shutdown: &shutdown,
            },
        )
        .await;
    (error, message_assembly, evicted)
}

/// A pause must discard partial fragments that expired while it ran.
///
/// A buffer left over from before the pause would otherwise be reassembled
/// with fragments read afterwards, so the connection would report a frame
/// assembled from two different eras of the stream.
#[tokio::test]
async fn quarantine_pause_purges_expired_partial_fragments() {
    let hook = RecordingHook::new(RecoveryPolicy::Quarantine, Duration::ZERO);
    let mut coordinator = RecoveryCoordinator::new(Some(&hook), RecoveryConfig::default());
    let shutdown = CancellationToken::new();
    let mut pipeline: FramePipeline<Envelope> = FramePipeline::new(Some(fragment_config()));
    buffer_partial_fragment(&mut pipeline);
    assert!(
        pipeline.fragmentation_buffered_bytes() > 0,
        "the fixture must leave a partial fragment buffered"
    );
    let mut message_assembly = None;
    let mut evicted = Vec::new();

    let result = coordinator
        .apply(
            protocol_failure(),
            RecoveryState {
                pipeline: &mut pipeline,
                message_assembly: &mut message_assembly,
                evicted_streams: &mut evicted,
                shutdown: &shutdown,
            },
        )
        .await;

    assert!(result.is_none(), "a quarantine pause keeps reading");
    assert_eq!(
        pipeline.fragmentation_buffered_bytes(),
        0,
        "the pause must purge the expired partial fragment"
    );
}

/// A pause must discard assemblies that expired while it ran.
///
/// Assembly state is separate from fragmentation state: a partial message whose
/// first frame arrived before the pause would otherwise be completed by
/// continuations read afterwards, splicing two eras of the stream together.
#[tokio::test]
async fn quarantine_pause_purges_expired_message_assemblies() {
    let fixture = Some(expired_assembly());
    assert_eq!(
        fixture.as_ref().map(MessageAssemblyState::buffered_count),
        Some(1),
        "the fixture must leave one incomplete message buffered"
    );

    let (error, assembly, _) = apply_quarantine(fixture).await;

    assert!(error.is_none(), "a quarantine pause keeps reading");
    assert_eq!(
        assembly.as_ref().map(MessageAssemblyState::buffered_count),
        Some(0),
        "the pause must purge the expired assembly"
    );
}

/// An assembly state holding one incomplete message that has already expired.
fn expired_assembly() -> MessageAssemblyState {
    incomplete_assembly(1, &[0x01, 0x02], Admission::Buffered)
}

/// An assembly state holding one streaming partial that has already expired.
///
/// A streaming first frame inserts a partial that retains only its ordering and
/// byte counts, which is the entry a pause must report rather than silently
/// discard.
fn streaming_assembly() -> MessageAssemblyState {
    incomplete_assembly(2, &[], Admission::Streaming)
}

/// Which admission a fixture's first frame goes through.
#[derive(Clone, Copy)]
enum Admission {
    /// The message is assembled in full before its route runs.
    Buffered,
    /// The partial is tracked for a streaming route and retains no payload.
    Streaming,
}

/// An assembly state holding one incomplete message, admitted by `kind`.
fn incomplete_assembly(key: u64, metadata: &[u8], kind: Admission) -> MessageAssemblyState {
    incomplete_assembly_with_expiry(key, metadata, kind, Duration::ZERO)
}

/// An assembly state holding one incomplete message that expires after
/// `timeout`.
fn incomplete_assembly_with_expiry(
    key: u64,
    metadata: &[u8],
    kind: Admission,
    timeout: Duration,
) -> MessageAssemblyState {
    let mut state = MessageAssemblyState::new(
        NonZeroUsize::new(4096).expect("a non-zero message size limit"),
        timeout,
    );
    let header = FirstFrameHeader {
        message_key: MessageKey(key),
        metadata_len: metadata.len(),
        body_len: 3,
        total_body_len: Some(10),
        is_last: false,
    };
    let routing = EnvelopeRouting {
        envelope_id: EnvelopeId(u32::try_from(key).unwrap_or(0)),
        correlation_id: None,
    };
    let input = FirstFrameInput::new(&header, routing, metadata.to_vec(), b"abc")
        .expect("the frame lengths match the header");
    match kind {
        Admission::Buffered => {
            state
                .accept_first_frame(input)
                .expect("the assembly accepts a first frame");
        }
        Admission::Streaming => {
            state
                .accept_streaming_first_frame(input)
                .expect("the streaming assembly accepts a first frame");
        }
    }
    state
}

/// Fragmentation whose partial buffers expire immediately, so a purge is
/// observable without waiting for a clock.
fn fragment_config() -> FragmentationConfig {
    FragmentationConfig::for_frame_budget(
        1024,
        NonZeroUsize::new(4096).expect("a non-zero message limit"),
        Duration::ZERO,
    )
    .expect("the frame budget supports fragmentation")
}

/// Feed the pipeline the first fragment of a two-fragment message.
fn buffer_partial_fragment(pipeline: &mut FramePipeline<Envelope>) {
    let header = FragmentHeader::new(MessageId::new(9), FragmentIndex::zero(), false);
    let payload = encode_fragment_payload(header, &[1_u8, 2]).expect("the fragment encodes");
    let partial = Envelope::new(9, None, payload);
    let state = pipeline
        .fragmentation_mut()
        .expect("the fixture enables fragmentation");
    let _ = state
        .reassemble(partial)
        .expect("the first fragment is buffered");
}

/// A pause must hand the loop every streaming body its purge evicted.
///
/// Failing a body writes its reply, which a pause cannot do, so the ids are
/// staged for the loop instead of being dropped with the assemblies. Losing
/// them leaves the handler waiting for chunks that can never arrive while the
/// connection stays up.
#[tokio::test]
async fn quarantine_pause_stages_the_streaming_bodies_it_evicts() {
    let (error, _, evicted) = apply_quarantine(Some(streaming_assembly())).await;

    assert!(error.is_none(), "a quarantine pause keeps reading");
    assert_eq!(
        evicted.len(),
        1,
        "the evicted streaming body must reach the loop rather than be dropped"
    );
}

/// A pause must purge an assembly whose deadline falls inside it.
///
/// Waiting for the pause to end before sweeping would hold the partial's bytes
/// and its concurrent-assembly slot for the whole pause, which a configured
/// recovery policy may make far longer than the expiry.
#[tokio::test]
async fn quarantine_pause_purges_at_the_assembly_deadline() {
    let expiry = Duration::from_millis(20);
    let hook = RecordingHook::new(RecoveryPolicy::Quarantine, Duration::from_secs(30));
    let mut coordinator = RecoveryCoordinator::new(Some(&hook), RecoveryConfig::default());
    let shutdown = CancellationToken::new();
    let mut pipeline: FramePipeline<Envelope> = FramePipeline::new(None);
    let mut message_assembly = Some(incomplete_assembly_with_expiry(
        3,
        &[],
        Admission::Streaming,
        expiry,
    ));
    let mut evicted = Vec::new();

    {
        let apply = coordinator.apply(
            protocol_failure(),
            RecoveryState {
                pipeline: &mut pipeline,
                message_assembly: &mut message_assembly,
                evicted_streams: &mut evicted,
                shutdown: &shutdown,
            },
        );
        tokio::pin!(apply);
        // The pause is far longer than this window, so an eviction observed
        // here must have happened at the assembly deadline inside the pause.
        let still_paused = tokio::time::timeout(Duration::from_secs(1), &mut apply).await;
        assert!(
            still_paused.is_err(),
            "the quarantine pause must outlive the observation window"
        );
    }

    assert_eq!(
        evicted.len(),
        1,
        "the body must be evicted at its expiry, not at the end of the pause"
    );
}

/// A pause deadline that cannot be represented must not panic.
///
/// `Duration::MAX` reaches the pause from configuration and recovery hooks.
/// The wait treats an unrepresentable deadline as no deadline, so the pause
/// still ends when the connection shuts down.
#[tokio::test]
async fn quarantine_with_an_unrepresentable_duration_ends_on_shutdown() {
    let shutdown = CancellationToken::new();
    let cancel = shutdown.clone();
    let cancel_task = tokio::spawn(async move {
        tokio::task::yield_now().await;
        cancel.cancel();
    });

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        apply_empty_pause(Duration::MAX, &shutdown),
    )
    .await;
    cancel_task.await.expect("the cancel task runs");

    assert!(
        matches!(result, Ok(None)),
        "an unrepresentable pause ends on shutdown without a disconnect"
    );
}

/// Run one paused-runtime pause over a live assembly and report its outcome.
///
/// The assembly outlives the state's real clock while Tokio time advances, so
/// the first assembly wake purges nothing and the fallback path runs. The
/// returned duration is the virtual time the pause took. A `cancel_after`
/// schedules a shutdown at that virtual offset.
async fn apply_paused_pause(
    pause: Duration,
    expiry: Duration,
    cancel_after: Option<Duration>,
) -> (Option<std::io::Error>, Duration) {
    let shutdown = CancellationToken::new();
    let hook = RecordingHook::new(RecoveryPolicy::Quarantine, pause);
    let mut coordinator = RecoveryCoordinator::new(Some(&hook), RecoveryConfig::default());
    let mut pipeline: FramePipeline<Envelope> = FramePipeline::new(None);
    let mut message_assembly = Some(incomplete_assembly_with_expiry(
        4,
        &[],
        Admission::Streaming,
        expiry,
    ));
    let mut evicted = Vec::new();
    let cancel_task = cancel_after.map(|after| {
        let cancel = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            cancel.cancel();
        })
    });
    let started = tokio::time::Instant::now();

    let result = coordinator
        .apply(
            protocol_failure(),
            RecoveryState {
                pipeline: &mut pipeline,
                message_assembly: &mut message_assembly,
                evicted_streams: &mut evicted,
                shutdown: &shutdown,
            },
        )
        .await;
    let elapsed = started.elapsed();
    if let Some(task) = cancel_task {
        task.await.expect("the cancel task runs");
    }
    (result, elapsed)
}

/// The empty-purge fallback waits out the original pause, not a stale remainder.
#[tokio::test(start_paused = true)]
async fn quarantine_fallback_ends_at_the_original_deadline() {
    let pause = Duration::from_millis(100);
    let expiry = Duration::from_millis(20);

    let (result, elapsed) = apply_paused_pause(pause, expiry, None).await;

    assert!(result.is_none(), "the pause keeps the connection alive");
    assert!(
        elapsed < pause + Duration::from_millis(10),
        "the fallback must end at the original pause deadline, took {elapsed:?}"
    );
}

/// A shutdown during the fallback ends the pause before its deadline.
#[tokio::test(start_paused = true)]
async fn quarantine_fallback_stops_on_shutdown() {
    let pause = Duration::from_secs(60);
    let expiry = Duration::from_millis(20);

    let (result, elapsed) =
        apply_paused_pause(pause, expiry, Some(Duration::from_millis(30))).await;

    assert!(result.is_none(), "the pause keeps the connection alive");
    assert!(
        elapsed < pause,
        "a shutdown must end the fallback before the pause deadline"
    );
}
