//! Ordered observation of transport writes and the completion hook.
//!
//! The shared hook recorder logs protocol callbacks, so it cannot show that
//! the terminator reached the transport before `on_command_end` ran. This case
//! drives a prepared server over a real TCP connection whose server-side
//! transport records each flushed write into the same order log as the
//! protocol callbacks, then asserts the terminator write precedes completion.

use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use futures::stream;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
    time::{Instant, sleep},
};
use wireframe::{
    app::{Envelope, ResponseHandler, WireframeApp},
    hooks::{ConnectionContext, WireframeProtocol},
    push::PushHandle,
    response::{FrameStream, Response},
    serializer::BincodeSerializer,
    test_helpers::{JoinOutcome, ServerTaskGuard},
};
use wireframe_testing::TestResult;

use super::{
    CORRELATION,
    EVENT_TIMEOUT,
    ROUTE,
    encode_default_frame,
    read_default_frame_or_eof,
    serialize_envelope,
};

/// Protocol callback or transport write observed on one connection.
#[derive(Clone, Debug, PartialEq, Eq)]
enum OrderEvent {
    /// `on_connection_setup` ran.
    Setup,
    /// `before_send` observed this frame.
    BeforeSend(Vec<u8>),
    /// A transport flush accepted these bytes.
    Write(Vec<u8>),
    /// `stream_end_frame` ran.
    StreamEnd,
    /// `on_command_end` ran.
    CommandEnd,
}

/// Shared ordered log for one connection.
#[derive(Default)]
struct OrderLog {
    /// Observed events in order.
    events: Mutex<Vec<OrderEvent>>,
}

impl OrderLog {
    /// Append one event.
    fn record(&self, event: OrderEvent) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
    }

    /// Snapshot the events recorded so far.
    fn events(&self) -> Vec<OrderEvent> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Protocol that records its callbacks and returns `terminator` on stream end.
struct OrderProtocol {
    /// Shared order log.
    log: Arc<OrderLog>,
    /// Terminator frame returned to the connection.
    terminator: Bytes,
}

impl WireframeProtocol for OrderProtocol {
    type Frame = Bytes;
    type ProtocolError = ();

    fn on_connection_setup(&self, _handle: PushHandle<Self::Frame>, _ctx: &mut ConnectionContext) {
        self.log.record(OrderEvent::Setup);
    }

    fn before_send(&self, frame: &mut Self::Frame, _ctx: &mut ConnectionContext) {
        self.log.record(OrderEvent::BeforeSend(frame.to_vec()));
    }

    fn on_command_end(&self, _ctx: &mut ConnectionContext) {
        self.log.record(OrderEvent::CommandEnd);
    }

    fn stream_end_frame(&self, _ctx: &mut ConnectionContext) -> Option<Self::Frame> {
        self.log.record(OrderEvent::StreamEnd);
        Some(self.terminator.clone())
    }
}

/// Transport wrapper that records each flushed batch of accepted bytes.
struct LoggingTransport<T> {
    /// Wrapped transport.
    inner: T,
    /// Shared order log.
    log: Arc<OrderLog>,
    /// Bytes accepted since the last completed flush.
    pending: Arc<Mutex<Vec<u8>>>,
}

impl<T> LoggingTransport<T> {
    /// Wrap `inner` and record flushes into `log`.
    fn new(inner: T, log: Arc<OrderLog>) -> Self {
        Self {
            inner,
            log,
            pending: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for LoggingTransport<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for LoggingTransport<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(written)) = &polled
            && let Some(accepted) = buf.get(..*written)
        {
            self.pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(accepted);
        }
        polled
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let polled = Pin::new(&mut self.inner).poll_flush(cx);
        if matches!(polled, Poll::Ready(Ok(()))) {
            let flushed =
                std::mem::take(&mut *self.pending.lock().unwrap_or_else(PoisonError::into_inner));
            if !flushed.is_empty() {
                self.log.record(OrderEvent::Write(flushed));
            }
        }
        polled
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Handler that streams one envelope, so the reply ends with a terminator.
fn stream_handler(frame: Envelope) -> ResponseHandler<Envelope> {
    Arc::new(move |_request: &Envelope, _| {
        let reply = frame.clone();
        Box::pin(async move {
            let frames: FrameStream<Envelope, ()> = Box::pin(stream::iter(vec![Ok(reply)]));
            Response::Stream(frames)
        })
    })
}

/// Wait until the completion hook has been recorded.
async fn wait_for_command_end(log: &OrderLog) -> TestResult<()> {
    let deadline = Instant::now() + EVENT_TIMEOUT;
    loop {
        if log
            .events()
            .iter()
            .any(|event| matches!(event, OrderEvent::CommandEnd))
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("on_command_end did not run before the timeout".into());
        }
        sleep(Duration::from_millis(5)).await;
    }
}

/// Require two values to match, reporting `message` otherwise.
fn ensure_eq<T: PartialEq + std::fmt::Debug>(
    actual: &T,
    expected: &T,
    message: &str,
) -> TestResult<()> {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{message}: expected {expected:?}, observed {actual:?}").into())
    }
}

/// Send one request, read the reply and terminator, and wait for completion.
async fn drive_streamed_exchange(
    addr: std::net::SocketAddr,
    log: &Arc<OrderLog>,
    expected_terminator: &[u8],
) -> TestResult<()> {
    let mut client = TcpStream::connect(addr).await?;
    let request = encode_default_frame(&serialize_envelope(ROUTE, Some(CORRELATION), b"")?)?;
    client.write_all(&request).await?;
    let reply = read_default_frame_or_eof(&mut client)
        .await?
        .ok_or("the streamed reply did not arrive")?;
    let terminator_frame = read_default_frame_or_eof(&mut client)
        .await?
        .ok_or("the stream terminator did not arrive")?;
    let serialized = serialize_envelope(ROUTE, Some(CORRELATION), b"streamed")?;
    ensure_eq(
        &reply.payload,
        &serialized,
        "the streamed reply payload must match the serialized envelope",
    )?;
    ensure_eq(
        &terminator_frame.payload,
        &expected_terminator.to_vec(),
        "the terminator payload must be written as supplied",
    )?;
    wait_for_command_end(log).await?;
    drop(client);
    Ok(())
}

/// Build the expected ordered log for one streamed exchange.
fn expected_events(serialized: &[u8], terminator: &[u8]) -> TestResult<Vec<OrderEvent>> {
    Ok(vec![
        OrderEvent::Setup,
        OrderEvent::BeforeSend(serialized.to_vec()),
        OrderEvent::Write(encode_default_frame(serialized)?),
        OrderEvent::StreamEnd,
        OrderEvent::BeforeSend(terminator.to_vec()),
        OrderEvent::Write(encode_default_frame(terminator)?),
        OrderEvent::CommandEnd,
    ])
}

/// The terminator write reaches the transport before `on_command_end` runs.
#[tokio::test]
async fn streamed_reply_writes_terminator_before_command_end() -> TestResult<()> {
    let log = Arc::new(OrderLog::default());
    let terminator = Bytes::from_static(b"END");
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .route_response(
            ROUTE,
            stream_handler(Envelope::new(ROUTE, None, b"streamed".to_vec())),
        )?
        .with_protocol(OrderProtocol {
            log: Arc::clone(&log),
            terminator: terminator.clone(),
        });
    let prepared = app
        .prepare()
        .await
        .map_err(|error| format!("prepare failed: {error}"))?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server_log = Arc::clone(&log);
    let server = ServerTaskGuard::new(tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let transport = LoggingTransport::new(stream, server_log);
        prepared.handle_connection_result(transport).await
    }));

    let client_log = Arc::clone(&log);
    let expected_terminator = terminator.clone();
    let ((), outcome) = server
        .run_and_join_within(EVENT_TIMEOUT, async move {
            drive_streamed_exchange(addr, &client_log, &expected_terminator).await
        })
        .await?;
    match outcome {
        JoinOutcome::Finished(result) => result?,
        JoinOutcome::Failed(error) => return Err(format!("server task failed: {error}").into()),
        JoinOutcome::TimedOut => return Err("server task timed out".into()),
    }

    let serialized = serialize_envelope(ROUTE, Some(CORRELATION), b"streamed")?;
    ensure_eq(
        &log.events(),
        &expected_events(&serialized, &terminator)?,
        "the terminator write must precede the completion hook",
    )
}
