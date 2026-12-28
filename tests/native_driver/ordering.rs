//! Serial-driver ordering, flush and cleanup properties over real sockets.
//!
//! Compare replies on the peer socket and record write-half shutdown so
//! teardown order can be checked independently of peer scheduling.

use std::{
    io,
    pin::Pin,
    sync::{Arc, atomic::AtomicUsize},
    task::{Context, Poll},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use wireframe::adapter::NativeApp;

use super::support::{
    LineFraming,
    Recorder,
    TestAdapter,
    TestHandler,
    TestLent,
    TestResult,
    prepare,
    read_line,
    write_line,
};

type ConnectionTask = tokio::task::JoinHandle<std::io::Result<()>>;

/// Record a completed write-half shutdown independently of peer scheduling.
struct ShutdownProbe {
    stream: TcpStream,
    recorder: Recorder,
}

impl AsyncRead for ShutdownProbe {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for ShutdownProbe {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.stream).poll_shutdown(cx);
        if matches!(result, Poll::Ready(Ok(()))) {
            self.recorder.push("transport:shutdown-complete");
        }
        result
    }
}

/// Start a listener and accept one connection on a background task.
async fn accept_one<C>(
    prepared: Arc<wireframe::adapter::PreparedNativeApp<TestAdapter, LineFraming, TestHandler, C>>,
    recorder: Recorder,
) -> Result<(TcpStream, ConnectionTask), Box<dyn std::error::Error + Send + Sync>>
where
    C: Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let client = TcpStream::connect(addr).await?;
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        prepared
            .handle_connection_result(ShutdownProbe { stream, recorder })
            .await
    });
    Ok((client, task))
}

/// Observe the connection result so a late panic cannot pass unnoticed.
async fn finish_connection(task: ConnectionTask) -> TestResult {
    timeout(Duration::from_secs(30), task).await???;
    Ok(())
}

/// Use the same serial connection for both ordering scenarios.
async fn ordered_connection()
-> Result<(TcpStream, ConnectionTask), Box<dyn std::error::Error + Send + Sync>> {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder.clone());
    let prepared = prepare(NativeApp::new(adapter, LineFraming::default(), handler)).await?;
    accept_one(prepared, recorder).await
}

#[tokio::test]
async fn pipelined_requests_reply_in_request_order() -> TestResult {
    let (mut client, task) = ordered_connection().await?;
    write_line(&mut client, b"Dfirst").await?;
    write_line(&mut client, b"Dsecond").await?;
    let first = read_line(&mut client).await?;
    let second = read_line(&mut client).await?;
    if first != b"first:first" || second != b"second:second" {
        return Err(format!("replies out of order: {first:?} then {second:?}").into());
    }
    client.shutdown().await?;
    finish_connection(task).await
}

#[tokio::test]
async fn actions_within_one_frame_run_in_emission_order() -> TestResult {
    let (mut client, task) = ordered_connection().await?;
    // `M` emits a control frame and then a dispatch in the same classify call.
    // Reversing the action loop would write the dispatch reply first.
    write_line(&mut client, b"MPING").await?;
    let first = read_line(&mut client).await?;
    let second = read_line(&mut client).await?;
    if first != b"CTRL" || second != b"PING:PING" {
        return Err(
            format!("one frame's actions ran out of order: {first:?} then {second:?}").into(),
        );
    }
    client.shutdown().await?;
    finish_connection(task).await
}

#[tokio::test]
async fn control_frame_is_written_before_the_blocked_handler() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder.clone());
    let entered = Arc::clone(&handler.entered);
    let release = Arc::clone(&handler.release);
    let prepared = prepare(NativeApp::new(adapter, LineFraming::default(), handler)).await?;
    let (mut client, task) = accept_one(prepared, recorder).await?;
    write_line(&mut client, b"MBLOCK").await?;
    let control = read_line(&mut client).await?;
    if control != b"CTRL" {
        return Err(format!("control frame must arrive first, got {control:?}").into());
    }
    timeout(Duration::from_secs(30), entered.notified())
        .await
        .map_err(|_| "handler did not start after control was flushed")?;
    release.notify_one();
    let reply = read_line(&mut client).await?;
    if reply != b"BLOCK:BLOCK" {
        return Err(format!("dispatch reply changed: {reply:?}").into());
    }
    client.shutdown().await?;
    finish_connection(task).await
}

#[tokio::test]
async fn teardown_runs_after_the_transport_is_shut_down() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder.clone());
    let teardown_recorder = recorder.clone();
    let app = NativeApp::new(adapter, LineFraming::default(), handler)
        .on_connection_setup(|| async { TestLent { label: "lent" } })?
        .on_connection_teardown(move |_lent: TestLent| {
            // Sample at callback entry, before the returned future can yield.
            let closed = teardown_recorder.has("transport:shutdown-complete");
            teardown_recorder.push(format!("teardown:shutdown={closed}"));
            std::future::ready(())
        })?;
    let prepared = prepare(app).await?;
    let (mut client, task) = accept_one(prepared, recorder.clone()).await?;
    write_line(&mut client, b"N").await?;
    client.shutdown().await?;
    let mut tail = Vec::new();
    let read = timeout(Duration::from_secs(30), client.read_to_end(&mut tail))
        .await
        .map_err(|_| "peer did not observe transport shutdown")??;
    if read != 0 || !tail.is_empty() {
        return Err(format!("unexpected bytes before EOF: {tail:?}").into());
    }
    finish_connection(task).await?;
    if !recorder.has("teardown:shutdown=true") {
        return Err(format!(
            "shutdown was incomplete at teardown entry: {:?}",
            recorder.snapshot()
        )
        .into());
    }
    Ok(())
}
