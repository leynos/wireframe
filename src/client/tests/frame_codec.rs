//! Tests for codec selection on the client.
//!
//! The default client frames through [`ClientCodecConfig`] acting as a
//! [`FrameCodec`], so these tests pin that its wire format is exactly
//! `LengthDelimitedCodec`'s and that its payload hand-overs do not copy. They
//! also cover what a replacement codec must preserve: the builder's other
//! settings and the streaming receive path.

use bytes::{Bytes, BytesMut};
use futures::{SinkExt, StreamExt};
use proptest::{collection::vec, prelude::*};
use rstest::rstest;
use tokio::{net::TcpListener, time::timeout};
use tokio_util::codec::{Decoder, Encoder, Framed};

use super::streaming_infra::{CorrelationId, MessageId, Payload, TestStreamEnvelope};
use crate::{
    client::{ClientCodecConfig, WireframeClient, WireframeClientBuilder, runtime::client_framing},
    codec::{FrameCodec, examples::MysqlFrameCodec},
    frame::LengthFormat,
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{JoinOutcome, ServerTaskGuard},
    testkit::TestError,
};

/// Result type for tests that propagate setup failures.
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Outer bound for one loopback exchange; far longer than a healthy one takes.
const EXCHANGE_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

/// Largest payload the property generates; small enough for a two-byte prefix.
const MAX_GENERATED_PAYLOAD: usize = 512;

/// Frame `payload` with the configuration acting as a [`FrameCodec`].
fn frame_codec_bytes(config: ClientCodecConfig, payload: &[u8]) -> std::io::Result<BytesMut> {
    let mut wire = BytesMut::new();
    let frame = config.wrap_payload(Bytes::copy_from_slice(payload));
    config.encoder().encode(frame, &mut wire)?;
    Ok(wire)
}

/// Frame `payload` with the bare `LengthDelimitedCodec` the client used before
/// it became codec-generic.
fn length_delimited_bytes(config: ClientCodecConfig, payload: &[u8]) -> std::io::Result<BytesMut> {
    let mut wire = BytesMut::new();
    config
        .build_codec()
        .encode(Bytes::copy_from_slice(payload), &mut wire)?;
    Ok(wire)
}

/// Every length-prefix format the builder documents.
fn length_format() -> impl Strategy<Value = LengthFormat> {
    prop_oneof![
        Just(LengthFormat::u16_be()),
        Just(LengthFormat::u16_le()),
        Just(LengthFormat::u32_be()),
        Just(LengthFormat::u32_le()),
    ]
}

proptest! {
    /// The default client's wire format is unchanged: for any prefix format
    /// and payload, the `FrameCodec` halves produce and consume exactly what
    /// `LengthDelimitedCodec` does.
    #[test]
    fn default_codec_matches_length_delimited_wire_format(
        format in length_format(),
        payload in vec(any::<u8>(), 0..=MAX_GENERATED_PAYLOAD),
    ) {
        let config = ClientCodecConfig::default()
            .length_format(format)
            .max_frame_length(MAX_GENERATED_PAYLOAD);

        let mut wire = frame_codec_bytes(config, &payload)?;
        prop_assert_eq!(&wire, &length_delimited_bytes(config, &payload)?);

        let frame = config.decoder().decode(&mut wire)?;
        let decoded = frame.map(ClientCodecConfig::into_payload_buffer);
        prop_assert_eq!(decoded.as_deref(), Some(payload.as_slice()));
        prop_assert!(wire.is_empty(), "the decoder must consume the whole frame");
    }
}

proptest! {
    /// An incomplete frame is never consumed, whatever the prefix or split.
    #[test]
    fn default_decoder_keeps_incomplete_frames(
        format in length_format(),
        payload in vec(any::<u8>(), 1..=MAX_GENERATED_PAYLOAD),
        keep in any::<usize>(),
    ) {
        let config = ClientCodecConfig::default()
            .length_format(format)
            .max_frame_length(MAX_GENERATED_PAYLOAD);
        let wire = frame_codec_bytes(config, &payload)?;
        let retained_len = keep.min(wire.len().saturating_sub(1));
        let mut truncated = wire.clone();
        truncated.truncate(retained_len);
        let buffered = truncated.clone();

        let decoded = config.decoder().decode(&mut truncated)?;

        prop_assert!(decoded.is_none(), "an incomplete frame must not decode");
        prop_assert_eq!(truncated, buffered, "the input buffer must be unchanged");
    }
}

#[rstest]
#[case::at_limit(64, true)]
#[case::over_limit(65, false)]
fn default_codec_enforces_the_configured_limit(
    #[case] payload_len: usize,
    #[case] should_encode: bool,
) {
    let config = ClientCodecConfig::default().max_frame_length(64);
    let payload = vec![0_u8; payload_len];

    assert_eq!(
        frame_codec_bytes(config, &payload).is_ok(),
        should_encode,
        "a {payload_len}-byte payload against a 64-byte limit"
    );
    assert_eq!(config.max_frame_length_value(), 64);
    assert_eq!(FrameCodec::max_frame_length(&config), 64);
}

#[rstest]
#[case::two_byte_prefix_is_tighter(LengthFormat::u16_be(), 100_000, 65_535)]
#[case::two_byte_limit_is_tighter(LengthFormat::u16_le(), 1024, 1024)]
#[case::four_byte_prefix_never_binds(LengthFormat::u32_be(), 100_000, 100_000)]
fn default_codec_budget_fits_the_length_prefix(
    #[case] format: LengthFormat,
    #[case] configured: usize,
    #[case] expected: usize,
) {
    let config = ClientCodecConfig::default()
        .length_format(format)
        .max_frame_length(configured);

    assert_eq!(config.max_payload_length(), expected);
    assert_eq!(
        config.max_frame_length_value(),
        configured,
        "the configured value itself must be reported unchanged"
    );
    assert!(
        frame_codec_bytes(config, &vec![0_u8; expected]).is_ok(),
        "a payload of exactly the budget must encode"
    );
    assert!(
        frame_codec_bytes(config, &vec![0_u8; expected + 1]).is_err(),
        "a payload one byte over the budget must be rejected"
    );
}

#[test]
fn default_codec_wraps_an_owned_payload_without_copying() {
    let payload = Bytes::from(vec![3_u8; 48]);
    let storage = payload.as_ptr();

    let frame = ClientCodecConfig::default().wrap_payload(payload);

    assert_eq!(
        frame.as_ptr(),
        storage,
        "a serialized payload has one owner, so framing it must reuse its allocation"
    );
}

/// A partial frame must stay in the buffer: `into_transport` returns it later.
#[rstest]
#[case::two_byte_big_endian(LengthFormat::u16_be())]
#[case::two_byte_little_endian(LengthFormat::u16_le())]
#[case::four_byte_big_endian(LengthFormat::u32_be())]
#[case::four_byte_little_endian(LengthFormat::u32_le())]
fn default_decoder_keeps_an_incomplete_frame_in_the_buffer(#[case] format: LengthFormat) {
    let config = ClientCodecConfig::default()
        .length_format(format)
        .max_frame_length(64);
    let mut wire = frame_codec_bytes(config, b"payload").expect("a short payload should encode");
    wire.truncate(wire.len() - 1);
    let buffered = wire.clone();

    let decoded = config
        .decoder()
        .decode(&mut wire)
        .expect("an incomplete frame must not raise a decode error");

    assert!(decoded.is_none(), "an incomplete frame must not decode");
    assert_eq!(
        wire, buffered,
        "an incomplete frame must stay in the read buffer for into_transport"
    );
}

#[test]
fn default_codec_hands_a_decoded_frame_to_hooks_without_copying() {
    let config = ClientCodecConfig::default();
    let mut wire = frame_codec_bytes(config, b"payload").expect("a short payload should encode");

    let frame = config
        .decoder()
        .decode(&mut wire)
        .expect("a well-formed frame should decode")
        .expect("the buffer holds one complete frame");
    let storage = frame.as_ptr();
    let buffer = ClientCodecConfig::into_payload_buffer(frame);

    assert_eq!(buffer.as_ref(), b"payload");
    assert_eq!(
        buffer.as_ptr(),
        storage,
        "the decoded frame is already the mutable buffer the hooks receive"
    );
}

#[test]
fn with_codec_keeps_the_other_builder_settings() {
    let builder = WireframeClientBuilder::new()
        .nodelay(true)
        .before_send(|_bytes: &mut Vec<u8>| {})
        .after_receive(|_bytes: &mut BytesMut| {})
        .with_preamble(7_u8)
        .with_codec(MysqlFrameCodec::new(4096));

    assert_eq!(builder.codec.max_frame_length(), 4096);
    assert_eq!(builder.request_hooks.before_send.len(), 1);
    assert_eq!(builder.request_hooks.after_receive.len(), 1);
    assert!(builder.preamble_config.is_some());
    assert_eq!(
        builder.socket_options,
        WireframeClientBuilder::new().nodelay(true).socket_options,
        "socket options must survive a codec change"
    );
}

/// Serve one streaming response over `MySQL` framing.
///
/// The peer reads a single request, then sends each envelope as the payload
/// of its own `MySQL` frame, mirroring what a `WireframeApp` configured with
/// the same codec writes.
async fn spawn_mysql_streaming_peer(
    frames: Vec<TestStreamEnvelope>,
) -> TestResult<(std::net::SocketAddr, ServerTaskGuard<TestResult>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;

    let peer = tokio::spawn(async move {
        let codec = MysqlFrameCodec::new(1024);
        let (tcp, _) = listener.accept().await?;
        let mut transport = Framed::new(tcp, client_framing(&codec));
        transport
            .next()
            .await
            .ok_or("expected one request frame")??;
        for frame in &frames {
            let payload = Bytes::from(BincodeSerializer.serialize(frame)?);
            transport.send(codec.wrap_payload(payload)).await?;
        }
        Ok(())
    });

    Ok((addr, ServerTaskGuard::new(peer)))
}

/// Collect a streaming response over `MySQL` framing from a peer that sends
/// `frames`.
///
/// The client, the response stream and the peer's join all run inside the
/// guarded body, so a failed connection, decode error or timeout aborts and
/// awaits the peer instead of detaching it. On success the peer's result is
/// returned through the guard, so a peer-side failure still reaches the test.
async fn collect_mysql_stream(
    frames: Vec<TestStreamEnvelope>,
    correlation_id: CorrelationId,
) -> TestResult<Vec<TestStreamEnvelope>> {
    let (addr, peer) = spawn_mysql_streaming_peer(frames).await?;
    let (received, outcome) = peer
        .run_and_join_within(EXCHANGE_BOUND, async move {
            let exchange = async move {
                let mut client = WireframeClient::builder()
                    .with_codec(MysqlFrameCodec::new(1024))
                    .connect(addr)
                    .await?;
                let request = TestStreamEnvelope::data(
                    MessageId::new(1),
                    correlation_id,
                    Payload::new(Vec::new()),
                );
                let mut stream = client.call_streaming::<TestStreamEnvelope>(request).await?;

                let mut received = Vec::new();
                while let Some(frame) = stream.next().await {
                    received.push(frame?);
                }
                Ok::<_, TestError>(received)
            };
            timeout(EXCHANGE_BOUND, exchange)
                .await
                .map_err(|_| "the MySQL-framed streaming exchange stalled")?
        })
        .await?;
    match outcome {
        JoinOutcome::Finished(peer_result) => {
            peer_result.map_err(|error| format!("MySQL streaming peer failed: {error}"))?;
            Ok(received)
        }
        JoinOutcome::Failed(error) => {
            Err(format!("MySQL streaming peer task failed: {error}").into())
        }
        JoinOutcome::TimedOut => {
            Err(format!("MySQL streaming peer did not finish within {EXCHANGE_BOUND:?}").into())
        }
    }
}

#[tokio::test]
async fn streaming_responses_arrive_through_a_replacement_codec() {
    let correlation_id = CorrelationId::new(1);
    let data = [b"first".to_vec(), b"second".to_vec()]
        .map(|payload| {
            TestStreamEnvelope::data(MessageId::new(1), correlation_id, Payload::new(payload))
        })
        .to_vec();
    let mut frames = data.clone();
    frames.push(TestStreamEnvelope::terminator(correlation_id));

    // A framing disagreement leaves both ends waiting on each other, so the
    // guarded exchange bounds both the client work and the peer join instead
    // of letting an outer timeout drop the peer unawaited.
    let received = collect_mysql_stream(frames, correlation_id)
        .await
        .expect("the stream should complete without a transport or decode error");

    assert_eq!(
        received, data,
        "data frames must arrive in order before the terminator ends the stream"
    );
}
