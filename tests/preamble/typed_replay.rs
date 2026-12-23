//! Typed preamble success preserves coalesced application frames exactly once.

use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use rstest::rstest;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
    time::timeout,
};
use wireframe::{
    app::{Envelope, WireframeApp},
    preamble::{PreambleDecodeStep, PreambleDecoder, PreambleRejection},
    serializer::{BincodeSerializer, Serializer},
    server::WireframeServer,
};
use wireframe_testing::{TestResult, encode_frame};

use crate::typed_support::{OBSERVE, Reason, Startup, ensure, ensure_equal, with_server};

#[rstest]
#[case::spawn(Startup::Spawn)]
#[case::run(Startup::RunWithShutdown)]
#[tokio::test]
async fn typed_success_replays_a_coalesced_frame_and_keeps_the_success_handler(
    #[case] startup: Startup,
) -> TestResult {
    let routes = Arc::new(AtomicUsize::new(0));
    let successes = Arc::new(AtomicUsize::new(0));
    let failures = Arc::new(AtomicUsize::new(0));
    let processed = Arc::new(Notify::new());
    let request_matches = Arc::new(AtomicBool::new(false));
    let request = Envelope::new(7, Some(99), vec![42]);
    let app = replay_application(
        &request,
        Arc::clone(&routes),
        Arc::clone(&processed),
        Arc::clone(&request_matches),
    )?;
    let encoded = BincodeSerializer.serialize(&request)?;
    let frame = encode_frame(&mut app.length_codec(), encoded)?;
    let requested = frame.len() + 1;
    let counted_success = Arc::clone(&successes);
    let counted_failure = Arc::clone(&failures);
    let server = WireframeServer::from_app(app)
        .workers(1)
        .with_preamble::<u8>()
        .on_preamble_decode_success(move |preamble: &u8, _| {
            let result = if *preamble == 3 {
                Ok(())
            } else {
                Err(io::Error::other("unexpected decoded preamble"))
            };
            counted_success.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { result })
        })
        .with_preamble_decoder(
            prefetching_decoder(requested),
            move |_: &PreambleRejection<Reason>, _| {
                counted_failure.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            },
        );
    with_server(server, startup, |address| async move {
        replay_exchange(address, &frame, &processed).await
    })
    .await?;
    ensure_equal(
        &(successes.load(Ordering::SeqCst)),
        &(1),
        "typed success invokes the existing success handler",
    )?;
    ensure_equal(
        &(routes.load(Ordering::SeqCst)),
        &(1),
        "leftovers dispatch exactly once",
    )?;
    ensure_equal(
        &(failures.load(Ordering::SeqCst)),
        &(0),
        "success never invokes the rejection callback",
    )?;
    ensure(
        request_matches.load(Ordering::SeqCst),
        "replay the payload and correlation metadata intact",
    )?;
    Ok(())
}

/// Validate the complete replayed envelope and signal actual route dispatch.
fn replay_application(
    request: &Envelope,
    route_count: Arc<AtomicUsize>,
    route_signal: Arc<Notify>,
    request_matches: Arc<AtomicBool>,
) -> TestResult<WireframeApp> {
    let expected_request = request.clone();
    let app: WireframeApp = WireframeApp::default();
    Ok(app.route(
        7,
        Arc::new(move |envelope: &Envelope, _connection| {
            request_matches.store(envelope == &expected_request, Ordering::SeqCst);
            let signal = Arc::clone(&route_signal);
            let calls = Arc::clone(&route_count);
            Box::pin(async move {
                calls.fetch_add(1, Ordering::SeqCst);
                signal.notify_one();
            })
        }),
    )?)
}

/// Coalesce handshake and frame bytes, then observe the route's ordinary reply.
async fn replay_exchange(address: SocketAddr, frame: &[u8], processed: &Notify) -> TestResult {
    let mut stream = TcpStream::connect(address).await?;
    let mut coalesced = vec![3];
    coalesced.extend_from_slice(frame);
    stream.write_all(&coalesced).await?;
    timeout(OBSERVE, processed.notified()).await?;
    stream.shutdown().await?;
    let mut response = Vec::new();
    timeout(OBSERVE, stream.read_to_end(&mut response)).await??;
    ensure(
        !response.is_empty(),
        "the replayed request produces its ordinary application reply",
    )?;
    Ok(())
}

/// Prefetch the whole coalesced frame while consuming only its preamble byte.
fn prefetching_decoder(requested: usize) -> impl PreambleDecoder<u8, Rejection = Reason> {
    move |bytes: &[u8]| {
        if bytes.len() < requested {
            PreambleDecodeStep::NeedMore {
                additional: requested - bytes.len(),
            }
        } else {
            PreambleDecodeStep::Complete {
                value: 3,
                consumed: 1,
            }
        }
    }
}
