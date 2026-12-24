//! Unit tests for the client fragmentation and assembly layer.
//!
//! These exercise the state machine directly, without sockets: outbound
//! fragmentation is fed back through the inbound reassembler, protocol frames
//! are assembled through the shared test assembler, and an abandoned partial is
//! checked for its typed error.

use std::{num::NonZeroUsize, sync::Arc, time::Duration};

use proptest::prelude::*;

use crate::{
    app::Envelope,
    client::{
        ClientError,
        assembly::{Absorbed, ClientAssembly, EnvelopeOps},
    },
    correlation::CorrelatableFrame,
    fragment::{
        FragmentationConfig,
        encode_fragment_payload,
        shared::{SharedFragment, SharedPacket},
    },
    message_assembler::{FrameSequence, MessageKey},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{TestAssembler, continuation_frame_payload, first_frame_payload},
};

/// Build a fragmentation configuration for a small frame budget.
fn fragment_config(timeout: Duration) -> FragmentationConfig {
    FragmentationConfig::for_frame_budget(
        128,
        NonZeroUsize::new(4096).expect("non-zero message cap"),
        timeout,
    )
    .expect("the frame budget has room for fragments")
}

/// Build an assembly with transport fragmentation enabled.
fn fragmenting_assembly(timeout: Duration) -> ClientAssembly<BincodeSerializer> {
    ClientAssembly::new(
        Some(EnvelopeOps::new()),
        Some(fragment_config(timeout)),
        None,
        1024,
    )
}

/// Serialize one envelope exactly as the client sends it.
fn encode(envelope: &Envelope) -> Vec<u8> {
    BincodeSerializer
        .serialize(envelope)
        .expect("envelope serialization succeeds")
}

/// Deserialize one envelope exactly as the client receives it.
fn decode(bytes: &[u8]) -> Envelope {
    let (envelope, _consumed) = BincodeSerializer
        .deserialize(bytes)
        .expect("envelope deserialization succeeds");
    envelope
}

/// Build a shared outbound packet through the assembly decoder.
fn outbound_packet(
    assembly: &ClientAssembly<BincodeSerializer>,
    envelope: &Envelope,
) -> SharedPacket {
    assembly
        .decode_outbound(&BincodeSerializer, &encode(envelope))
        .expect("outbound envelope decodes")
}

/// Split shared fragment views into serialized wire frames.
fn wire_frames(fragments: &[SharedFragment]) -> Vec<Vec<u8>> {
    fragments
        .iter()
        .map(|fragment| {
            let encoded = encode_fragment_payload(fragment.header(), fragment.payload_bytes())
                .expect("fragment encoding");
            encode(&Envelope::new(7, Some(9), encoded))
        })
        .collect()
}

#[test]
fn fragmented_message_round_trips_through_the_assembly_layer() {
    let mut assembly = fragmenting_assembly(Duration::from_secs(30));
    let payload = vec![0xab_u8; 2048];
    let envelope = Envelope::new(7, Some(9), payload.clone());
    let packet = outbound_packet(&assembly, &envelope);
    let batch = assembly
        .fragment_outbound(&packet)
        .expect("fragment preparation succeeds")
        .expect("the payload needs more than one fragment");

    let frames = wire_frames(&batch);
    assert!(frames.len() > 1, "the message must span several frames");

    let mut completed = None;
    for frame in &frames {
        match assembly
            .absorb(&BincodeSerializer, frame)
            .expect("fragment is admitted")
        {
            Absorbed::Pending => {}
            Absorbed::Complete(bytes) => completed = Some(bytes),
        }
    }

    let message = completed.expect("the final fragment completes the message");
    let rebuilt = decode(&message);
    assert_eq!(rebuilt.payload_bytes(), payload.as_slice());
    assert_eq!(rebuilt.correlation_id(), Some(9));
}

#[test]
fn unfragmented_frame_is_returned_byte_for_byte() {
    let mut assembly = fragmenting_assembly(Duration::from_secs(30));
    let frame = encode(&Envelope::new(1, Some(2), b"small".to_vec()));

    let Absorbed::Complete(bytes) = assembly
        .absorb(&BincodeSerializer, &frame)
        .expect("small frame is admitted")
    else {
        panic!("an unfragmented frame must complete immediately");
    };
    assert_eq!(
        bytes.as_ref(),
        frame.as_slice(),
        "pass-through frames must not be re-encoded"
    );
}

#[test]
fn assembler_completes_a_protocol_multi_frame_message() {
    let mut assembly = ClientAssembly::new(
        Some(EnvelopeOps::new()),
        None,
        Some(Arc::new(TestAssembler)),
        1024,
    );
    let first = first_frame_payload(MessageKey(1), b"hello ", false, Some(11))
        .expect("first frame payload");
    let last = continuation_frame_payload(MessageKey(1), FrameSequence(1), b"world", true)
        .expect("continuation payload");

    let first_frame = encode(&Envelope::new(3, Some(4), first));
    assert!(
        matches!(
            assembly
                .absorb(&BincodeSerializer, &first_frame)
                .expect("first frame admitted"),
            Absorbed::Pending
        ),
        "the first frame must leave the message incomplete"
    );

    let last_frame = encode(&Envelope::new(3, Some(4), last));
    let Absorbed::Complete(bytes) = assembly
        .absorb(&BincodeSerializer, &last_frame)
        .expect("continuation admitted")
    else {
        panic!("the continuation must complete the message");
    };

    let rebuilt = decode(&bytes);
    assert_eq!(rebuilt.payload_bytes(), b"hello world");
    assert_eq!(rebuilt.correlation_id(), Some(4));
}

#[test]
fn abandoned_fragment_series_reports_a_typed_timeout() {
    let mut assembly = fragmenting_assembly(Duration::from_millis(1));
    let envelope = Envelope::new(7, Some(9), vec![0x11_u8; 2048]);
    let packet = outbound_packet(&assembly, &envelope);
    let batch = assembly
        .fragment_outbound(&packet)
        .expect("fragment preparation succeeds")
        .expect("the payload needs more than one fragment");
    let frames = wire_frames(&batch);
    let first = frames.first().expect("a first fragment");
    let second = frames.get(1).expect("a continuation fragment");

    assert!(
        matches!(
            assembly
                .absorb(&BincodeSerializer, first)
                .expect("first fragment admitted"),
            Absorbed::Pending
        ),
        "a lone fragment must leave the message incomplete"
    );
    std::thread::sleep(Duration::from_millis(5));

    let error = assembly
        .absorb(&BincodeSerializer, second)
        .expect_err("the partial series has expired");
    match error {
        ClientError::AssemblyTimeout { fragments, .. } => {
            assert_eq!(
                fragments, 1,
                "the expiry sweep must report the abandoned series"
            );
        }
        other => panic!("expected AssemblyTimeout, got {other:?}"),
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        ..ProptestConfig::default()
    })]

    /// Whatever the payload length, splitting it through the client fragmenter
    /// and feeding the frames back through the client reassembler must
    /// reproduce the original payload and routing metadata.
    #[test]
    fn arbitrary_payloads_round_trip_through_fragmentation(
        payload in proptest::collection::vec(any::<u8>(), 0..4096),
    ) {
        let mut assembly = fragmenting_assembly(Duration::from_secs(30));
        let envelope = Envelope::new(7, Some(9), payload.clone());
        let packet = outbound_packet(&assembly, &envelope);
        let batch = assembly
            .fragment_outbound(&packet)
            .expect("fragment preparation succeeds");
        let frames = batch
            .as_deref()
            .map_or_else(|| vec![encode(&envelope)], wire_frames);

        let mut completed = None;
        for frame in &frames {
            match assembly
                .absorb(&BincodeSerializer, frame)
                .expect("frame is admitted")
            {
                Absorbed::Pending => {}
                Absorbed::Complete(bytes) => completed = Some(bytes),
            }
        }

        let rebuilt = decode(&completed.expect("the frames complete the message"));
        prop_assert_eq!(rebuilt.payload_bytes(), payload.as_slice());
        prop_assert_eq!(rebuilt.correlation_id(), Some(9));
    }
}

#[test]
fn assembler_rejects_a_message_above_the_size_bound() {
    let cap = NonZeroUsize::new(8).expect("non-zero message cap");
    let config =
        FragmentationConfig::for_frame_budget(128, cap, Duration::from_secs(30)).expect("config");
    let mut assembly = ClientAssembly::new(
        Some(EnvelopeOps::new()),
        Some(config),
        Some(Arc::new(TestAssembler)),
        1024,
    );
    let first = first_frame_payload(MessageKey(1), b"0123456789", false, Some(10))
        .expect("first frame payload");
    let frame = encode(&Envelope::new(1, None, first));

    let error = assembly
        .absorb(&BincodeSerializer, &frame)
        .expect_err("the message exceeds the configured cap");
    assert!(
        matches!(error, ClientError::MessageAssembly(_)),
        "a size violation must surface as a typed assembly error"
    );
}
