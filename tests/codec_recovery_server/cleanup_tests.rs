//! Connection failure must reap the codec-recovery server before returning.

use super::*;

/// Publish completion only once the parked server future has been destroyed.
struct Completion(Option<std::sync::mpsc::SyncSender<()>>);

impl Drop for Completion {
    fn drop(&mut self) {
        std::thread::sleep(Duration::from_millis(50));
        if let Some(completed) = self.0.take() {
            let _sent = completed.send(());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connection_error_awaits_server_destruction() -> TestResult {
    let listener = unused_listener()?;
    let address = listener.local_addr()?;
    drop(listener);
    let (completed, completion) = std::sync::mpsc::sync_channel(1);
    let (started, readiness) = oneshot::channel();
    let task = tokio::spawn(async move {
        let _completion = Completion(Some(completed));
        let _sent = started.send(());
        std::future::pending::<Result<(), ServerError>>().await
    });
    readiness.await?;
    let server = RunningServer {
        address,
        shutdown: None,
        task: Some(ServerTaskGuard::new(task)),
    };
    let result = server
        .run(async |_, _| -> TestResult { Err("unexpected connection".into()) })
        .await;
    if !matches!(result, Err(wireframe_testing::TestError::Io(_))) {
        return Err("closed listener must reject the connection".into());
    }
    completion
        .try_recv()
        .map_err(|_| "server destruction must precede the connection error")?;
    Ok(())
}
