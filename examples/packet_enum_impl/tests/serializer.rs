//! Serializer validation coverage for route-1 payloads.

use wireframe::{
    app::{Envelope, Packet},
    correlation::CorrelatableFrame,
    frame::FrameMetadata,
    serializer::{BincodeSerializer, Serializer},
};

use super::{CORRELATION_ID, encode_inner, header_claim_payload, huge_header_count_payload};
use crate::packet_enum_impl::{
    app::ROUTE_ID,
    packet::{ExamplePacket, Frame},
    serializer::PacketEnumSerializer,
};

#[test]
fn serializer_rejects_malformed_route_one_payload() {
    let envelope = Envelope::new(ROUTE_ID, None, huge_header_count_payload());
    let wire = BincodeSerializer
        .serialize(&envelope)
        .expect("encode envelope");
    let serializer = PacketEnumSerializer::default();
    assert!(
        serializer.parse(&wire).is_err(),
        "parse must reject route 1"
    );
    assert!(
        serializer.deserialize::<Envelope>(&wire).is_err(),
        "deserialize must reject route 1"
    );
}

#[test]
fn serializer_rejects_outstanding_header_claims() {
    let envelope = Envelope::new(ROUTE_ID, None, header_claim_payload(16_773_108));
    let wire = BincodeSerializer
        .serialize(&envelope)
        .expect("encode envelope");
    let serializer = PacketEnumSerializer::default();
    assert!(
        serializer.parse(&wire).is_err(),
        "route 1 must reject the outstanding map claim"
    );
}

#[test]
fn serializer_leaves_other_routes_unvalidated() {
    let envelope = Envelope::new(ROUTE_ID + 1, None, huge_header_count_payload());
    let wire = BincodeSerializer
        .serialize(&envelope)
        .expect("encode envelope");
    let serializer = PacketEnumSerializer::default();
    let (parsed, _) = serializer.parse(&wire).expect("other routes parse");
    assert_eq!(parsed.id(), ROUTE_ID + 1, "route identifier is preserved");
    assert!(
        serializer.deserialize::<Envelope>(&wire).is_ok(),
        "other routes deserialize"
    );
}

#[test]
fn serializer_matches_bincode_for_valid_envelopes() {
    let payload = encode_inner(&Frame {
        headers: std::collections::HashMap::new(),
        packet: ExamplePacket::Ping,
    });
    let envelope = Envelope::new(ROUTE_ID, Some(CORRELATION_ID), payload);
    let serializer = PacketEnumSerializer::default();
    let bincode_wire = BincodeSerializer
        .serialize(&envelope)
        .expect("bincode encode");
    let custom_wire = serializer.serialize(&envelope).expect("custom encode");
    assert_eq!(custom_wire, bincode_wire, "outbound bytes must match");

    let (bincode_parsed, bincode_consumed) = BincodeSerializer
        .parse(&bincode_wire)
        .expect("bincode parse");
    let (custom_parsed, custom_consumed) = serializer.parse(&bincode_wire).expect("custom parse");
    assert_eq!(
        custom_consumed, bincode_consumed,
        "consumed counts must match"
    );
    assert_eq!(custom_parsed.id(), bincode_parsed.id(), "ids must match");
    assert_eq!(
        custom_parsed.correlation_id(),
        bincode_parsed.correlation_id(),
        "correlation ids must match"
    );
    assert_eq!(
        custom_parsed.payload_bytes(),
        bincode_parsed.payload_bytes(),
        "payloads must match"
    );
}
