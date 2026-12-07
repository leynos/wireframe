//! Terminal-error notification tests for `ResponseStream` hook dispatch.

use std::{
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use futures::StreamExt;
use rstest::rstest;

use super::{
    frame_hooks_support::{PendingThenReady, lock_log},
    helpers::TestResult,
    streaming_infra::{
        CorrelationId,
        MessageId,
        Payload,
        TestServer,
        TestStreamEnvelope,
        spawn_malformed_server,
        spawn_mismatch_server,
        spawn_test_server,
    },
};
use crate::client::{
    ClientError,
    ClientHookError,
    FrameOrigin,
    WireframeClient,
    WireframeClientBuilder,
};

/// Handler that stays pending before recording its notification.
///
/// The delay proves the stream does not yield the error until the handler has
/// completed, rather than merely running it concurrently.
fn delayed_error_handler(
    log: Arc<Mutex<Vec<u8>>>,
) -> impl for<'a> Fn(&'a ClientError) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static
{
    move |_error| {
        let notification_log = Arc::clone(&log);
        Box::pin(async move {
            PendingThenReady::new(2).await;
            lock_log(&notification_log).push(b'N');
        })
    }
}

/// Drive one terminal stream error, asserting notification ordering.
async fn assert_notified_before_yield<F, P>(
    server: TestServer,
    configure: F,
    predicate: P,
) -> TestResult
where
    F: FnOnce(WireframeClientBuilder) -> WireframeClientBuilder,
    P: Fn(&ClientError) -> bool,
{
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut client =
        configure(WireframeClient::builder().on_error(delayed_error_handler(Arc::clone(&log))))
            .connect(server.addr)
            .await?;

    let request = TestStreamEnvelope::data(
        MessageId::new(99),
        CorrelationId::new(1),
        Payload::new(vec![]),
    );
    let mut stream = client.call_streaming::<TestStreamEnvelope>(request).await?;

    let error = stream
        .next()
        .await
        .expect("the stream must yield the terminal error")
        .expect_err("the terminal result must be an error");
    lock_log(&log).push(b'Y');

    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the error hook must complete before the caller observes the error"
    );
    assert!(predicate(&error), "unexpected terminal error: {error:?}");
    assert!(
        stream.next().await.is_none(),
        "the stream must terminate after yielding one error"
    );
    Ok(())
}

#[tokio::test]
async fn stream_hook_rejection_notifies_before_yielding() -> TestResult {
    let frames = vec![TestStreamEnvelope::data(
        MessageId::new(1),
        CorrelationId::new(1),
        Payload::new(vec![1]),
    )];
    let server = spawn_test_server(frames, true).await?;

    assert_notified_before_yield(
        server,
        |builder| {
            builder.try_after_receive(|_ctx| Err(ClientHookError::new("stream frame rejected")))
        },
        |error| {
            matches!(
                error,
                ClientError::HookRejected {
                    origin: FrameOrigin::StreamResponse,
                    ..
                }
            ) && error.should_recycle_connection()
        },
    )
    .await
}

/// A stream waiting for its error-hook notification must not report
/// termination, or a guard loop could exit before the terminal error arrives.
#[rstest]
#[tokio::test]
async fn pending_terminal_error_does_not_report_termination() -> TestResult {
    let log = Arc::new(Mutex::new(Vec::new()));
    let frames = vec![TestStreamEnvelope::data(
        MessageId::new(1),
        CorrelationId::new(1),
        Payload::new(vec![1]),
    )];
    let server = spawn_test_server(frames, true).await?;

    let mut client = WireframeClient::builder()
        .on_error(delayed_error_handler(Arc::clone(&log)))
        .try_after_receive(|_ctx| Err(ClientHookError::new("stream frame rejected")))
        .connect(server.addr)
        .await?;
    let request = TestStreamEnvelope::data(
        MessageId::new(99),
        CorrelationId::new(1),
        Payload::new(vec![]),
    );
    let mut stream = client.call_streaming::<TestStreamEnvelope>(request).await?;

    assert!(
        futures::poll!(stream.next()).is_pending(),
        "the terminal error must wait for its handler"
    );
    assert!(
        !stream.is_terminated(),
        "a stream with a pending terminal error is not terminated"
    );

    let error = stream
        .next()
        .await
        .expect("the stream must yield the terminal error")
        .expect_err("the terminal result must be an error");
    lock_log(&log).push(b'Y');

    assert!(
        matches!(
            error,
            ClientError::HookRejected {
                origin: FrameOrigin::StreamResponse,
                ..
            }
        ),
        "unexpected terminal error: {error:?}"
    );
    assert_eq!(
        &*lock_log(&log),
        b"NY",
        "the error hook must complete before the caller observes the error"
    );
    assert!(
        stream.is_terminated(),
        "termination is visible once the error is delivered"
    );
    Ok(())
}

#[tokio::test]
async fn decode_error_notifies_before_yielding() -> TestResult {
    let server = spawn_malformed_server().await?;

    assert_notified_before_yield(
        server,
        |builder| builder,
        |error| matches!(error, ClientError::Wireframe(_)),
    )
    .await
}

#[tokio::test]
async fn correlation_mismatch_notifies_before_yielding() -> TestResult {
    let server = spawn_mismatch_server(CorrelationId::new(999)).await?;

    assert_notified_before_yield(
        server,
        |builder| builder,
        |error| matches!(error, ClientError::StreamCorrelationMismatch { .. }),
    )
    .await
}

#[tokio::test]
async fn end_of_stream_notifies_before_yielding() -> TestResult {
    let server = spawn_test_server(Vec::new(), true).await?;

    assert_notified_before_yield(
        server,
        |builder| builder,
        |error| matches!(error, ClientError::Wireframe(crate::WireframeError::Io(_))),
    )
    .await
}

#[test]
fn response_stream_remains_send_and_unpin() {
    /// Fail compilation unless `T` is `Send` and `Unpin`.
    fn assert_send_unpin<T: Send + Unpin>() {}

    assert_send_unpin::<
        crate::client::ResponseStream<
            'static,
            TestStreamEnvelope,
            crate::serializer::BincodeSerializer,
            crate::rewind_stream::RewindStream<tokio::net::TcpStream>,
            (),
        >,
    >();
}
