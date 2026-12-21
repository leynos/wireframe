//! Finite scripted writers must finish after their client body succeeds.

use super::*;

#[tokio::test]
async fn a_finite_writer_completes_before_its_runner_returns() {
    let (release, released) = tokio::sync::oneshot::channel();
    let (completed, mut completion) = tokio::sync::oneshot::channel();
    let task = ServerTaskGuard::new(tokio::spawn(async move {
        let _released = released.await;
        tokio::task::yield_now().await;
        let _sent = completed.send(());
        Ok(ServerOutcome::Wrote)
    }));
    let server = RawServer {
        addr: "127.0.0.1:0".parse().expect("loopback address"),
        handle: Some(task),
    };
    server
        .run_and_finish(async move |_| {
            let _released = release.send(());
            Ok(())
        })
        .await
        .expect("finite writer must finish");
    completion
        .try_recv()
        .expect("the writer must complete before returning");
}

/// Record that timeout cleanup destroyed the pending writer's state.
struct Completion(Option<tokio::sync::oneshot::Sender<()>>);

impl Drop for Completion {
    fn drop(&mut self) {
        if let Some(completed) = self.0.take() {
            let _sent = completed.send(());
        }
    }
}

#[rstest::rstest]
#[case::pending_after_success(false, "finite writer did not finish")]
#[case::early_body_error(true, "body sentinel")]
#[tokio::test(start_paused = true)]
async fn a_pending_writer_is_reaped_before_failure_returns(
    #[case] body_fails: bool,
    #[case] diagnostic: &str,
) {
    let (completed, mut completion) = tokio::sync::oneshot::channel();
    let (started, ready) = tokio::sync::oneshot::channel();
    let task = ServerTaskGuard::new(tokio::spawn(async move {
        let _completion = Completion(Some(completed));
        let _sent = started.send(());
        std::future::pending::<io::Result<ServerOutcome>>().await
    }));
    ready.await.expect("writer started");
    let server = RawServer {
        addr: "127.0.0.1:0".parse().expect("loopback address"),
        handle: Some(task),
    };
    let began = tokio::time::Instant::now();
    let result = server
        .run_and_finish(async move |_| {
            if body_fails {
                Err("body sentinel".into())
            } else {
                Ok(())
            }
        })
        .await;
    let error = result.expect_err("the pending writer or body must fail");
    assert!(error.to_string().contains(diagnostic), "{error}");
    completion
        .try_recv()
        .expect("writer destruction must finish before the error returns");
    if body_fails {
        assert_eq!(
            began.elapsed(),
            Duration::ZERO,
            "body errors must not wait for the writer bound"
        );
    } else {
        assert!(
            began.elapsed() >= WRITER_JOIN_BOUND,
            "the writer must get its configured join bound"
        );
    }
}
