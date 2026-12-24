//! Server drain completes while a handler is blocked and the peer is stalled.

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
