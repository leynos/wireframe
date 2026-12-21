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
