//! Consumer rejection replies, handler precedence, and paired replacement.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use rstest::rstest;
use tokio::io::AsyncWriteExt;
use wireframe::{
    preamble::{PreambleDecodeStep, PreambleRejection},
    server::WireframeServer,
};
use wireframe_testing::{TestResult, unused_listener};

use crate::typed_support::{
    Reason,
    Startup,
    counted_app,
    decode,
    ensure_equal,
    exchange,
    rejection_reply,
    with_bound_server,
    with_server,
};

#[rstest]
#[case::wrong_magic_spawn(0, b"", Startup::Spawn)]
#[case::wrong_version_spawn(1, b"A", Startup::Spawn)]
#[case::missing_capability_spawn(2, b"B", Startup::Spawn)]
#[case::wrong_magic_run(0, b"", Startup::RunWithShutdown)]
#[case::wrong_version_run(1, b"A", Startup::RunWithShutdown)]
#[case::missing_capability_run(2, b"B", Startup::RunWithShutdown)]
#[tokio::test]
async fn three_typed_rejections_select_two_replies_or_silence(
    #[case] byte: u8,
    #[case] expected: &[u8],
    #[case] startup: Startup,
) -> TestResult {
    let dispatches = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let called = Arc::clone(&calls);
    let server = WireframeServer::from_app(counted_app(Arc::clone(&dispatches))?)
        .workers(1)
        .with_preamble::<u8>()
        .with_preamble_decoder(decode, move |rejection, stream| {
            let counted = Arc::clone(&called);
            Box::pin(async move {
                counted.fetch_add(1, Ordering::SeqCst);
                let reply = rejection_reply(rejection)?;
                stream.write_all(reply).await?;
                stream.flush().await
            })
        });
    with_server(server, startup, |address| async move {
        ensure_equal(
            &(exchange(address, &[byte]).await?),
            &(expected),
            "choose the typed reason's reply",
        )?;
        Ok(())
    })
    .await?;
    ensure_equal(
        &(calls.load(Ordering::SeqCst)),
        &(1),
        "invoke exactly one rejection callback",
    )?;
    ensure_equal(
        &(dispatches.load(Ordering::SeqCst)),
        &(0),
        "rejected peers never reach application setup",
    )?;
    Ok(())
}

/// Count legacy callback invocations without coupling its borrow lifetimes.
fn counting_legacy(
    counter: Arc<AtomicUsize>,
) -> impl for<'a> Fn(
    &'a bincode::error::DecodeError,
    &'a mut tokio::net::TcpStream,
) -> futures::future::BoxFuture<'a, io::Result<()>>
+ Send
+ Sync
+ 'static {
    move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

#[rstest]
#[case::legacy_first(false)]
#[case::legacy_last(true)]
#[tokio::test]
async fn the_typed_handler_wins_in_both_registration_orders(
    #[case] legacy_last: bool,
) -> TestResult {
    let calls = Arc::new(AtomicUsize::new(0));
    let app: wireframe::app::WireframeApp = wireframe::app::WireframeApp::default();
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble::<u8>();
    let configured = if legacy_last {
        server
    } else {
        server.on_preamble_decode_failure(counting_legacy(Arc::clone(&calls)))
    }
    .with_preamble_decoder(decode, |_rejection, stream| {
        Box::pin(async move { stream.write_all(b"T").await })
    });
    let final_server = if legacy_last {
        configured.on_preamble_decode_failure(counting_legacy(Arc::clone(&calls)))
    } else {
        configured
    };
    with_server(final_server, Startup::Spawn, |address| async move {
        ensure_equal(
            &(exchange(address, &[1]).await?),
            &(b"T"),
            "use the paired typed handler",
        )?;
        Ok(())
    })
    .await?;
    ensure_equal(
        &(calls.load(Ordering::SeqCst)),
        &(0),
        "the legacy callback stays dormant",
    )?;
    Ok(())
}

#[tokio::test]
async fn repeated_registration_replaces_both_decoder_and_handler_after_binding() -> TestResult {
    let old_calls = Arc::new(AtomicUsize::new(0));
    let stale = Arc::clone(&old_calls);
    let app: wireframe::app::WireframeApp = wireframe::app::WireframeApp::default();
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble::<u8>()
        .with_preamble_decoder(
            |_: &[u8]| PreambleDecodeStep::<u8, _>::Rejected(Reason::WrongMagic),
            move |_, _| {
                stale.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            },
        )
        .bind_existing_listener(unused_listener()?)?
        .with_preamble_decoder(decode, |rejection, stream| {
            Box::pin(replacement_reply(rejection, stream))
        });
    with_bound_server(server, Startup::Spawn, |address| async move {
        ensure_equal(
            &(exchange(address, &[1]).await?),
            &(b"NEW"),
            "use the replacement pair",
        )?;
        Ok(())
    })
    .await?;
    ensure_equal(
        &(old_calls.load(Ordering::SeqCst)),
        &(0),
        "the replaced handler must not run",
    )?;
    Ok(())
}

#[tokio::test]
async fn changing_preamble_type_restores_the_legacy_bincode_path() -> TestResult {
    let typed_calls = Arc::new(AtomicUsize::new(0));
    let stale = Arc::clone(&typed_calls);
    let dispatches = Arc::new(AtomicUsize::new(0));
    let server = WireframeServer::from_app(counted_app(Arc::clone(&dispatches))?)
        .workers(1)
        .with_preamble::<u8>()
        .with_preamble_decoder(decode, move |_, _| {
            stale.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        })
        .with_preamble::<u8>()
        .on_preamble_decode_success(|_: &u8, stream| {
            Box::pin(async move { stream.write_all(b"LEGACY").await })
        });
    with_server(server, Startup::Spawn, |address| async move {
        ensure_equal(
            &(exchange(address, &[0]).await?),
            &(b"LEGACY"),
            "bincode accepts the previously rejected byte",
        )?;
        Ok(())
    })
    .await?;
    ensure_equal(
        &(typed_calls.load(Ordering::SeqCst)),
        &(0),
        "with_preamble drops the typed pair",
    )?;
    ensure_equal(
        &(dispatches.load(Ordering::SeqCst)),
        &(1),
        "the legacy success reaches application setup",
    )?;
    Ok(())
}

/// Confirm that the replacement decoder ran before writing its distinct reply.
async fn replacement_reply(
    rejection: &PreambleRejection<Reason>,
    stream: &mut tokio::net::TcpStream,
) -> io::Result<()> {
    if !matches!(
        rejection,
        PreambleRejection::Rejected(Reason::UnsupportedVersion)
    ) {
        return Err(io::Error::other("the replacement decoder did not run"));
    }
    stream.write_all(b"NEW").await
}
