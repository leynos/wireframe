//! Finite-server timeouts and early body errors reap the guarded task.

use super::*;

/// Publish cancellation completion when a pending server is destroyed.
struct Completion(Option<tokio::sync::oneshot::Sender<()>>);

impl Drop for Completion {
    fn drop(&mut self) {
        if let Some(completed) = self.0.take() {
            let _sent = completed.send(());
        }
    }
}

#[rstest]
#[case::pending_after_success(false, "finite server did not finish")]
#[case::early_body_error(true, "body sentinel")]
#[tokio::test(start_paused = true)]
async fn finite_server_failure_reaps_before_returning(
    #[case] body_fails: bool,
    #[case] diagnostic: &str,
) {
    let (completed, mut completion) = tokio::sync::oneshot::channel();
    let (started, ready) = tokio::sync::oneshot::channel();
    let task = ServerTaskGuard::new(tokio::spawn(async move {
        let _completion = Completion(Some(completed));
        let _sent = started.send(());
        std::future::pending::<()>().await;
    }));
    ready.await.expect("server started");
    let began = tokio::time::Instant::now();
    let result = run_finite_server(task, async move {
        if body_fails {
            Err("body sentinel".into())
        } else {
            Ok(())
        }
    })
    .await;
    let error = result.expect_err("the pending server or body must fail");
    assert!(error.to_string().contains(diagnostic), "{error}");
    completion
        .try_recv()
        .expect("server cancellation must finish before the error returns");
    if body_fails {
        assert_eq!(
            began.elapsed(),
            Duration::ZERO,
            "body errors must not wait for the natural-join bound"
        );
    } else {
        assert!(
            began.elapsed() >= SERVER_JOIN_BOUND,
            "the natural join must get its configured bound"
        );
    }
}
