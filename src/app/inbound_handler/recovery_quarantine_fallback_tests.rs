//! Paused-clock regression tests for the quarantine pause fallback.
//!
//! With Tokio time paused, the converted assembly deadline can fall due before
//! the state's real clock reaches it. The first wake then purges nothing and
//! the fallback path runs. These tests pin the fallback to the original pause
//! deadline and to shutdown.

use super::*;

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
        elapsed >= pause,
        "the pause must not end before its deadline, took {elapsed:?}"
    );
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
        elapsed >= Duration::from_millis(30),
        "the shutdown must fire before the fallback ends, took {elapsed:?}"
    );
    assert!(
        elapsed < pause,
        "a shutdown must end the fallback before the pause deadline"
    );
}
