//! Unit coverage for the server-wide drain signal.

use std::time::Duration;

use futures::FutureExt;
use tokio::time::Instant;

use super::DrainSignal;

#[tokio::test(start_paused = true)]
async fn an_unrequested_drain_never_fires() {
    let drain = DrainSignal::default();

    assert!(
        drain.requested().now_or_never().is_none(),
        "a drain nobody requested must not wake a connection"
    );
    assert!(
        drain.expired().now_or_never().is_none(),
        "a drain nobody requested has no deadline to pass"
    );
}

#[tokio::test(start_paused = true)]
async fn a_requested_drain_reports_its_deadline_and_then_expires() {
    const DEADLINE: Duration = Duration::from_secs(3);
    let drain = DrainSignal::default();
    let observer = drain.clone();
    let started = Instant::now();

    drain.request(DEADLINE);

    assert_eq!(
        observer.requested().await,
        Some(started + DEADLINE),
        "every clone observes the requested deadline"
    );
    assert!(
        observer.expired().now_or_never().is_none(),
        "the drain has its whole deadline left"
    );
    observer.expired().await;
    assert_eq!(
        started.elapsed(),
        DEADLINE,
        "the drain expires exactly at its deadline"
    );
}

#[tokio::test(start_paused = true)]
async fn the_first_drain_request_keeps_its_deadline() {
    const FIRST: Duration = Duration::from_secs(10);
    let drain = DrainSignal::default();
    let started = Instant::now();

    drain.request(FIRST);
    drain.request(Duration::ZERO);
    drain.request(Duration::from_secs(60));

    assert_eq!(
        drain.requested().await,
        Some(started + FIRST),
        "a later request neither shortens nor extends the drain"
    );
}
