//! Executor-yield coverage for a large burst of routed pushes.

use super::*;
use crate::{test_helpers::ServerTaskGuard, testkit::TestError};

/// Build a client over an arbitrary in-memory transport.
fn client_over_stream<T>(stream: T) -> WireframeClient<BincodeSerializer, T>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let codec = ClientCodecConfig::default();
    WireframeClient {
        framed: Framed::new(stream, crate::client::runtime::client_framing(&codec)),
        serializer: BincodeSerializer,
        codec,
        connection_state: None,
        on_disconnect: None,
        on_error: None,
        request_hooks: RequestHooks::default(),
        tracing_config: TracingConfig::default(),
        correlation_counter: AtomicU64::new(1),
        // The fixture drives raw frame paths, so it installs no assembly layer.
        assembly: ClientAssembly::new(None, None, None, codec.max_frame_length_value()),
    }
}

/// Serialize a test frame for an in-memory transport.
fn serialize(frame: &TestStreamEnvelope) -> Bytes {
    Bytes::from(
        BincodeSerializer
            .serialize(frame)
            .expect("test frame serializes"),
    )
}

/// Write a burst of pushes and the reply, then signal the test.
async fn write_burst(
    server_io: DuplexStream,
    pushes: usize,
    ready: std::sync::Arc<Notify>,
) -> std::io::Result<()> {
    let mut framed = Framed::new(server_io, LengthDelimitedCodec::new());
    // Consume the request before writing the burst.
    let _request = framed.next().await;
    for index in 0..pushes {
        let payload = u8::try_from(index).expect("burst index fits a byte");
        if framed
            .send(serialize(&push(None, &[payload])))
            .await
            .is_err()
        {
            return Ok(());
        }
    }
    framed.send(serialize(&reply(TEST_CID, &[9]))).await?;
    ready.notify_one();
    Ok(())
}

#[tokio::test]
async fn a_burst_beyond_the_per_poll_budget_yields_the_executor() {
    const PUSH_BURST: usize = MAX_ROUTED_FRAMES_PER_POLL + 6;
    let (client_io, server_io) = duplex(64 * 1024);
    let ready = std::sync::Arc::new(Notify::new());
    let writer = ServerTaskGuard::new(tokio::spawn(write_burst(
        server_io,
        PUSH_BURST,
        std::sync::Arc::clone(&ready),
    )));

    let ((), writer_result) = writer
        .run_and_join(async move {
            let mut client = client_over_stream(client_io);
            let (mut router, mut sink) = router(PUSH_BURST + 1);
            let mut stream = client
                .call_streaming_routed::<TestStreamEnvelope, _>(request(TEST_CID), &mut router)
                .await
                .expect("routed stream");

            timeout(std::time::Duration::from_secs(5), ready.notified())
                .await
                .expect("the writer finishes its burst");
            let wake_flag = Arc::new(WakeFlag(AtomicBool::new(false)));
            let waker = futures::task::waker(Arc::clone(&wake_flag));
            let mut context = Context::from_waker(&waker);

            assert!(
                matches!(Pin::new(&mut stream).poll_next(&mut context), Poll::Pending),
                "the first poll consumes the budget and yields"
            );
            assert!(
                wake_flag.0.load(Ordering::SeqCst),
                "the budget exit must request another poll"
            );
            assert_eq!(
                drain(&mut sink),
                MAX_ROUTED_FRAMES_PER_POLL,
                "exactly the budget is consumed before yielding"
            );

            match Pin::new(&mut stream).poll_next(&mut context) {
                Poll::Ready(Some(Ok(frame))) => {
                    assert_eq!(frame.payload, vec![9], "the reply follows the burst");
                }
                other => panic!("expected the reply after the burst, got {other:?}"),
            }
            assert_eq!(
                drain(&mut sink),
                PUSH_BURST - MAX_ROUTED_FRAMES_PER_POLL,
                "the remaining pushes are delivered before the reply"
            );
            Ok::<(), TestError>(())
        })
        .await
        .expect("client work under guarded writer");
    writer_result.expect("writer task");
}

/// Records whether a stream asked to be polled again.
struct WakeFlag(AtomicBool);

impl futures::task::ArcWake for WakeFlag {
    fn wake_by_ref(arc_self: &Arc<Self>) { arc_self.0.store(true, Ordering::SeqCst); }
}

/// Drain every currently queued sink item and count it.
fn drain<P>(sink: &mut mpsc::Receiver<P>) -> usize {
    let mut count = 0;
    while sink.try_recv().is_ok() {
        count += 1;
    }
    count
}
