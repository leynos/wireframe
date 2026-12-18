//! A server stop must release a connection that is still in its handshake.
//!
//! The preamble read sits in front of the application, and a peer that sends
//! only part of its preamble keeps that read pending. When the preamble
//! timeout is disabled, nothing else bounds it, so a shutdown token that the
//! handshake does not observe would leave the socket, the task and its
//! active-connection guard alive, and `ServerShutdown::drained` would wait for
//! the peer forever.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{Notify, oneshot},
    time::timeout,
};
use wireframe::{
    app::{Envelope, WireframeApp},
    connection::active_connection_count,
    preamble::{PreambleDecodeStep, PreambleRejection},
    serializer::BincodeSerializer,
    server::WireframeServer,
};
use wireframe_testing::{TestError, TestResult, unused_listener, wait_for_server_readiness};

/// Application type served after the handshake.
type TestApp = WireframeApp<BincodeSerializer, (), Envelope>;

/// Preamble the client must send before the application is reached.
#[derive(Debug, Clone, bincode::Encode, bincode::Decode)]
struct Handshake {
    /// Magic bytes identifying the client.
    magic: [u8; 8],
    /// Protocol version the client speaks.
    version: u16,
}

/// Upper bound for observing the accepted connection.
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(20);
/// Upper bound for the drain once the stop is requested.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Wait until the server has accepted a connection.
async fn await_accepted_connection() -> TestResult {
    let deadline = Instant::now() + ACCEPT_TIMEOUT;
    while active_connection_count() == 0 {
        if Instant::now() >= deadline {
            return Err(TestError::Msg(
                "the server never accepted the connection".into(),
            ));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

/// A stop during an incomplete handshake must still drain the connection.
#[tokio::test]
async fn stop_releases_a_connection_stuck_in_its_preamble() -> TestResult {
    let server = WireframeServer::from_app(TestApp::default())
        .workers(1)
        .with_preamble::<Handshake>()
        // Without a timeout the read is bounded only by the peer or by a stop,
        // which is the case the shutdown token must cover.
        .disable_preamble_timeout();
    let listener = unused_listener()?;
    let bound = server.bind_existing_listener(listener)?;
    let addr = bound.local_addr().ok_or("server local address missing")?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let shutdown = bound.ready_signal(ready_tx).spawn().await?;
    wait_for_server_readiness(ready_rx).await?;

    let mut client = TcpStream::connect(addr).await?;
    // Half a preamble leaves the decoder waiting for the rest of the struct.
    client
        .write_all(
            &Handshake {
                magic: *b"PARTIAL!",
                version: 1,
            }
            .magic[..4],
        )
        .await?;
    client.flush().await?;
    await_accepted_connection().await?;

    // The peer stays connected and silent, so only the stop can end the read.
    shutdown.stop();

    timeout(DRAIN_TIMEOUT, shutdown.drained())
        .await
        .map_err(|_| {
            TestError::Msg("the drain waited for a peer that never finished its preamble".into())
        })??;
    Ok(())
}

/// Shutdown must cancel a typed callback that never completes its reply.
#[tokio::test]
async fn stop_cancels_a_stalled_typed_rejection_handler() -> TestResult {
    let entered = Arc::new(Notify::new());
    let callback_started = Arc::clone(&entered);
    let dispatches = Arc::new(AtomicUsize::new(0));
    let app_dispatches = Arc::clone(&dispatches);
    let app = TestApp::default().on_connection_setup(move |_connection| {
        let count = Arc::clone(&app_dispatches);
        async move {
            count.fetch_add(1, Ordering::SeqCst);
        }
    })?;
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble_decoder(
            |_: &[u8]| PreambleDecodeStep::<(), u8>::Reject(7),
            move |rejection: &PreambleRejection<u8>, _| {
                let signal = Arc::clone(&callback_started);
                Box::pin(async move { stalled_reply(rejection, &signal).await })
            },
        );
    let bound = server.bind_existing_listener(unused_listener()?)?;
    let address = bound.local_addr().ok_or("bound server has no address")?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let control = bound.ready_signal(ready_tx).spawn().await?;
    wait_for_server_readiness(ready_rx).await?;
    let mut client = TcpStream::connect(address).await?;
    timeout(ACCEPT_TIMEOUT, entered.notified()).await?;
    control.stop();
    timeout(DRAIN_TIMEOUT, control.drained()).await??;
    let mut bytes = Vec::new();
    timeout(DRAIN_TIMEOUT, client.read_to_end(&mut bytes)).await??;
    if !bytes.is_empty() {
        return Err(
            format!("cancellation should abandon the pending reply, received {bytes:?}").into(),
        );
    }
    let actual_dispatches = dispatches.load(Ordering::SeqCst);
    if actual_dispatches != 0 {
        return Err(format!(
            "cancelled rejection reached application setup {actual_dispatches} times"
        )
        .into());
    }
    Ok(())
}

/// Shutdown must cancel a typed preamble read that never completes.
///
/// The decoder never accepts the prefix, so only the stop token can end the
/// read once the deadline is disabled. Without the shutdown race the drain
/// would wait for a peer that keeps the connection open and silent.
#[tokio::test]
async fn stop_releases_a_connection_waiting_for_a_typed_preamble() -> TestResult {
    let dispatches = Arc::new(AtomicUsize::new(0));
    let app_dispatches = Arc::clone(&dispatches);
    let app = TestApp::default().on_connection_setup(move |_connection| {
        let count = Arc::clone(&app_dispatches);
        async move {
            count.fetch_add(1, Ordering::SeqCst);
        }
    })?;
    let decoder_entered = Arc::new(Notify::new());
    let decoder_signal = Arc::clone(&decoder_entered);
    let decodes = Arc::new(AtomicUsize::new(0));
    let decoder_count = Arc::clone(&decodes);
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble_decoder(
            move |_: &[u8]| {
                // Every inspection asks for another byte, so the decoder cannot
                // finish and the framework keeps reading until the stop arrives.
                decoder_count.fetch_add(1, Ordering::SeqCst);
                decoder_signal.notify_one();
                PreambleDecodeStep::<(), u8>::NeedMore { additional: 1 }
            },
            |_rejection: &PreambleRejection<u8>, _| Box::pin(async { Ok::<(), io::Error>(()) }),
        )
        .disable_preamble_timeout();
    let bound = server.bind_existing_listener(unused_listener()?)?;
    let address = bound.local_addr().ok_or("bound server has no address")?;
    let (ready_tx, ready_rx) = oneshot::channel();
    let control = bound.ready_signal(ready_tx).spawn().await?;
    wait_for_server_readiness(ready_rx).await?;

    let mut client = TcpStream::connect(address).await?;
    // One byte satisfies the first increment, then the decoder asks for more
    // and the second read stays pending because the peer sends nothing else.
    client.write_all(&[0x42]).await?;
    client.flush().await?;
    // The first call sees the empty buffer; the second proves the framework
    // consumed the byte and asked for another, so the next read must be the
    // one a stop has to cancel.
    timeout(ACCEPT_TIMEOUT, async {
        while decodes.load(Ordering::SeqCst) < 2 {
            decoder_entered.notified().await;
        }
    })
    .await
    .map_err(|_| TestError::Msg("the decoder never requested a second byte".into()))?;
    await_accepted_connection().await?;

    control.stop();
    timeout(DRAIN_TIMEOUT, control.drained())
        .await
        .map_err(|_| {
            TestError::Msg(
                "the drain waited for a peer that never finished its typed preamble".into(),
            )
        })??;

    let mut bytes = Vec::new();
    timeout(DRAIN_TIMEOUT, client.read_to_end(&mut bytes)).await??;
    if !bytes.is_empty() {
        return Err(format!(
            "a cancelled typed preamble read should send no reply, received {bytes:?}"
        )
        .into());
    }
    let actual_dispatches = dispatches.load(Ordering::SeqCst);
    if actual_dispatches != 0 {
        return Err(format!(
            "cancelled typed preamble reached application setup {actual_dispatches} times"
        )
        .into());
    }
    Ok(())
}

/// Park a valid typed rejection until the connection's shutdown race cancels it.
async fn stalled_reply(rejection: &PreambleRejection<u8>, entered: &Notify) -> io::Result<()> {
    if !matches!(rejection, PreambleRejection::Rejected(7)) {
        return Err(io::Error::other("unexpected typed rejection"));
    }
    entered.notify_one();
    std::future::pending::<io::Result<()>>().await
}
