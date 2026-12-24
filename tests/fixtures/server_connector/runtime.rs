//! Bound BDD steps and consume the owned runtime when cooperative work stalls.

use super::{STEP_TIMEOUT, ServerConnectorWorld, TestResult, test_runtime};

impl ServerConnectorWorld {
    /// Consume the owned runtime on a step deadline before returning failure.
    pub(super) fn run_step<F: std::future::Future>(&mut self, case: F) -> TestResult<F::Output> {
        let runtime = self
            .runtime
            .take()
            .ok_or("the connector runtime was already stopped")?;
        let (retained, outcome) = test_runtime::run_on(runtime, case, STEP_TIMEOUT * 2);
        self.runtime = retained;
        outcome
    }
}

impl Drop for ServerConnectorWorld {
    fn drop(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        let owned_client = self.client.take();
        let owned_running = self.running.take();
        let (retained, _outcome) = test_runtime::run_on(
            runtime,
            async move {
                if let Some(client) = owned_client {
                    client.close().await;
                }
                if let Some(mut running) = owned_running {
                    let _cleanup = running.shutdown().await;
                }
            },
            STEP_TIMEOUT * 2,
        );
        if let Some(completed_runtime) = retained {
            let _cleanup = test_runtime::reap(completed_runtime);
        }
    }
}
