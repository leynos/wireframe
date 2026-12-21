//! Retain connector operations until their server cleanup has settled.

use std::{future::Future, pin::Pin};

use super::*;

/// Await an operation through its watchdog, releasing parked work on expiry.
///
/// The watchdog reports a failure but never drops the future that owns cleanup.
pub(super) async fn await_retaining<F: Future>(
    mut operation: Pin<&mut F>,
    bound: Duration,
    release: impl FnOnce(),
) -> (F::Output, TestResult) {
    if let Ok(result) = timeout(bound, operation.as_mut()).await {
        (result, Ok(()))
    } else {
        release();
        let result = operation.await;
        (
            result,
            Err("the dual failure never resolved within its watchdog".into()),
        )
    }
}

/// Shut down a server unexpectedly returned by the failing connector.
async fn reject_success(
    outcome: Result<(crate::RunningWireframeServer, ()), ConnectFailure>,
) -> TestResult<ConnectFailure> {
    match outcome {
        Err(failure) => Ok(failure),
        Ok((mut server, ())) => {
            let _cleanup = server.shutdown().await;
            Err("the connector must fail".into())
        }
    }
}

#[tokio::test]
async fn a_timed_out_drain_reports_both_causes() -> TestResult {
    let release = Arc::new(Notify::new());
    let request = request_bytes()?;
    let server = WireframeServer::from_app(parked_app(Arc::clone(&release))?).workers(1);
    let options = ServerHarnessOptions::default()
        .with_readiness_timeout(Some(STEP_TIMEOUT))
        .with_shutdown_timeout(Some(DRAIN_BOUND));
    let handle = spawn_wireframe_server_with_options(server, None, options).await?;
    let addr = handle.local_addr();
    let (peer_tx, peer_rx) = oneshot::channel();
    let (proceed_tx, proceed_rx) = oneshot::channel();
    let mut connection = Box::pin(connect_ready(handle, move |ready| async move {
        parked_connector(ready, &request, peer_tx, proceed_rx).await
    }));

    let captured = tokio::select! {
        result = &mut connection => {
            release.notify_one();
            drop(proceed_tx);
            let _cleanup = reject_success(result).await;
            wait_for_listener_release(addr).await?;
            return Err("the operation resolved before its peer was captured".into());
        }
        captured = peer_rx => captured,
    };
    drop(proceed_tx);
    let mut peer = match captured {
        Ok(peer) => Some(peer),
        Err(error) => {
            release.notify_one();
            let _cleanup = reject_success(connection.await).await;
            wait_for_listener_release(addr).await?;
            return Err(format!("the connector captured no peer: {error}").into());
        }
    };
    let (outcome, watchdog) = await_retaining(connection.as_mut(), STEP_TIMEOUT, || {
        release.notify_one();
        drop(peer.take());
    })
    .await;
    // Every result is retained while the peer is released, including a failed
    // assertion and an unexpected successful server returned by the connector.
    let peer_cleanup = match peer.take() {
        Some(captured_peer) => finish_parked_peer(captured_peer, &release).await,
        None => Ok(()),
    };
    release.notify_one();
    let assertion = reject_success(outcome).await.and_then(assert_dual_failure);
    let listener_cleanup = wait_for_listener_release(addr).await;
    watchdog?;
    assertion?;
    peer_cleanup?;
    listener_cleanup
}

/// A watchdog expiry must release parked work and await its cleanup signal.
#[tokio::test]
async fn a_watchdog_expiry_keeps_ownership_until_cleanup_finishes() {
    let release = Notify::new();
    let (completed, mut completion) = oneshot::channel();
    let operation = async {
        release.notified().await;
        let _sent = completed.send(());
    };
    tokio::pin!(operation);
    let ((), watchdog) = await_retaining(operation.as_mut(), Duration::ZERO, || {
        release.notify_one();
    })
    .await;
    assert!(
        watchdog.is_err(),
        "the parked operation must exceed its bound"
    );
    completion
        .try_recv()
        .expect("cleanup finishes before the watchdog error returns");
}
