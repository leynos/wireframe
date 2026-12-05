//! Preflight and bounded-decoder regression coverage.

use std::{cell::Cell, collections::HashMap};

use bincode::error::DecodeError;
use wireframe::message::Message;

use super::{
    concat,
    encode_bytes,
    encode_inner,
    encode_u32,
    encode_u64,
    header_claim_payload,
    huge_header_count_payload,
};
use crate::packet_enum_impl::{
    packet::{ExamplePacket, Frame},
    preflight::{MAX_HEADERS, decode_frame, decode_frame_with},
};

/// Assert that `bytes` is rejected by the fixed header policy.
fn assert_policy_rejection(bytes: &[u8], context: &str) {
    let error = decode_frame(bytes).expect_err(context);
    assert!(
        matches!(error, DecodeError::Other(_)),
        "{context}: expected a policy error, got {error:?}"
    );
}

/// Assert that `bytes` is rejected as a truncated frame.
fn assert_truncated(bytes: &[u8], context: &str) {
    assert!(
        matches!(decode_frame(bytes), Err(DecodeError::UnexpectedEnd { .. })),
        "{context}"
    );
}

/// Assert that both decoders accept `bytes` and agree on value and length.
fn assert_decoders_agree_on(bytes: &[u8]) {
    let (bounded, bounded_consumed) = decode_frame(bytes).expect("bounded decode");
    let (raw, raw_consumed) = Frame::from_bytes(bytes).expect("raw decode");
    assert_eq!(bounded_consumed, raw_consumed, "consumed counts must agree");
    assert_eq!(bounded.headers, raw.headers, "decoded headers must agree");
    match (&bounded.packet, &raw.packet) {
        (ExamplePacket::Ping, ExamplePacket::Ping) => {}
        (
            ExamplePacket::Chat {
                user: bounded_user,
                msg: bounded_msg,
            },
            ExamplePacket::Chat {
                user: raw_user,
                msg: raw_msg,
            },
        ) => {
            assert_eq!(bounded_user, raw_user, "chat users must agree");
            assert_eq!(bounded_msg, raw_msg, "chat messages must agree");
        }
        (ExamplePacket::Stats(bounded_values), ExamplePacket::Stats(raw_values)) => {
            assert_eq!(bounded_values, raw_values, "stats values must agree");
        }
        (bounded_packet, raw_packet) => {
            panic!("decoders disagreed: {bounded_packet:?} vs {raw_packet:?}");
        }
    }
}

#[test]
fn preflight_rejects_huge_header_count_before_decoder() {
    let bytes = huge_header_count_payload();
    let invoked = Cell::new(false);
    let error = decode_frame_with(&bytes, |input| {
        invoked.set(true);
        Frame::from_bytes(input)
    })
    .expect_err("preflight must reject the declared header count");
    assert!(!invoked.get(), "the decoder must not run after rejection");
    assert!(
        matches!(error, DecodeError::Other(_)),
        "expected a policy error, got {error:?}"
    );
    let raw_error = Frame::from_bytes(&bytes).expect_err("control decode must fail");
    assert!(
        !matches!(raw_error, DecodeError::LimitExceeded),
        "control must fail for missing bytes, not the fixed budget: {raw_error:?}"
    );
}

#[test]
fn preflight_rejects_count_above_policy_cap_even_when_bytes_exist() {
    let count = MAX_HEADERS + 1;
    let body = vec![0_u8; count * 2];
    let bytes = concat(&[
        &encode_u64(u64::try_from(count).expect("count fits")),
        &body,
    ]);
    assert_policy_rejection(&bytes, "policy cap must reject the count");
}

#[test]
fn preflight_rejects_count_that_remaining_bytes_cannot_satisfy() {
    let count = MAX_HEADERS - 1;
    let bytes = concat(&[
        &encode_u64(u64::try_from(count).expect("count fits")),
        &vec![0_u8; 50],
    ]);
    assert_truncated(&bytes, "remaining bytes cannot hold the entries");
}

#[test]
fn preflight_reports_the_shortfall_for_counts_beyond_remaining_bytes() {
    let headers = concat(&[&encode_u64(100), &vec![0_u8; 10]]);
    let error = decode_frame(&headers).expect_err("header count exceeds remaining bytes");
    assert!(
        matches!(error, DecodeError::UnexpectedEnd { additional: 190 }),
        "header shortfall should be 190, got {error:?}"
    );

    let stats = concat(&[
        &encode_u64(0),
        &encode_u32(2),
        &encode_u64(100),
        &vec![0_u8; 10],
    ]);
    let error = decode_frame(&stats).expect_err("stats count exceeds remaining bytes");
    assert!(
        matches!(error, DecodeError::UnexpectedEnd { additional: 90 }),
        "stats shortfall should be 90, got {error:?}"
    );
}

#[test]
fn preflight_rejects_stats_count_beyond_the_decoder_budget() {
    // Two counts whose vector claim fits the raw limit only if the 8-byte
    // header-count prefix, 4-byte variant and 8-byte stats-count prefix are
    // ignored. bincode includes them, so the preflight must reject both.
    for count in [4_194_301_u64, 4_194_302] {
        let bytes = concat(&[&encode_u64(0), &encode_u32(2), &encode_u64(count)]);
        let error = decode_frame(&bytes).expect_err("stats count exceeds the decoder budget");
        assert!(
            matches!(error, DecodeError::Other(_)),
            "expected a budget error for {count}, got {error:?}"
        );
    }
}

#[test]
fn preflight_models_outstanding_header_claims() {
    // The first key pushes the peak claim over the budget while the other 255
    // map entries are still outstanding; the final claim alone would fit.
    let rejected = header_claim_payload(16_773_108);
    let error = decode_frame(&rejected).expect_err("outstanding header claims must be rejected");
    assert!(
        matches!(error, DecodeError::Other(_)),
        "expected a budget error, got {error:?}"
    );
    let raw = Frame::from_bytes(&rejected).expect_err("bincode must reject the peak claim");
    assert!(
        matches!(raw, DecodeError::LimitExceeded),
        "bincode should report LimitExceeded, got {raw:?}"
    );

    // Eight bytes shorter keeps the peak claim exactly at the budget after the
    // first value's length prefix is claimed.
    let accepted = header_claim_payload(16_764_952);
    let (frame, consumed) = decode_frame(&accepted).expect("boundary claim is accepted");
    assert_eq!(consumed, accepted.len(), "whole payload should be consumed");
    assert!(
        matches!(frame.packet, ExamplePacket::Ping),
        "the accepted frame should decode as Ping"
    );
}

#[test]
fn raw_decoder_rejects_stats_counts_the_preflight_budget_rejects() {
    for count in [4_194_301_u64, 4_194_302] {
        let bytes = concat(&[&encode_u64(0), &encode_u32(2), &encode_u64(count)]);
        let error = Frame::from_bytes(&bytes).expect_err("bincode must reject the claim");
        assert!(
            matches!(error, DecodeError::LimitExceeded),
            "bincode should report LimitExceeded for {count}, got {error:?}"
        );
    }
}

#[test]
fn bounded_and_raw_decoders_agree_across_packet_shapes() {
    let headers = HashMap::from([
        ("empty".to_owned(), String::new()),
        ("k".to_owned(), "v".to_owned()),
    ]);
    let long_strings = HashMap::from([("a".repeat(250), "b".repeat(251))]);
    let frames = [
        Frame {
            headers: HashMap::new(),
            packet: ExamplePacket::Ping,
        },
        Frame {
            headers,
            packet: ExamplePacket::Chat {
                user: String::new(),
                msg: String::new(),
            },
        },
        Frame {
            headers: long_strings,
            packet: ExamplePacket::Stats(vec![65535, 65536]),
        },
        Frame {
            headers: HashMap::from([(String::new(), String::new())]),
            packet: ExamplePacket::Stats(Vec::new()),
        },
    ];
    for frame in &frames {
        assert_decoders_agree_on(&encode_inner(frame));
    }
}

#[test]
fn bounded_decoder_matches_raw_for_duplicate_header_keys() {
    let bytes = concat(&[
        &encode_u64(2),
        &encode_bytes(b"k"),
        &encode_bytes(b"a"),
        &encode_bytes(b"k"),
        &encode_bytes(b"b"),
        &encode_u32(0),
    ]);
    assert_decoders_agree_on(&bytes);
    let (bounded, _) = decode_frame(&bytes).expect("bounded duplicate keys");
    assert_eq!(
        bounded.headers.get("k").map(String::as_str),
        Some("b"),
        "last encoded value must win"
    );
}

#[test]
fn bounded_decoder_accepts_header_counts_at_varint_boundaries() {
    for count in [250_usize, 251] {
        let body = vec![0_u8; count * 2];
        let bytes = concat(&[
            &encode_u64(u64::try_from(count).expect("count fits")),
            &body,
            &encode_u32(0),
        ]);
        let (frame, consumed) = decode_frame(&bytes).expect("valid empty headers");
        assert_eq!(consumed, bytes.len(), "whole payload should be consumed");
        assert_eq!(frame.headers.len(), 1, "empty keys collapse to one entry");
    }
}

#[test]
fn bounded_decoder_rejects_invalid_utf8_header_key() {
    let bytes = concat(&[&encode_u64(1), &encode_bytes(&[0xff]), &encode_bytes(b"v")]);
    let error = decode_frame(&bytes).expect_err("invalid UTF-8 must be rejected");
    assert!(
        matches!(error, DecodeError::Utf8 { .. }),
        "expected a UTF-8 error, got {error:?}"
    );
}

#[test]
fn bounded_decoder_rejects_truncated_header_and_chat_strings() {
    let truncated_header = concat(&[&encode_u64(1), &encode_u64(10), b"abc"]);
    assert_truncated(&truncated_header, "truncated header must fail");

    let truncated_chat = concat(&[
        &encode_u64(0),
        &encode_u32(1),
        &encode_bytes(b"u"),
        &encode_u64(100_000),
        b"abc",
    ]);
    assert_truncated(&truncated_chat, "truncated chat message must fail");
}

#[test]
fn bounded_decoder_rejects_incomplete_entry_and_missing_stats() {
    let incomplete_entry = concat(&[
        &encode_u64(2),
        &encode_bytes(b"k"),
        &encode_bytes(b"v"),
        &encode_u64(0),
    ]);
    assert_truncated(&incomplete_entry, "second entry is missing");

    let truncated_stats = concat(&[
        &encode_u64(0),
        &encode_u32(2),
        &encode_u64(3),
        &encode_u32(1),
    ]);
    assert_truncated(&truncated_stats, "stats elements are missing");
}

#[test]
fn bounded_decoder_rejects_unknown_variant_and_oversized_stats_value() {
    let unknown_variant = concat(&[&encode_u64(0), &encode_u32(99)]);
    assert!(
        matches!(
            decode_frame(&unknown_variant),
            Err(DecodeError::UnexpectedVariant { .. })
        ),
        "unknown variant must be rejected"
    );

    let oversized_value = concat(&[
        &encode_u64(0),
        &encode_u32(2),
        &encode_u64(1),
        &encode_u64(u64::from(u32::MAX) + 1),
    ]);
    assert!(
        decode_frame(&oversized_value).is_err(),
        "an element above the u32 range must be rejected"
    );
}

#[test]
fn bounded_decoder_accepts_trailing_bytes_and_reports_prefix_length() {
    let encoded = encode_inner(&Frame {
        headers: HashMap::new(),
        packet: ExamplePacket::Ping,
    });
    let prefix_length = encoded.len();
    let mut with_trailing = encoded;
    with_trailing.push(0xaa);
    let (_, consumed) = decode_frame(&with_trailing).expect("trailing bytes are allowed");
    assert_eq!(consumed, prefix_length, "only the frame prefix is consumed");
}
