//! Plain stop interrupts pending setup. Drain completes while a handler or
//! a transport write cannot make progress.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::{
    net::TcpStream,
    sync::{Notify, oneshot},
    time::{Instant, timeout},
};
use wireframe::{
    adapter::{ConnectionDrain, NativeApp},
    server::WireframeServer,
};

use super::support::{
    LineFraming,
    PendingWrite,
    Recorder,
    TestAdapter,
    TestHandler,
    TestResult,
    duplex,
    prepare,
    write_line,
};

#[tokio::test]
async fn plain_stop_cancels_pending_setup_without_teardown() -> TestResult {
    let recorder = Recorder::default();
    let adapter = TestAdapter::new(recorder.clone(), Arc::new(AtomicUsize::new(0)));
    let handler = TestHandler::new(recorder.clone());
    let entered = Arc::new(Notify::new());
    let setup_entered = Arc::clone(&entered);
    let teardown = recorder.clone();
    let app = NativeApp::new(adapter, LineFraming::default(), handler)
        .on_connection_setup(move || {
            let started = Arc::clone(&setup_entered);
            async move {
                started.notify_one();
                std::future::pending::<()>().await;
            }
        })?
        .on_connection_teardown(move |()| {
            teardown.push("unexpected teardown");
            std::future::ready(())
        })?;
    let server = WireframeServer::new(move || app.clone())
        .workers(1)
        .bind("127.0.0.1:0".parse()?)?;
    let addr = server.local_addr().ok_or("bound server has no address")?;
    let shutdown = server.spawn().await?;
    let client = TcpStream::connect(addr).await?;
    timeout(Duration::from_secs(30), entered.notified())
        .await
        .map_err(|_| "setup never started")?;
    // Keep the peer open so only the worker stop can release setup.
    shutdown.stop();
    timeout(Duration::from_secs(30), shutdown.drained())
        .await
        .map_err(|_| "plain stop did not release pending setup")??;
    drop(client);
    if recorder.has("unexpected teardown") {
        return Err("teardown ran without completed setup".into());
    }
    Ok(())
}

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

/// Drain must finish promptly while the driver's reply write is pending.
///
/// The instrumented writer reports `Pending` for every write after the first
/// few bytes and signals the test, so the drain is requested only once a write
/// is deterministically observed pending, not inferred from timing.
#[tokio::test]
async fn drain_completes_while_a_write_is_pending() -> TestResult {
    let recorder = Recorder::default();
    let drops = Arc::new(AtomicUsize::new(0));
    let adapter = TestAdapter::new(recorder.clone(), Arc::clone(&drops));
    let handler = TestHandler::new(recorder.clone());
    let framing = LineFraming::new(65_536, 65_536);
    let prepared = prepare(NativeApp::new(adapter, framing, handler)).await?;
    let (mut client, server) = duplex();
    let blocked = Arc::new(AtomicBool::new(false));
    let notify = Arc::new(Notify::new());
    let transport = PendingWrite::new(server, 8, Arc::clone(&blocked), Arc::clone(&notify));
    let drain = ConnectionDrain::default();
    let task = tokio::spawn({
        let connection = Arc::clone(&prepared);
        let connection_drain = drain.clone();
        async move {
            connection
                .handle_connection_with_drain(transport, connection_drain)
                .await
        }
    });
    write_line(&mut client, b"Dpayload").await?;
    timeout(Duration::from_secs(30), notify.notified())
        .await
        .map_err(|_| "the reply write never became pending")?;
    if !blocked.load(Ordering::SeqCst) {
        return Err("write was not reported pending before drain".into());
    }
    let started = Instant::now();
    if !drain.request(Duration::from_secs(10)) {
        return Err("the first drain request must be accepted".into());
    }
    let joined = timeout(Duration::from_secs(30), task)
        .await
        .map_err(|_| "drain did not finish while the reply write was pending")?;
    joined??;
    let elapsed = started.elapsed();
    if elapsed >= Duration::from_secs(5) {
        return Err(format!("drain waited {elapsed:?} for a pending write").into());
    }
    let events = recorder.snapshot();
    if events.iter().any(|event| event.starts_with("abandon:")) {
        return Err(format!("completed operation must not be abandoned: {events:?}").into());
    }
    if drops.load(Ordering::Relaxed) != 1 {
        return Err("the completed context must drop exactly once".into());
    }
    Ok(())
}
