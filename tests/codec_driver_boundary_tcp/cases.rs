//! Server codec-driver boundary cases over raw TCP sockets.
//! In the parent `codec_driver_boundary_tcp` suite, beside `write_order.rs`,
//! with every expected frame compared against a hand-built wire layout.

use pretty_assertions::assert_eq;
use proptest::prelude::*;
use rstest::rstest;

use super::*;
use crate::boundary_harness::{encode_fixed_header_prefix, parse_fixed_header};

#[rstest]
#[case(CodecKind::Default, 0, Limit::Default)]
#[case(CodecKind::Default, 1, Limit::Default)]
#[case(CodecKind::Default, 80, Limit::Below)]
#[case(CodecKind::Default, 80, Limit::At)]
#[case(CodecKind::Default, 80, Limit::Over)]
#[case(CodecKind::FixedHeader, 0, Limit::Default)]
#[case(CodecKind::FixedHeader, 1, Limit::Default)]
#[case(CodecKind::FixedHeader, 80, Limit::Below)]
#[case(CodecKind::FixedHeader, 80, Limit::At)]
#[case(CodecKind::FixedHeader, 80, Limit::Over)]
#[tokio::test]
async fn reply_layout_matches_documented_wire_format(
    #[case] kind: CodecKind,
    #[case] payload_len: usize,
    #[case] limit: Limit,
) -> TestResult<()> {
    let payload = vec![0x5a; payload_len];
    let serialized = serialize_envelope(ROUTE, Some(CORRELATION), &payload)?;
    let max = match limit {
        Limit::Default => 1024,
        Limit::Below => serialized.len() + 16,
        Limit::At => serialized.len(),
        Limit::Over => serialized.len().saturating_sub(1),
    };
    let (addr, shutdown) = spawn_kind(kind, max, payload).await?;
    let mut client = TcpStream::connect(addr).await?;
    write_request(&mut client, kind, CORRELATION, b"").await?;
    let maybe_frame = kind.read(&mut client).await?;
    drop(client);
    stop(&shutdown).await?;

    if matches!(limit, Limit::Over) {
        assert_eq!(maybe_frame, None, "an over-limit reply must write no bytes");
        return Ok(());
    }
    let frame = maybe_frame.ok_or("the server closed before sending its reply")?;
    assert_eq!(
        frame.wire,
        kind.response_wire(&serialized)?,
        "reply bytes must follow the documented layout"
    );
    assert_eq!(
        frame.payload, serialized,
        "reply payload must be the serialized envelope"
    );
    if kind == CodecKind::FixedHeader {
        let header = frame
            .fixed
            .ok_or("a fixed-header reply must carry parsed header fields")?;
        assert_eq!(
            usize::try_from(header.payload_len)?,
            serialized.len(),
            "fixed header payload length"
        );
        assert_eq!(
            usize::try_from(header.frame_len)?,
            serialized.len() + FIXED_HEADER_LEN,
            "fixed header frame length"
        );
        assert_eq!(header.transaction_id, 0, "wrapped payloads carry id zero");
        assert_eq!(header.reserved, 0, "reserved header bytes stay zero");
    }
    Ok(())
}

#[tokio::test]
async fn two_requests_on_one_connection_small_then_fragmented() -> TestResult<()> {
    let (config, cap) = fragmentation()?;
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .route(ROUTE, echo_handler())?
        .fragmentation(Some(config));
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;

    let small = vec![1_u8; 8];
    write_request(&mut client, CodecKind::Default, CORRELATION, &small).await?;
    let first = read_default_frame_or_eof(&mut client)
        .await?
        .ok_or("the server closed before the small reply")?;
    assert_eq!(
        first.payload,
        serialize_envelope(ROUTE, Some(CORRELATION), &small)?,
        "the first reply is one unfragmented frame"
    );

    let large = vec![2_u8; cap.saturating_mul(2).saturating_add(1)];
    write_request(&mut client, CodecKind::Default, CORRELATION, &large).await?;
    let mut fragments: Vec<(FragmentHeader, Vec<u8>)> = Vec::new();
    loop {
        let frame = read_default_frame_or_eof(&mut client)
            .await?
            .ok_or("the server closed before the final fragment")?;
        let (envelope, consumed) = BincodeSerializer.deserialize::<Envelope>(&frame.payload)?;
        assert_eq!(consumed, frame.payload.len(), "each frame is one envelope");
        let (header, chunk) = decode_fragment_payload(envelope.payload_bytes())?
            .ok_or("a fragmented reply must carry a fragment payload")?;
        let is_last = header.is_last_fragment();
        fragments.push((header, chunk.to_vec()));
        if is_last {
            break;
        }
    }
    assert_eq!(
        fragments.len(),
        3,
        "the reply must arrive as three fragments"
    );
    let reassembled: Vec<u8> = fragments
        .iter()
        .flat_map(|(_, chunk)| chunk.iter().copied())
        .collect();
    assert_eq!(reassembled, large, "the fragments reassemble the reply");
    for (index, (header, _)) in fragments.iter().enumerate() {
        assert_eq!(
            usize::try_from(header.fragment_index().get())?,
            index,
            "fragment indices stay contiguous and ordered"
        );
        assert_eq!(
            header.is_last_fragment(),
            index + 1 == fragments.len(),
            "only the final fragment is marked final"
        );
    }
    drop(client);
    stop(&shutdown).await
}

#[tokio::test]
async fn push_then_reply_runs_before_send_once_per_frame() -> TestResult<()> {
    let log = Arc::new(HookLog::default());
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .route(ROUTE, echo_handler())?
        .with_protocol(RecordingProtocol::new(Arc::clone(&log), None));
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;
    let handle = wait_for_push_handle(&log).await?;
    handle
        .push_high_priority(Bytes::from_static(b"push"))
        .await
        .map_err(|error| format!("push should be accepted: {error:?}"))?;

    let pushed = read_default_frame_or_eof(&mut client)
        .await?
        .ok_or("the pushed frame did not arrive")?;
    assert_eq!(
        pushed.payload,
        marked(b"push".to_vec()),
        "the pushed frame is hooked once on the wire"
    );
    write_request(&mut client, CodecKind::Default, CORRELATION, b"reply").await?;
    let reply = read_default_frame_or_eof(&mut client)
        .await?
        .ok_or("the reply did not arrive")?;
    let serialized = serialize_envelope(ROUTE, Some(CORRELATION), b"reply")?;
    assert_eq!(
        reply.payload,
        marked(serialized.clone()),
        "the reply is hooked once on the wire"
    );
    wait_for_command_end(&log).await?;
    assert_eq!(
        log.events(),
        vec![
            Event::Setup,
            Event::BeforeSend(b"push".to_vec()),
            Event::BeforeSend(serialized),
            Event::CommandEnd,
        ],
        "push precedes reply, each hooked once, then completion runs"
    );
    drop(client);
    stop(&shutdown).await
}

#[tokio::test]
async fn before_send_mutation_reaches_the_wire() -> TestResult<()> {
    let log = Arc::new(HookLog::default());
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .route_response(ROUTE, reply_handler(b"mutate".to_vec()))?
        .with_protocol(RecordingProtocol::new(Arc::clone(&log), None));
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;
    write_request(&mut client, CodecKind::Default, CORRELATION, b"").await?;
    let frame = read_default_frame_or_eof(&mut client)
        .await?
        .ok_or("the reply did not arrive")?;
    let serialized = serialize_envelope(ROUTE, Some(CORRELATION), b"mutate")?;
    assert_eq!(
        frame.payload,
        marked(serialized.clone()),
        "the hook mutation must reach the wire"
    );
    wait_for_command_end(&log).await?;
    assert_eq!(
        log.events(),
        vec![
            Event::Setup,
            Event::BeforeSend(serialized),
            Event::CommandEnd,
        ],
        "the hook observes the codec-wrapped frame once"
    );
    drop(client);
    stop(&shutdown).await
}

#[tokio::test]
async fn hook_output_over_max_frame_length_closes_without_partial_frame() -> TestResult<()> {
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .with_codec(LengthDelimitedFrameCodec::new(MIN_FRAME_LENGTH))
        .route_response(ROUTE, reply_handler(b"small".to_vec()))?
        .with_protocol(GrowingProtocol {
            extra: MIN_FRAME_LENGTH,
        });
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;
    write_request(&mut client, CodecKind::Default, CORRELATION, b"").await?;
    let received = read_n_or_eof(&mut client, 1).await?;
    assert_eq!(
        received, None,
        "an oversized hooked frame must close the connection with no bytes written"
    );
    drop(client);
    stop(&shutdown).await
}

/// Count teardown calls and wait until the first one arrives.
struct TeardownProbe {
    /// Number of teardown callbacks observed.
    calls: Arc<AtomicUsize>,
}

impl TeardownProbe {
    /// Start a probe with a zero teardown count.
    fn new() -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Share the teardown count with a callback or assertion.
    fn counter(&self) -> Arc<AtomicUsize> { Arc::clone(&self.calls) }
}

#[tokio::test]
async fn peer_disconnect_runs_teardown_once_and_server_drains() -> TestResult<()> {
    let probe = TeardownProbe::new();
    let calls = probe.counter();
    let app = WireframeApp::<BincodeSerializer, (), Envelope>::new()?
        .route(ROUTE, echo_handler())?
        .on_connection_setup(|_| async {})?
        .on_connection_teardown(move |()| {
            let teardown_calls = Arc::clone(&calls);
            async move {
                teardown_calls.fetch_add(1, Ordering::SeqCst);
            }
        })?;
    let (addr, shutdown) = spawn_server(app).await?;
    let mut client = TcpStream::connect(addr).await?;
    write_request(&mut client, CodecKind::Default, CORRELATION, b"").await?;
    let _reply = read_default_frame_or_eof(&mut client)
        .await?
        .ok_or("the reply did not arrive before disconnect")?;
    drop(client);

    let deadline = Instant::now() + EVENT_TIMEOUT;
    while probe.calls.load(Ordering::SeqCst) == 0 {
        if Instant::now() >= deadline {
            return Err("teardown did not run after the peer disconnected".into());
        }
        sleep(Duration::from_millis(5)).await;
    }
    stop(&shutdown).await?;
    assert_eq!(
        probe.calls.load(Ordering::SeqCst),
        1,
        "teardown must run exactly once"
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        ..ProptestConfig::default()
    })]

    /// Fixed-header layout helpers preserve every documented field.
    #[test]
    fn fixed_header_layout_helpers_round_trip_generated_inputs(
        payload_len in 0_usize..=512,
        transaction_id in any::<u32>(),
        offset in 0_u32..=16,
    ) {
        let payload = vec![0x5a_u8; payload_len];
        let wire = encode_fixed_header_frame(&payload, transaction_id)?;
        let header = parse_fixed_header(&wire)?;
        prop_assert_eq!(usize::try_from(header.payload_len)?, payload_len);
        prop_assert_eq!(
            usize::try_from(header.frame_len)?,
            payload_len + FIXED_HEADER_LEN
        );
        prop_assert_eq!(header.transaction_id, transaction_id);
        prop_assert_eq!(header.reserved, 0);
        prop_assert_eq!(wire.get(FIXED_HEADER_LEN..), Some(payload.as_slice()));

        let header_len = u32::try_from(FIXED_HEADER_LEN)?;
        let largest = u32::MAX - header_len;
        let valid = largest - offset;
        let prefix = encode_fixed_header_prefix(valid, transaction_id)?;
        let parsed = parse_fixed_header(&prefix)?;
        prop_assert_eq!(parsed.payload_len, valid);
        prop_assert_eq!(parsed.frame_len, u32::MAX - offset);
        let overflow = largest
            .checked_add(1)
            .ok_or_else(|| TestCaseError::fail("largest payload length has no successor"))?;
        prop_assert!(encode_fixed_header_prefix(overflow, transaction_id).is_err());
    }
}
