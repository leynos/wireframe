//! Fairness and priority tests for `ConnectionActor`.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use futures::stream;
use rstest::{fixture, rstest};
use tokio::time::{self, Duration};
use tokio_util::sync::CancellationToken;
use wireframe::{
    connection::{ConnectionActor, FairnessConfig},
    push::PushQueues,
    test_helpers::ServerTaskGuard,
};
use wireframe_testing::{TestError, TestResult, push_expect};

#[fixture]
fn queues() -> TestResult<(PushQueues<u8>, wireframe::push::PushHandle<u8>)> {
    PushQueues::<u8>::builder()
        .high_capacity(8)
        .low_capacity(8)
        .build()
        .map_err(Into::into)
}

#[fixture]
fn shutdown_token() -> CancellationToken {
    // Provide a fresh cancellation token for each rstest.
    CancellationToken::new()
}

/// Drive an actor with `fairness` configured and return its output frames.
async fn run_fair_actor(
    push_queues: PushQueues<u8>,
    handle: wireframe::push::PushHandle<u8>,
    shutdown_token: CancellationToken,
    fairness: FairnessConfig,
) -> TestResult<Vec<u8>> {
    let mut actor: ConnectionActor<_, wireframe::NoProtocolError> =
        ConnectionActor::new(push_queues, handle, None, shutdown_token);
    actor.set_fairness(fairness);
    let mut out = Vec::new();
    actor
        .run(&mut out)
        .await
        .map_err(|error| std::io::Error::other(format!("actor run failed: {error:?}")))?;
    Ok(out)
}

#[rstest]
#[tokio::test]
async fn strict_priority_order(
    queues: TestResult<(PushQueues<u8>, wireframe::push::PushHandle<u8>)>,
    shutdown_token: CancellationToken,
) -> TestResult {
    let (push_queues, handle) = queues?;
    push_expect!(handle.push_low_priority(2), "push low-priority")?;
    push_expect!(handle.push_high_priority(1), "push high-priority")?;

    let stream = stream::iter(vec![Ok(3u8)]);
    let mut actor: ConnectionActor<_, wireframe::NoProtocolError> =
        ConnectionActor::new(push_queues, handle, Some(Box::pin(stream)), shutdown_token);
    let mut out = Vec::new();
    actor
        .run(&mut out)
        .await
        .map_err(|e| std::io::Error::other(format!("actor run failed: {e:?}")))?;
    assert_eq!(out, vec![1, 2, 3], "unexpected frame ordering");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn fairness_yields_low_after_burst(
    queues: TestResult<(PushQueues<u8>, wireframe::push::PushHandle<u8>)>,
    shutdown_token: CancellationToken,
) -> TestResult {
    let (push_queues, handle) = queues?;
    let fairness = FairnessConfig {
        max_high_before_low: 2,
        time_slice: None,
    };

    for n in 1..=5 {
        push_expect!(handle.push_high_priority(n), "push high-priority")?;
    }
    push_expect!(handle.push_low_priority(99), "push low-priority")?;

    let out = run_fair_actor(push_queues, handle, shutdown_token, fairness).await?;
    assert_eq!(
        out,
        vec![1, 2, 99, 3, 4, 5],
        "unexpected frame order under fairness"
    );
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum Priority {
    High,
    Low,
}

/// Push frames in the given priority order and return the expected output
/// sequence when fairness is disabled.
async fn queue_frames(
    order: &[Priority],
    handle: &wireframe::push::PushHandle<u8>,
    high_count: usize,
) -> TestResult<Vec<u8>> {
    let mut next_high = 1u8;
    let mut next_low = u8::try_from(high_count).map_err(|_| "high_count exceeds u8 range")? + 1;

    let mut highs = Vec::new();
    let mut lows = Vec::new();

    for priority in order {
        match priority {
            Priority::High => {
                push_expect!(
                    handle.push_high_priority(next_high),
                    format!("push high-priority frame {next_high}")
                )?;
                highs.push(next_high);
                next_high += 1;
            }
            Priority::Low => {
                push_expect!(
                    handle.push_low_priority(next_low),
                    format!("push low-priority frame {next_low}")
                )?;
                lows.push(next_low);
                next_low += 1;
            }
        }
    }

    Ok(highs.into_iter().chain(lows).collect())
}

// Ensure the helper correctly handles edge cases without queued frames.
#[rstest]
#[tokio::test]
async fn queue_frames_empty_input(
    queues: TestResult<(PushQueues<u8>, wireframe::push::PushHandle<u8>)>,
) -> TestResult {
    let (_, handle) = queues?;
    let priorities: &[Priority] = &[];
    let result = queue_frames(priorities, &handle, 0).await?;
    assert!(
        result.is_empty(),
        "expected empty output for empty input but got {result:?}"
    );
    Ok(())
}

#[rstest]
#[case(Vec::new())]
#[case(vec![Priority::High])]
#[case(vec![Priority::Low])]
#[case(vec![Priority::High, Priority::Low])]
#[case(vec![Priority::High; 3])]
#[case(vec![Priority::Low; 3])]
#[case(vec![Priority::High, Priority::High, Priority::High, Priority::Low, Priority::Low])]
#[case(vec![Priority::Low, Priority::Low, Priority::High, Priority::High, Priority::High])]
#[case(vec![
    Priority::High,
    Priority::Low,
    Priority::High,
    Priority::Low,
    Priority::High,
])]
#[tokio::test]
async fn processes_all_priorities_in_order(
    #[case] order: Vec<Priority>,
    queues: TestResult<(PushQueues<u8>, wireframe::push::PushHandle<u8>)>,
    shutdown_token: CancellationToken,
) -> TestResult {
    let (push_queues, handle) = queues?;
    let fairness = FairnessConfig {
        max_high_before_low: 0,
        time_slice: None,
    };

    let high_count = order.iter().filter(|p| matches!(p, Priority::High)).count();
    let expected = queue_frames(&order, &handle, high_count).await?;
    let out = run_fair_actor(push_queues, handle, shutdown_token, fairness).await?;
    assert_eq!(
        out, expected,
        "unexpected frame ordering with fairness disabled"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn fairness_yields_low_with_time_slice(
    queues: TestResult<(PushQueues<u8>, wireframe::push::PushHandle<u8>)>,
    shutdown_token: CancellationToken,
) -> TestResult {
    // Use Tokio's virtual clock so timing-dependent fairness is deterministic.
    time::pause();
    let (push_queues, handle) = queues?;
    let fairness = FairnessConfig {
        max_high_before_low: 0,
        time_slice: Some(Duration::from_millis(10)),
    };

    let mut actor: ConnectionActor<_, wireframe::NoProtocolError> =
        ConnectionActor::new(push_queues, handle.clone(), None, shutdown_token);
    actor.set_fairness(fairness);

    let actor_task = ServerTaskGuard::new(tokio::spawn(async move {
        let mut out = Vec::new();
        let result = actor
            .run(&mut out)
            .await
            .map_err(|error| std::io::Error::other(format!("actor run failed: {error:?}")));
        (result, out)
    }));

    let ((), (actor_result, out)) = actor_task
        .run_and_join(async {
            push_expect!(handle.push_high_priority(1), "push high-priority")?;
            time::advance(Duration::from_millis(5)).await;
            push_expect!(handle.push_high_priority(2), "push high-priority")?;
            time::advance(Duration::from_millis(15)).await;
            push_expect!(handle.push_low_priority(42), "push low-priority")?;
            for n in 3..=5 {
                push_expect!(handle.push_high_priority(n), "push high-priority")?;
            }
            drop(handle);
            Ok::<(), TestError>(())
        })
        .await?;
    actor_result?;

    assert!(out.contains(&42), "low-priority item was not yielded");
    let pos = out
        .iter()
        .position(|x| *x == 42)
        .ok_or("value 42 should be present")?;
    assert!(
        pos > 0 && pos < out.len() - 1,
        "low-priority item should be yielded in the middle: pos={pos}, out={out:?}"
    );
    Ok(())
}
