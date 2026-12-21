//! Keep observer outcomes outside timed futures through timeout cleanup.

use futures::future::join_all;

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
    let mut failures = vec![None; observers.len()];
    let completed = timeout(Duration::from_secs(1), async {
        await_observer_results(&mut observers, &mut failures).await;
        if failures.iter().any(Option::is_some) {
            return Ok(());
        }
        wait_for_listener_release(addr)
            .await
            .map_err(|error| TestCaseError::fail(format!("listener was not released: {error}")))
    })
    .await;
    // The ledger outlives the timed join, including results observed before a
    // different observer or the listener exceeded the bound.
    abort_observers(&mut observers, &mut failures).await;
    let mut diagnostics: Vec<_> = failures.into_iter().flatten().collect();
    match completed {
        Ok(Ok(())) => {}
        Ok(Err(error)) => diagnostics.insert(0, error.to_string()),
        Err(_) => diagnostics.insert(
            0,
            "server shutdown did not complete within one second".to_owned(),
        ),
    }
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(TestCaseError::fail(diagnostics.join("; ")))
    }
}

/// Consume a handle and persist its failure in the same poll as readiness.
async fn observe_one(
    index: usize,
    slot: &mut Option<tokio::task::JoinHandle<Result<(), ServerError>>>,
    failure: &mut Option<String>,
    cancelling: bool,
) {
    let Some(observer) = slot.as_mut() else {
        return;
    };
    let result = observer.await;
    *slot = None;
    *failure = observer_failure(index, result, cancelling);
}

/// Preserve abnormal server and join outcomes, accepting requested cancellation.
fn observer_failure(
    index: usize,
    result: Result<Result<(), ServerError>, tokio::task::JoinError>,
    cancelling: bool,
) -> Option<String> {
    match result {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(format!(
            "drain observer {index} returned an abnormal outcome: {error}"
        )),
        Err(error) if cancelling && error.is_cancelled() => None,
        Err(error) => Some(format!("drain observer {index} task failed: {error}")),
    }
}

/// Store each completed result in a ledger that survives cancellation of this join.
async fn await_observer_results(observers: &mut ObserverTasks, failures: &mut [Option<String>]) {
    let _observed = join_all(
        observers
            .iter_mut()
            .zip(failures)
            .enumerate()
            .map(|(index, (slot, failure))| observe_one(index, slot, failure, false)),
    )
    .await;
}

/// Abort remaining tasks and persist every result consumed during cleanup.
async fn abort_observers(observers: &mut ObserverTasks, failures: &mut [Option<String>]) {
    for observer in observers.iter().flatten() {
        observer.abort();
    }
    for (index, (slot, failure)) in observers.iter_mut().zip(failures).enumerate() {
        observe_one(index, slot, failure, true).await;
    }
}

#[path = "observer_tests.rs"]
mod tests;
