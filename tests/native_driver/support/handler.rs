//! Handler with a release gate for blocking driver tests.
//!
//! The handler signals entry before waiting for release so a test can stop
//! the connection while an operation is pending without relying on sleeps.

use std::sync::Arc;

use tokio::sync::Notify;
use wireframe::adapter::{NativeHandler, NativeRequestContext};

use super::{Recorder, TestAdapter, TestCompletion, TestLent, TestRequest};

/// Handler with a release gate for blocking tests.
#[derive(Clone, Debug)]
pub struct TestHandler {
    /// Shared event log.
    pub recorder: Recorder,
    /// Signalled when a `BLOCK` request enters the handler.
    pub entered: Arc<Notify>,
    /// Awaited by a `BLOCK` request before it returns.
    pub release: Arc<Notify>,
}

impl TestHandler {
    /// Build a handler sharing `recorder`.
    pub fn new(recorder: Recorder) -> Self {
        Self {
            recorder,
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        }
    }
}

impl NativeHandler<TestAdapter> for TestHandler {
    fn handle(
        &self,
        request: TestRequest,
        context: NativeRequestContext<'_>,
    ) -> impl std::future::Future<Output = TestCompletion> + Send {
        let recorder = self.recorder.clone();
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        let lent = context
            .connection()
            .state::<TestLent>()
            .map(|lent| lent.label);
        let connection_id = context.connection().connection_id();
        let ticket = format!("{:?}", context.ticket());
        async move {
            recorder.push(format!(
                "handler:{}:conn={connection_id:?}:lent={lent:?}:ticket={ticket}",
                String::from_utf8_lossy(&request.payload)
            ));
            let payload = request.payload;
            assert!(!payload.starts_with(b"PANIC"), "handler panic requested");
            if payload.starts_with(b"BLOCK") {
                entered.notify_one();
                release.notified().await;
            }
            if payload.starts_with(b"CLOSE") {
                return TestCompletion {
                    bytes: b"CLOSE".to_vec(),
                };
            }
            TestCompletion { bytes: payload }
        }
    }
}
