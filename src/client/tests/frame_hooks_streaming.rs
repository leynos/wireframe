//! Outbound hook coverage for `send_streaming` chunks.

use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use rstest::rstest;

use super::frame_hooks_support::{
    counting_error_handler,
    lock_log,
    run_stateful_test,
    spawn_record_only_server,
};
use crate::client::{ClientError, ClientHookError, FrameOrigin, SendStreamingConfig};

#[tokio::test]
async fn send_streaming_runs_outbound_hooks_for_every_chunk() {
    let origins = Arc::new(Mutex::new(Vec::new()));
    let legacy_calls = Arc::new(AtomicUsize::new(0));
    let recorded_origins = Arc::clone(&origins);
    let counted = Arc::clone(&legacy_calls);

    let captured = run_stateful_test(
        move |builder| {
            builder
                .before_send(move |_bytes: &mut Vec<u8>| {
                    counted.fetch_add(1, Ordering::SeqCst);
                })
                .try_before_send(move |ctx| {
                    lock_log(&recorded_origins).push(ctx.origin());
                    Ok(())
                })
        },
        |client| {
            Box::pin(async move {
                let outcome = client
                    .send_streaming(
                        b"h",
                        &b"abcde"[..],
                        SendStreamingConfig::default().with_chunk_size(2),
                    )
                    .await?;
                assert_eq!(outcome.frames_sent(), 3, "five bytes in two-byte chunks");
                Ok(())
            })
        },
        spawn_record_only_server(),
    )
    .await
    .expect("hook harness");

    assert_eq!(
        *lock_log(&origins),
        vec![
            FrameOrigin::StreamChunk { index: 0 },
            FrameOrigin::StreamChunk { index: 1 },
            FrameOrigin::StreamChunk { index: 2 },
        ],
        "the hook must see one origin per streamed chunk"
    );
    assert_eq!(
        legacy_calls.load(Ordering::SeqCst),
        3,
        "legacy before_send hooks now run on every streamed chunk"
    );
    assert_eq!(captured.len(), 3, "the server must receive every chunk");
    assert!(
        captured
            .iter()
            .all(|frame| frame.first().copied() == Some(b'h')),
        "every chunk frame must keep the caller's header"
    );
}

#[rstest]
#[case::first_chunk(0_u64, false, 0)]
#[case::second_chunk(1_u64, true, 1)]
#[tokio::test]
async fn send_streaming_rejection_reports_origin_and_recycling(
    #[case] reject_at: u64,
    #[case] should_recycle: bool,
    #[case] frames_before_rejection: usize,
) {
    let errors = Arc::new(AtomicUsize::new(0));
    let error_counter = Arc::clone(&errors);

    let captured = run_stateful_test(
        move |builder| {
            builder
                .try_before_send(move |ctx| {
                    if ctx.origin() == (FrameOrigin::StreamChunk { index: reject_at }) {
                        Err(ClientHookError::new("chunk rejected"))
                    } else {
                        Ok(())
                    }
                })
                .on_error(counting_error_handler(error_counter))
        },
        move |client| {
            Box::pin(async move {
                let error = client
                    .send_streaming(
                        b"h",
                        &b"abcde"[..],
                        SendStreamingConfig::default().with_chunk_size(2),
                    )
                    .await
                    .expect_err("the hook must reject the streamed chunk");
                assert!(
                    matches!(
                        error,
                        ClientError::HookRejected {
                            origin: FrameOrigin::StreamChunk { index },
                            ..
                        } if index == reject_at
                    ),
                    "expected a stream chunk rejection at index {reject_at}, got {error:?}"
                );
                assert_eq!(
                    error.should_recycle_connection(),
                    should_recycle,
                    "recycling must follow the rejected chunk index"
                );
                Ok(())
            })
        },
        spawn_record_only_server(),
    )
    .await
    .expect("hook harness");

    assert_eq!(
        captured.len(),
        frames_before_rejection,
        "only chunks before the rejected index may reach the server"
    );
    assert_eq!(
        errors.load(Ordering::SeqCst),
        1,
        "the error hook must run exactly once"
    );
}

/// Record one notification after outliving the send timeout.
struct DelayedRecorder {
    /// Notifications observed.
    errors: Arc<AtomicUsize>,
    /// Set once a notification has completed.
    notified: Arc<AtomicBool>,
}

impl DelayedRecorder {
    /// Build a handler that sleeps longer than the send timeout, then records.
    fn handler(
        &self,
    ) -> impl for<'a> Fn(&'a ClientError) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync
    {
        let errors = Arc::clone(&self.errors);
        let notified = Arc::clone(&self.notified);
        move |_error| {
            let errors = Arc::clone(&errors);
            let notified = Arc::clone(&notified);
            Box::pin(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                errors.fetch_add(1, Ordering::SeqCst);
                notified.store(true, Ordering::SeqCst);
            })
        }
    }
}

#[tokio::test]
async fn streaming_rejection_survives_a_shorter_timeout() {
    let recorder = DelayedRecorder {
        errors: Arc::new(AtomicUsize::new(0)),
        notified: Arc::new(AtomicBool::new(false)),
    };
    let handler = recorder.handler();

    let captured = run_stateful_test(
        move |builder| {
            builder
                .try_before_send(|_ctx| Err(ClientHookError::new("chunk rejected")))
                .on_error(handler)
        },
        |client| {
            Box::pin(async move {
                let config = SendStreamingConfig::default()
                    .with_chunk_size(2)
                    .with_timeout(Duration::from_millis(10));
                let error = client
                    .send_streaming(b"h", &b"abcde"[..], config)
                    .await
                    .expect_err("the hook must reject the chunk");
                assert!(
                    matches!(
                        error,
                        ClientError::HookRejected {
                            origin: FrameOrigin::StreamChunk { index: 0 },
                            connection_reusable: true,
                            ..
                        }
                    ),
                    "a short timeout must not replace the rejection: {error:?}"
                );
                Ok(())
            })
        },
        spawn_record_only_server(),
    )
    .await
    .expect("hook harness");

    assert!(captured.is_empty(), "a rejected chunk must not be written");
    assert_eq!(
        recorder.errors.load(Ordering::SeqCst),
        1,
        "the error hook must run exactly once"
    );
    assert!(
        recorder.notified.load(Ordering::SeqCst),
        "the delayed handler must complete outside the timeout"
    );
}
