//! Regression tests for guarded receiving-server cleanup.

use std::panic::AssertUnwindSafe;

use futures::FutureExt as _;
use tokio::sync::oneshot;

use super::ReceivingServer;
use crate::{test_helpers::ServerTaskGuard, testkit::TestResult};

#[tokio::test]
async fn receiving_server_aborts_and_awaits_before_resuming_callback_panic() {
    let (started_tx, started_rx) = oneshot::channel();
    let (dropped_tx, mut dropped_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        let _signal = DropSignal(Some(dropped_tx));
        let _send_result = started_tx.send(());
        std::future::pending::<Vec<Vec<u8>>>().await
    });
    started_rx
        .await
        .expect("the server task must start before the callback");
    let server = ReceivingServer {
        addr: "127.0.0.1:1"
            .parse()
            .expect("a syntactically valid address"),
        handle: ServerTaskGuard::new(handle),
    };

    let outcome = AssertUnwindSafe(server.run_guarded(
        |_addr| -> std::future::Ready<TestResult<()>> {
            panic!("callback panicked before returning its future")
        },
    ))
    .catch_unwind()
    .await;

    assert!(
        outcome.is_err(),
        "the synchronous callback panic must resume after cleanup"
    );
    assert!(
        dropped_rx.try_recv().is_ok(),
        "the server task must be aborted and awaited before the panic resumes"
    );
}

/// Signal when the spawned test task is dropped.
struct DropSignal(Option<oneshot::Sender<()>>);

impl Drop for DropSignal {
    fn drop(&mut self) {
        if let Some(sender) = self.0.take() {
            let _send_result = sender.send(());
        }
    }
}
