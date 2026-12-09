//! Error-path tests for the supplied-transport hand-over.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use rstest::rstest;
use tokio::{io::duplex, time::timeout};
use wireframe::client::{ClientError, WireframeClient};
use wireframe_testing::TestResult;

use super::{FailingFlushStream, STEP_TIMEOUT};

/// A flush failure runs the error hook and teardown, and withholds the stream.
#[rstest]
#[tokio::test]
async fn into_transport_flush_failure_runs_hooks_once() -> TestResult {
    let (client_stream, _peer) = duplex(4096);
    let fail_flush = Arc::new(AtomicBool::new(false));
    let teardown_runs = Arc::new(AtomicUsize::new(0));
    let error_hook_runs = Arc::new(AtomicUsize::new(0));
    let teardown_counter = Arc::clone(&teardown_runs);
    let error_counter = Arc::clone(&error_hook_runs);
    let stream = FailingFlushStream {
        inner: client_stream,
        fail_flush: Arc::clone(&fail_flush),
    };

    let builder = WireframeClient::builder()
        .for_stream::<FailingFlushStream>()
        .on_connection_setup(|| async {})
        .on_connection_teardown(move |()| {
            let counter = Arc::clone(&teardown_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        })
        .on_error(move |_error: &ClientError| {
            let counter = Arc::clone(&error_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
    let client = timeout(STEP_TIMEOUT, builder.connect_with(stream)).await??;

    fail_flush.store(true, Ordering::SeqCst);
    let result = timeout(STEP_TIMEOUT, client.into_transport()).await?;
    assert!(
        result.is_err(),
        "a flush failure must not hand over the stream"
    );
    assert_eq!(
        teardown_runs.load(Ordering::SeqCst),
        1,
        "a failed hand-over must run teardown exactly once"
    );
    assert_eq!(
        error_hook_runs.load(Ordering::SeqCst),
        1,
        "a failed hand-over must run the error hook exactly once"
    );
    Ok(())
}
