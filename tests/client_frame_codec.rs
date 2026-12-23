//! Integration tests for a `WireframeClient` framing with a chosen
//! `FrameCodec`.
//!
//! A protocol author writes one codec and installs it on both ends:
//! `WireframeApp::with_codec` on the server and
//! `WireframeClientBuilder::with_codec` on the client. These tests run that
//! pairing over a real socket for codecs that are not length-delimited, and
//! check what reaches the wire and the request hooks.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::sync::{
    Arc,
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

use bytes::{Bytes, BytesMut};
use rstest::rstest;
use tokio_util::codec::{Decoder, Encoder};
use wireframe::{
    client::{ClientCodecConfig, SendStreamingConfig, WireframeClient},
    codec::{
        FrameCodec,
        LengthDelimitedFrameCodec,
        examples::{FixedHeaderFrameCodec, MysqlFrameCodec},
    },
    frame::LengthFormat,
    serializer::{BincodeSerializer, Serializer},
    server::WireframeServer,
    test_helpers::CloneCountingCodec,
};
use wireframe_testing::{
    CommonTestApp,
    CommonTestEnvelope,
    RunningWireframeServer,
    TestError,
    TestResult,
    echo_handler,
    spawn_wireframe_server,
};

#[path = "common/byte_sink.rs"]
mod byte_sink;
#[path = "common/tagging_codec.rs"]
mod tagging_codec;

use byte_sink::ByteSink;
use tagging_codec::{TaggingCodec, WRAP_TAG};

/// Frame limit shared by both ends of each round trip.
const FRAME_LIMIT: usize = 1024;

/// Fail the test when `condition` does not hold.
fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(TestError::Msg(message.into()))
    }
}

/// Start a single-route echo server framing with `codec`.
///
/// The returned counter records how many requests the route handled.
async fn spawn_echo_server<F: FrameCodec>(
    codec: F,
) -> TestResult<(RunningWireframeServer, Arc<AtomicUsize>)> {
    let request_count = Arc::new(AtomicUsize::new(0));
    let handler = echo_handler(&request_count);
    let factory = move || -> TestResult<_> {
        Ok(CommonTestApp::new()?
            .with_codec(codec.clone())
            .route(1, handler.clone())?)
    };
    let server = spawn_wireframe_server(WireframeServer::new(factory).workers(1)).await?;
    Ok((server, request_count))
}

/// Run one request and reply between an app and a client sharing `codec`.
async fn round_trip<F: FrameCodec>(codec: F) -> TestResult {
    let (mut server, request_count) = spawn_echo_server(codec.clone()).await?;

    let mut client = WireframeClient::builder()
        .with_codec(codec)
        .connect(server.local_addr())
        .await?;
    let request = CommonTestEnvelope::new(1, Some(7), b"shared framing".to_vec());
    let reply: CommonTestEnvelope = client.call(&request).await?;

    ensure(
        reply == request,
        format!("expected the echoed request, got {reply:?}"),
    )?;
    ensure(
        request_count.load(Ordering::SeqCst) == 1,
        "the server must route exactly one request",
    )?;

    client.close().await;
    server.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn client_round_trips_through_the_mysql_codec() -> TestResult {
    round_trip(MysqlFrameCodec::new(FRAME_LIMIT)).await
}

#[tokio::test]
async fn client_round_trips_through_the_fixed_header_codec() -> TestResult {
    round_trip(FixedHeaderFrameCodec::new(FRAME_LIMIT)).await
}

#[tokio::test]
async fn client_round_trips_through_the_server_default_codec() -> TestResult {
    round_trip(LengthDelimitedFrameCodec::new(FRAME_LIMIT)).await
}

/// Bytes `codec` writes for one frame carrying `payload`.
fn framed_bytes<F: FrameCodec>(codec: &F, payload: Vec<u8>) -> TestResult<Vec<u8>> {
    let mut wire = BytesMut::new();
    codec
        .encoder()
        .encode(codec.wrap_payload(Bytes::from(payload)), &mut wire)?;
    Ok(wire.to_vec())
}

#[tokio::test]
async fn client_writes_the_codecs_own_wire_format() -> TestResult {
    let codec = MysqlFrameCodec::new(FRAME_LIMIT);
    let message = CommonTestEnvelope::new(1, Some(3), vec![0xab; 5]);
    let expected = framed_bytes(&codec, BincodeSerializer.serialize(&message)?)?;

    let ((), received) = ByteSink::spawn()
        .await?
        .run_and_collect(|addr| async move {
            let mut client = WireframeClient::builder()
                .with_codec(codec)
                .connect(addr)
                .await?;
            client.send(&message).await?;
            client.close().await;
            Ok::<(), TestError>(())
        })
        .await?;

    ensure(
        received == expected,
        "the client must emit a MySQL header, not a length prefix",
    )
}

/// Decode a byte stream into the payloads of the frames `codec` reads.
///
/// Pass a codec whose limit is far above the client's, so only the client's
/// own codec decides how large a frame can be.
fn decoded_payloads<F: FrameCodec>(codec: &F, wire: &[u8]) -> TestResult<Vec<Vec<u8>>> {
    let mut decoder = codec.decoder();
    let mut buffer = BytesMut::from(wire);
    let mut payloads = Vec::new();
    while let Some(frame) = decoder.decode(&mut buffer)? {
        payloads.push(F::frame_payload(&frame).to_vec());
    }
    ensure(buffer.is_empty(), "the stream must end on a frame boundary")?;
    Ok(payloads)
}

#[rstest]
#[case::codec_limit_bounds_the_frame(None, 64)]
#[case::smaller_request_is_honoured(Some(16), 20)]
#[case::larger_request_is_capped(Some(4096), 64)]
#[tokio::test]
async fn send_streaming_respects_the_codec_frame_limit(
    #[case] requested_chunk_size: Option<usize>,
    #[case] expected_largest_frame: usize,
) -> TestResult {
    const HEADER: &[u8] = b"\xca\xfe\xba\xbe";
    let body: Vec<u8> = (0..200_u8).collect();
    let ((frames_sent, sent_body), wire) = ByteSink::spawn()
        .await?
        .run_and_collect(|addr| async move {
            let mut client = WireframeClient::builder()
                .with_codec(MysqlFrameCodec::new(64))
                .connect(addr)
                .await?;

            let config = requested_chunk_size
                .into_iter()
                .fold(SendStreamingConfig::default(), |config, size| {
                    config.with_chunk_size(size)
                });
            let outcome = client
                .send_streaming(HEADER, body.as_slice(), config)
                .await?;
            client.close().await;
            Ok::<_, TestError>((outcome.frames_sent(), body))
        })
        .await?;

    let payloads = decoded_payloads(&MysqlFrameCodec::new(FRAME_LIMIT), &wire)?;
    let largest = payloads.iter().map(Vec::len).max().unwrap_or(0);
    let reassembled: Vec<u8> = payloads
        .iter()
        .flat_map(|payload| payload.iter().skip(HEADER.len()).copied())
        .collect();

    ensure(
        largest == expected_largest_frame,
        format!("largest frame was {largest} bytes, expected {expected_largest_frame}"),
    )?;
    ensure(
        payloads.iter().all(|payload| payload.starts_with(HEADER)),
        "every frame must begin with the protocol header",
    )?;
    ensure(
        reassembled == sent_body,
        "the frames must reassemble the body",
    )?;
    ensure(
        usize::try_from(frames_sent)? == payloads.len(),
        "the outcome must count the frames that reached the wire",
    )
}

/// Stream a body through `codec`, whose frames are length-prefixed and end
/// with [`WRAP_TAG`], and check that every frame fits `limit`.
///
/// `TaggingCodec` appends one byte while wrapping and its encoder counts that
/// byte against the limit, so a chunk sized to the whole limit would be
/// rejected as oversized.
async fn stream_through_tagging_codec<F: FrameCodec>(codec: F, limit: usize) -> TestResult {
    let body: Vec<u8> = (0..200_u8).collect();
    let (sent_body, wire) = ByteSink::spawn()
        .await?
        .run_and_collect(|addr| async move {
            let mut client = WireframeClient::builder()
                .with_codec(codec)
                .connect(addr)
                .await?;

            client
                .send_streaming(&[], body.as_slice(), SendStreamingConfig::default())
                .await?;
            client.close().await;
            Ok::<_, TestError>(body)
        })
        .await?;

    let frames = decoded_payloads(&LengthDelimitedFrameCodec::new(FRAME_LIMIT), &wire)?;
    let largest = frames.iter().map(Vec::len).max().unwrap_or(0);
    let reassembled: Vec<u8> = frames
        .iter()
        .flat_map(|frame| frame.strip_suffix(&[WRAP_TAG]).unwrap_or(frame).to_vec())
        .collect();

    ensure(
        largest == limit,
        format!("largest frame was {largest} bytes, expected the {limit}-byte limit"),
    )?;
    ensure(
        frames.iter().all(|frame| frame.ends_with(&[WRAP_TAG])),
        "every frame must carry the codec's tag",
    )?;
    ensure(
        reassembled == sent_body,
        "the frames must reassemble the body",
    )
}

#[tokio::test]
async fn send_streaming_leaves_room_for_bytes_the_codec_adds() -> TestResult {
    stream_through_tagging_codec(TaggingCodec::new(64), 64).await
}

#[tokio::test]
async fn send_streaming_budget_survives_a_codec_wrapper() -> TestResult {
    // A wrapper that forgot to forward `max_payload_length` would report the
    // trait default and over-fill each frame by the tag byte.
    let wrapped = CloneCountingCodec::new(TaggingCodec::new(64), Arc::new(AtomicUsize::new(0)));
    stream_through_tagging_codec(wrapped, 64).await
}

#[tokio::test]
async fn send_streaming_fits_chunks_to_a_two_byte_length_prefix() -> TestResult {
    // The configured limit exceeds what a two-byte prefix can declare, so the
    // prefix, not the limit, bounds each frame.
    let codec = ClientCodecConfig::default()
        .length_format(LengthFormat::u16_be())
        .max_frame_length(100_000);
    let body: Vec<u8> = (0..=u8::MAX).cycle().take(70_000).collect();
    let (sent_body, wire) = ByteSink::spawn()
        .await?
        .run_and_collect(|addr| async move {
            let mut client = WireframeClient::builder()
                .codec_config(codec)
                .connect(addr)
                .await?;

            client
                .send_streaming(&[], body.as_slice(), SendStreamingConfig::default())
                .await?;
            client.close().await;
            Ok::<_, TestError>(body)
        })
        .await?;

    let frames = decoded_payloads(&codec, &wire)?;
    let largest = frames.iter().map(Vec::len).max().unwrap_or(0);
    ensure(
        largest == usize::from(u16::MAX),
        format!("largest frame was {largest} bytes, expected 65535"),
    )?;
    ensure(
        frames.concat() == sent_body,
        "the frames must reassemble the body",
    )
}

#[tokio::test]
async fn send_streaming_rejects_a_header_that_fills_the_codec_limit() -> TestResult {
    let (rejected, received) = ByteSink::spawn()
        .await?
        .run_and_collect(|addr| async move {
            let mut client = WireframeClient::builder()
                .with_codec(MysqlFrameCodec::new(8))
                .connect(addr)
                .await?;

            let result = client
                .send_streaming(&[0_u8; 8], &b"body"[..], SendStreamingConfig::default())
                .await;
            drop(client);
            Ok::<_, TestError>(result.is_err())
        })
        .await?;

    ensure(
        rejected,
        "a header as long as the codec's limit leaves no room for body bytes",
    )?;
    ensure(
        received.is_empty(),
        "a rejected header must not write bytes to the peer",
    )
}

#[tokio::test]
async fn request_hooks_see_the_payload_not_the_frame() -> TestResult {
    let codec = FixedHeaderFrameCodec::new(FRAME_LIMIT);
    let (mut server, _request_count) = spawn_echo_server(codec.clone()).await?;

    let sent = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::new(Mutex::new(Vec::new()));
    let (sent_log, received_log) = (Arc::clone(&sent), Arc::clone(&received));
    let mut client = WireframeClient::builder()
        .with_codec(codec)
        .before_send(move |bytes: &mut Vec<u8>| {
            if let Ok(mut log) = sent_log.lock() {
                log.clone_from(bytes);
            }
        })
        .after_receive(move |bytes: &mut BytesMut| {
            if let Ok(mut log) = received_log.lock() {
                *log = bytes.to_vec();
            }
        })
        .connect(server.local_addr())
        .await?;

    let request = CommonTestEnvelope::new(1, Some(11), b"hooked".to_vec());
    let _reply: CommonTestEnvelope = client.call(&request).await?;
    let serialized = BincodeSerializer.serialize(&request)?;

    let sent_bytes = sent.lock().map_err(|error| error.to_string())?.clone();
    let received_bytes = received.lock().map_err(|error| error.to_string())?.clone();
    ensure(
        sent_bytes == serialized,
        "the before-send hook must see the serialized message only",
    )?;
    ensure(
        received_bytes == serialized,
        "the after-receive hook must see the payload without the fixed-header header",
    )?;

    client.close().await;
    server.shutdown().await?;
    Ok(())
}
