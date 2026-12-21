//! Track consumed drain-observer results through timeout cleanup.

use futures::future::join_all;
use proptest::prop_assert;

use super::{
    Duration,
    ServerError,
    SocketAddr,
    TestCaseError,
    TestCaseResult,
    timeout,
    wait_for_listener_release,
};

/// Empty slots distinguish consumed handles from observers still owned here.
pub(super) type ObserverTasks = Vec<Option<tokio::task::JoinHandle<Result<(), ServerError>>>>;

/// Observe every result and listener release under one natural-completion bound.
pub(super) async fn await_observers_and_listener_release(
    mut observers: ObserverTasks,
    addr: SocketAddr,
) -> TestCaseResult {
    let completed = timeout(Duration::from_secs(1), async {
        await_observer_results(&mut observers).await?;
        wait_for_listener_release(addr)
            .await
            .map_err(|error| TestCaseError::fail(format!("listener was not released: {error}")))?;
        Ok(())
    })
    .await;
    if let Ok(outcome) = completed {
        outcome
    } else {
        abort_observers(observers).await
    }
}

/// Clear each slot in the same poll that consumes its handle's result.
async fn observe_one(
    index: usize,
    slot: &mut Option<tokio::task::JoinHandle<Result<(), ServerError>>>,
) -> TestCaseResult {
    let Some(observer) = slot.as_mut() else {
        return Ok(());
    };
    let result = observer.await;
    *slot = None;
    let outcome = result.map_err(|error| {
        TestCaseError::fail(format!("drain observer {index} task failed: {error}"))
    })?;
    prop_assert!(
        outcome.is_ok(),
        "drain observer {index} returned an abnormal outcome: {outcome:?}"
    );
    Ok(())
}

/// Validate completed results while retaining every pending observer in its slot.
async fn await_observer_results(observers: &mut ObserverTasks) -> TestCaseResult {
    let results = join_all(
        observers
            .iter_mut()
            .enumerate()
            .map(|(index, slot)| observe_one(index, slot)),
    )
    .await;
    for result in results {
        result?;
    }
    Ok(())
}

/// Abort and await only handles whose outputs have not been consumed.
async fn abort_observers(observers: ObserverTasks) -> TestCaseResult {
    let remaining: Vec<_> = observers.into_iter().flatten().collect();
    for observer in &remaining {
        observer.abort();
    }
    let mut failures = Vec::new();
    for observer in remaining {
        if let Err(error) = observer.await {
            failures.push(error.to_string());
        }
    }
    let detail = if failures.is_empty() {
        String::new()
    } else {
        format!("; observer cleanup failed: {}", failures.join(", "))
    };
    Err(TestCaseError::fail(format!(
        "server shutdown did not complete within one second{detail}"
    )))
}

#[path = "observer_tests.rs"]
mod tests;
