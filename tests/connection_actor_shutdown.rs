//! Shutdown and back-pressure tests for `ConnectionActor`.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use futures::stream;
use rstest::{fixture, rstest};
use serial_test::serial;
use tokio::time::{Duration, sleep, timeout};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use wireframe::{connection::ConnectionActor, push::PushQueues, test_helpers::ServerTaskGuard};
use wireframe_testing::{TestResult, push_expect};

#[fixture]
fn queues()
-> Result<(PushQueues<u8>, wireframe::push::PushHandle<u8>), wireframe::push::PushConfigError> {
    // Push queues with default capacities for shutdown tests
    PushQueues::<u8>::builder()
        .high_capacity(8)
        .low_capacity(8)
        .build()
}

#[fixture]
fn shutdown_token() -> CancellationToken {
    // Shutdown token for connection actor tests
    CancellationToken::new()
}

#[rstest]
#[tokio::test]
#[serial]
async fn shutdown_signal_precedence(
    queues: Result<
        (PushQueues<u8>, wireframe::push::PushHandle<u8>),
        wireframe::push::PushConfigError,
    >,
    shutdown_token: CancellationToken,
) {
    let (push_queues, handle) = queues.expect("fixture should build queues");
    shutdown_token.cancel();
    let mut actor: ConnectionActor<_, wireframe::NoProtocolError> =
        ConnectionActor::new(push_queues, handle, None, shutdown_token);
    // drop the handle after actor creation to mimic early disconnection
    let mut out = Vec::new();
    actor.run(&mut out).await.expect("actor run failed");
    assert_eq!(out, [] as [u8; 0], "out should equal [] as [u8; 0]");
}

#[rstest]
#[tokio::test]
#[serial]
async fn complete_draining_of_sources(
    queues: Result<
        (PushQueues<u8>, wireframe::push::PushHandle<u8>),
        wireframe::push::PushConfigError,
    >,
    shutdown_token: CancellationToken,
) -> TestResult {
    let (push_queues, handle) = queues.expect("fixture should build queues");
    push_expect!(handle.push_high_priority(1), "push high-priority")?;

    let stream = stream::iter(vec![Ok(2u8), Ok(3u8)]);
    let mut actor: ConnectionActor<_, wireframe::NoProtocolError> =
        ConnectionActor::new(push_queues, handle, Some(Box::pin(stream)), shutdown_token);
    // drop handle after actor setup
    let mut out = Vec::new();
    actor.run(&mut out).await.expect("actor run failed");
    assert_eq!(out, vec![1, 2, 3], "out should equal vec![1, 2, 3]");
    Ok(())
}

#[rstest]
#[tokio::test]
#[serial]
async fn interleaved_shutdown_during_stream(
    queues: Result<
        (PushQueues<u8>, wireframe::push::PushHandle<u8>),
        wireframe::push::PushConfigError,
    >,
    shutdown_token: CancellationToken,
) {
    let (push_queues, handle) = queues.expect("fixture should build queues");
    let token = shutdown_token.clone();
    let cancellation = ServerTaskGuard::new(tokio::spawn(async move {
        sleep(Duration::from_millis(50)).await;
        token.cancel();
    }));

    let stream = stream::unfold(1u8, |i| async move {
        if i <= 5 {
            sleep(Duration::from_millis(20)).await;
            Some((Ok(i), i + 1))
        } else {
            None
        }
    });
    let mut actor: ConnectionActor<_, wireframe::NoProtocolError> =
        ConnectionActor::new(push_queues, handle, Some(Box::pin(stream)), shutdown_token);
    let mut out = Vec::new();
    cancellation
        .run_and_join(async {
            actor.run(&mut out).await.expect("actor run failed");
            assert!(
                !out.is_empty() && out.len() < 5,
                "assertion failed: !out.is_empty() && out.len() < 5"
            );
            Ok::<_, wireframe_testing::TestError>(())
        })
        .await
        .expect("cancellation task must finish");
}

#[rstest]
#[tokio::test]
#[serial]
async fn push_queue_exhaustion_backpressure() -> TestResult {
    let (mut queues, handle) = PushQueues::<u8>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()
        .expect("failed to build PushQueues");
    push_expect!(handle.push_high_priority(1), "push high-priority")?;

    let blocked = timeout(Duration::from_millis(200), handle.push_high_priority(2)).await;
    assert!(blocked.is_err(), "assertion failed: blocked.is_err()");

    // clean up without exposing internal fields
    queues.close();
    Ok(())
}

#[rstest]
#[tokio::test]
#[serial]
async fn graceful_shutdown_waits_for_tasks() -> TestResult {
    let tracker = TaskTracker::new();
    let token = CancellationToken::new();

    let mut handles = Vec::new();
    let mut actors = Vec::new();
    for _ in 0..5 {
        let (queues, handle) = PushQueues::<u8>::builder()
            .high_capacity(1)
            .low_capacity(1)
            .build()?;
        let actor: ConnectionActor<_, wireframe::NoProtocolError> =
            ConnectionActor::new(queues, handle.clone(), None, token.clone());
        handles.push(handle);
        actors.push(actor);
    }
    let tasks: Vec<_> = actors
        .into_iter()
        .map(|mut actor| {
            ServerTaskGuard::new(tracker.spawn(async move {
                let mut out = Vec::new();
                actor
                    .run(&mut out)
                    .await
                    .map_err(|error| format!("actor run failed: {error:?}"))
            }))
        })
        .collect();

    token.cancel();
    tracker.close();

    let completed = timeout(Duration::from_millis(500), tracker.wait())
        .await
        .is_ok();
    let mut failure = None;
    for task in tasks {
        match task.abort_and_join().await {
            Ok(Some(Err(error))) => {
                failure.get_or_insert(error);
            }
            Err(error) => {
                failure.get_or_insert_with(|| format!("actor task failed: {error}"));
            }
            _ => {}
        }
    }
    assert!(
        completed,
        "the tracker must drain within its shutdown bound"
    );
    if let Some(error) = failure {
        return Err(error.into());
    }
    Ok(())
}

#[rstest]
#[tokio::test]
#[serial]
async fn connection_count_decrements_on_abort(
    queues: Result<
        (PushQueues<u8>, wireframe::push::PushHandle<u8>),
        wireframe::push::PushConfigError,
    >,
) {
    let (push_queues, handle) = queues.expect("fixture should build queues");
    let token = CancellationToken::new();
    token.cancel();

    let before = wireframe::connection::active_connection_count();
    let actor: ConnectionActor<_, wireframe::NoProtocolError> =
        ConnectionActor::new(push_queues, handle, None, token);
    assert_connection_count_released(actor, before).await;
}

#[rstest]
#[tokio::test]
#[serial]
async fn connection_count_decrements_on_close(
    queues: Result<
        (PushQueues<u8>, wireframe::push::PushHandle<u8>),
        wireframe::push::PushConfigError,
    >,
    shutdown_token: CancellationToken,
) {
    let (push_queues, handle) = queues.expect("fixture should build queues");
    let before = wireframe::connection::active_connection_count();
    let stream = stream::iter(vec![Ok(1u8)]);
    let actor: ConnectionActor<_, wireframe::NoProtocolError> =
        ConnectionActor::new(push_queues, handle, Some(Box::pin(stream)), shutdown_token);
    assert_connection_count_released(actor, before).await;
}

/// Check a live actor's counter increment and release through its run loop.
async fn assert_connection_count_released(
    mut actor: ConnectionActor<u8, wireframe::NoProtocolError>,
    before: u64,
) {
    let during = wireframe::connection::active_connection_count();
    assert_eq!(during, before + 1, "during should equal before + 1");
    let mut out = Vec::new();
    actor.run(&mut out).await.expect("actor run failed");
    let after = wireframe::connection::active_connection_count();
    assert_eq!(during - after, 1, "during - after should equal 1");
}
