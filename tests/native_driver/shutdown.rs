//! Server drain completes while a handler is blocked and the peer is stalled,
//! and while the driver's write to a peer that has stopped reading is
//! backpressured.

use std::{
    sync::{Arc, atomic::AtomicUsize},
    time::Duration,
};

use tokio::{net::TcpStream, sync::oneshot, time::timeout};
use wireframe::{adapter::NativeApp, server::WireframeServer};

use super::support::{LineFraming, Recorder, TestAdapter, TestHandler, TestResult, write_line};

#[tokio::test]
async fn drain_cancels_a_blocked_handler_with_a_stalled_peer() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder.clone());
    let entered = Arc::clone(&handler.entered);
    let app = NativeApp::new(adapter, LineFraming::default(), handler);
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let server = WireframeServer::new(move || app.clone())
        .workers(1)
        .bind_existing_listener(listener)?;
    let addr = server.local_addr().ok_or("bound server has no address")?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let shutdown = server.ready_signal(ready_tx).spawn().await?;
    if ready_rx.await.is_err() {
        return Err("server exited before signalling ready".into());
    }
    let mut client = TcpStream::connect(addr).await?;
    write_line(&mut client, b"DBLOCK").await?;
    timeout(Duration::from_secs(30), entered.notified())
        .await
        .map_err(|_| "handler never started")?;
    // The peer never reads; the drain must still finish promptly.
    shutdown.stop_with_drain(Duration::from_secs(10));
    timeout(Duration::from_secs(30), shutdown.drained())
        .await
        .map_err(|_| "drain did not finish while the handler was blocked")??;
    let events = recorder.snapshot();
    if !events
        .iter()
        .any(|event| event.starts_with("abandon:") && event.ends_with(":cancelled"))
    {
        return Err(format!("blocked operation was not abandoned as cancelled: {events:?}").into());
    }
    drop(client);
    Ok(())
}

/// Size of the echo payload whose reply is large enough to exceed the socket
/// buffers a peer that stops reading leaves available.
const BACKPRESSURED_PAYLOAD: usize = 1024 * 1024;

/// Poll the recorder until `needle` appears, within `budget`.
async fn wait_for_event(recorder: &Recorder, needle: &str, budget: Duration) -> TestResult {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        if recorder.has(needle) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(
                format!("event {needle:?} did not appear: {:?}", recorder.snapshot()).into(),
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn drain_completes_while_a_write_is_backpressured() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder.clone());
    let framing = LineFraming::new(4 * 1024 * 1024, 8 * 1024 * 1024);
    let app = NativeApp::new(adapter, framing, handler);
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let server = WireframeServer::new(move || app.clone())
        .workers(1)
        .bind_existing_listener(listener)?;
    let addr = server.local_addr().ok_or("bound server has no address")?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let shutdown = server.ready_signal(ready_tx).spawn().await?;
    if ready_rx.await.is_err() {
        return Err("server exited before signalling ready".into());
    }
    let mut client = TcpStream::connect(addr).await?;
    // A small receive buffer makes the server's write fill the pipe quickly.
    socket2::SockRef::from(&client).set_recv_buffer_size(4096)?;
    let mut frame = Vec::with_capacity(BACKPRESSURED_PAYLOAD + 1);
    frame.push(b'D');
    frame.extend(std::iter::repeat_n(b'x', BACKPRESSURED_PAYLOAD));
    timeout(Duration::from_secs(30), write_line(&mut client, &frame))
        .await
        .map_err(|_| "request write did not finish")??;
    // The adapter completes the operation before the driver writes the reply;
    // seeing the completion proves the driver is now writing, not handling.
    wait_for_event(&recorder, "complete:", Duration::from_secs(30)).await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = tokio::time::Instant::now();
    shutdown.stop_with_drain(Duration::from_secs(10));
    timeout(Duration::from_secs(30), shutdown.drained())
        .await
        .map_err(|_| "drain did not finish while the write was backpressured")??;
    let elapsed = started.elapsed();
    if elapsed >= Duration::from_secs(5) {
        return Err(format!("drain waited {elapsed:?} for a backpressured write").into());
    }
    let events = recorder.snapshot();
    if events.iter().any(|event| event.starts_with("abandon:")) {
        return Err(format!("completed operation must not be abandoned: {events:?}").into());
    }
    let mut buf = vec![0_u8; 64 * 1024];
    let mut received = 0_usize;
    while let Ok(read) = client.try_read(&mut buf) {
        if read == 0 {
            break;
        }
        received += read;
    }
    let reply_len = BACKPRESSURED_PAYLOAD * 2 + 1;
    if received >= reply_len {
        return Err(format!(
            "peer received the whole {received} byte reply; the write was not backpressured"
        )
        .into());
    }
    Ok(())
}
