//! Typed transport failures and the boundary of the preamble read deadline.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use rstest::rstest;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{Duration, sleep, timeout},
};
use tracing_test::traced_test;
use wireframe::{preamble::PreambleRejection, server::WireframeServer};
use wireframe_testing::TestResult;

use crate::typed_support::{
    OBSERVE,
    Startup,
    counted_app,
    decode,
    ensure,
    ensure_equal,
    exchange,
    with_server,
};

#[rstest]
#[case::read_timeout(false, b"T")]
#[case::half_closed_eof(true, b"I")]
#[tokio::test]
async fn timeout_and_transport_failures_are_distinct_typed_variants(
    #[case] half_close: bool,
    #[case] expected: &[u8],
) -> TestResult {
    let dispatches = Arc::new(AtomicUsize::new(0));
    let server = WireframeServer::from_app(counted_app(Arc::clone(&dispatches))?)
        .workers(1)
        .with_preamble::<u8>()
        .preamble_timeout(Duration::from_millis(100))
        .with_preamble_decoder(decode, |rejection, stream| {
            Box::pin(framework_reply(rejection, stream))
        });
    let configured = if half_close {
        server.disable_preamble_timeout()
    } else {
        server
    };
    with_server(configured, Startup::Spawn, |address| async move {
        let mut stream = TcpStream::connect(address).await?;
        stream.write_all(&[4]).await?;
        if half_close {
            stream.shutdown().await?;
        }
        let mut reply = Vec::new();
        timeout(OBSERVE, stream.read_to_end(&mut reply)).await??;
        ensure_equal(
            &(reply),
            &(expected),
            "classify framework failures without inspecting embedded I/O",
        )?;
        Ok(())
    })
    .await?;
    ensure_equal(
        &(dispatches.load(Ordering::SeqCst)),
        &(0),
        "read failures do not dispatch the app",
    )?;
    Ok(())
}

#[rstest]
#[case::success_handler(true, b"S")]
#[case::rejection_handler(false, b"F")]
#[tokio::test]
async fn the_read_deadline_does_not_time_out_success_or_rejection_callbacks(
    #[case] success: bool,
    #[case] expected: &[u8],
) -> TestResult {
    let dispatches = Arc::new(AtomicUsize::new(0));
    let server = WireframeServer::from_app(counted_app(Arc::clone(&dispatches))?)
        .workers(1)
        .with_preamble::<u8>()
        .preamble_timeout(Duration::from_millis(500))
        .on_preamble_decode_success(|_: &u8, stream| {
            Box::pin(async move {
                sleep(Duration::from_millis(700)).await;
                stream.write_all(b"S").await
            })
        })
        .with_preamble_decoder(decode, |rejection, stream| {
            Box::pin(delayed_rejection_reply(rejection, stream))
        });
    with_server(server, Startup::Spawn, |address| async move {
        let byte = if success { 3 } else { 1 };
        ensure_equal(
            &(exchange(address, &[byte]).await?),
            &(expected),
            "callbacks may outlive the read deadline",
        )?;
        Ok(())
    })
    .await?;
    ensure_equal(
        &(dispatches.load(Ordering::SeqCst)),
        &(usize::from(success)),
        "only the successful handshake enters application setup",
    )?;
    Ok(())
}

#[tokio::test]
#[traced_test]
async fn typed_callback_error_is_logged_and_never_dispatches_the_application() -> TestResult {
    let dispatches = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&calls);
    let server = WireframeServer::from_app(counted_app(Arc::clone(&dispatches))?)
        .workers(1)
        .with_preamble::<u8>()
        .with_preamble_decoder(decode, move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(io::Error::other("injected typed callback failure")) })
        });
    with_server(server, Startup::Spawn, |address| async move {
        ensure(
            exchange(address, &[1]).await?.is_empty(),
            "a failing callback still closes the connection",
        )?;
        Ok(())
    })
    .await?;
    ensure_equal(
        &(calls.load(Ordering::SeqCst)),
        &(1),
        "invoke the failed callback only once",
    )?;
    ensure_equal(
        &(dispatches.load(Ordering::SeqCst)),
        &(0),
        "callback failure cannot fall through to dispatch",
    )?;
    ensure(
        logs_contain("preamble rejection handler error"),
        "retain handler-error diagnostics",
    )?;
    Ok(())
}

/// Select a framework failure reply without inspecting an embedded I/O error.
async fn framework_reply(
    rejection: &PreambleRejection<crate::typed_support::Reason>,
    stream: &mut TcpStream,
) -> io::Result<()> {
    if rejection.decode_error().is_some() {
        return Err(io::Error::other(
            "framework failure synthesized a bincode error",
        ));
    }
    let reply: &[u8] = match rejection {
        PreambleRejection::TimedOut => b"T",
        PreambleRejection::Io { .. } => b"I",
        other => {
            return Err(io::Error::other(format!(
                "expected a framework read failure: {other:?}"
            )));
        }
    };
    stream.write_all(reply).await
}

/// Hold a recognized rejection reply beyond the read-only deadline.
async fn delayed_rejection_reply(
    rejection: &PreambleRejection<crate::typed_support::Reason>,
    stream: &mut TcpStream,
) -> io::Result<()> {
    if !matches!(rejection, PreambleRejection::Rejected(_)) {
        return Err(io::Error::other(
            "the promptly sent preamble unexpectedly timed out",
        ));
    }
    sleep(Duration::from_millis(700)).await;
    stream.write_all(b"F").await
}
