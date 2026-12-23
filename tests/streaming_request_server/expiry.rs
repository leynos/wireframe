//! Expiry of a streaming assembly while the connection waits for a frame.
//!
//! The connection purges at the start of a step and can then wait for the
//! next frame, so a deadline can pass during that wait. A continuation that
//! arrives afterwards must fail the waiting body with a timeout, exactly
//! once, rather than with a protocol violation or a duplicate notification.

use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;
use futures::StreamExt;
use tokio::sync::Notify;
use wireframe::{
    app::StreamingHandler,
    request::{RequestBodyStream, RequestParts},
    test_helpers,
};
use wireframe_testing::{TestError, TestResult};

use super::support::{
    AppLimits,
    BUFFER_CAPACITY,
    LIVE_KEY,
    STREAM_ROUTE,
    bounded,
    close_client,
    connect,
    send_envelope,
    serve_routes_within,
};

/// Handler that signals the first chunk and records every body error kind.
///
/// It keeps polling after an error so a duplicate delivery attempt would be
/// recorded rather than hidden by an early return.
fn progressing_counting_handler(
    observed: Arc<Mutex<Vec<io::ErrorKind>>>,
    first_chunk_seen: Arc<Notify>,
) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, body: RequestBodyStream, _| {
        Box::pin(observe_body_errors(
            body,
            Arc::clone(&observed),
            Some(Arc::clone(&first_chunk_seen)),
        ))
    })
}

/// Record each body error kind, continuing until the stream ends.
async fn observe_body_errors(
    mut body: RequestBodyStream,
    observed: Arc<Mutex<Vec<io::ErrorKind>>>,
    mut first_chunk_seen: Option<Arc<Notify>>,
) -> Option<Bytes> {
    while let Some(item) = body.next().await {
        match item {
            Ok(_) => {
                if let Some(notify) = first_chunk_seen.take() {
                    notify.notify_one();
                }
            }
            Err(error) => {
                if let Ok(mut kinds) = observed.lock() {
                    kinds.push(error.kind());
                }
            }
        }
    }
    None
}

/// Wait until the handler has recorded at least one terminal error.
async fn wait_for_a_recorded_error(observed: &Arc<Mutex<Vec<io::ErrorKind>>>) -> TestResult<()> {
    bounded("the body observing its terminal error", async {
        loop {
            let recorded = {
                let kinds = observed.lock().map_err(|_| "observed kinds poisoned")?;
                !kinds.is_empty()
            };
            if recorded {
                return Ok::<(), TestError>(());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await??;
    Ok(())
}

/// A continuation after the deadline delivers one timeout to the body.
#[tokio::test]
async fn a_continuation_after_the_read_wait_deadline_times_out_once() {
    let observed = Arc::new(Mutex::new(Vec::new()));
    let first_chunk_seen = Arc::new(Notify::new());
    let server = serve_routes_within(
        AppLimits {
            frame_budget: BUFFER_CAPACITY,
            budgets: None,
            reassembly_timeout: Some(Duration::from_millis(1)),
        },
        vec![(
            STREAM_ROUTE,
            progressing_counting_handler(Arc::clone(&observed), Arc::clone(&first_chunk_seen)),
        )],
    )
    .await
    .expect("the server starts");
    server
        .run(async move |running| {
            let mut client = connect(running.address).await.expect("the client connects");

            let first = test_helpers::first_frame_payload(LIVE_KEY.into(), b"alpha", false, None)
                .expect("the first frame is well formed");
            send_envelope(&mut client, STREAM_ROUTE, &first)
                .await
                .expect("the first frame is sent");
            // The handler has the first chunk, so the partial was admitted and
            // the loop has moved on. Let the one-millisecond deadline pass while
            // it waits for the next frame.
            bounded(
                "the handler receiving the first chunk",
                first_chunk_seen.notified(),
            )
            .await
            .expect("the handler receives the first chunk");
            tokio::time::sleep(Duration::from_millis(50)).await;

            let last =
                test_helpers::continuation_frame_payload(LIVE_KEY.into(), 1.into(), b"beta", true)
                    .expect("the continuation frame is well formed");
            send_envelope(&mut client, STREAM_ROUTE, &last)
                .await
                .expect("the continuation is sent");
            wait_for_a_recorded_error(&observed)
                .await
                .expect("the body observes its error");

            // A duplicate notification would surface as a second recorded error.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let kinds = observed
                .lock()
                .expect("the observer lock is not poisoned")
                .clone();
            assert_eq!(
                kinds,
                vec![io::ErrorKind::TimedOut],
                "the body must receive exactly one timeout"
            );

            close_client(&mut client).await.expect("the client closes");
            Ok(())
        })
        .await
        .expect("the server shuts down cleanly");
}
