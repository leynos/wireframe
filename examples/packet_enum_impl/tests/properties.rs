//! Property coverage for the preflight and bounded decoder.

use std::collections::HashMap;

use proptest::{prelude::*, sample::Index};
use wireframe::message::Message;

use super::{encode_inner, encode_u64};
use crate::packet_enum_impl::{
    packet::{ExamplePacket, Frame},
    preflight::{MAX_HEADERS, decode_frame, preflight_frame},
};

/// Strategy for bounded UTF-8 strings.
fn arbitrary_string() -> impl Strategy<Value = String> {
    prop::collection::vec(any::<char>(), 0..16).prop_map(|chars| chars.into_iter().collect())
}

/// Strategy for a bounded header map.
fn arbitrary_headers() -> impl Strategy<Value = HashMap<String, String>> {
    prop::collection::hash_map(arbitrary_string(), arbitrary_string(), 0..4)
}

/// Strategy covering every packet variant.
fn arbitrary_packet() -> impl Strategy<Value = ExamplePacket> {
    prop_oneof![
        (0_u8..1).prop_map(|_| ExamplePacket::Ping),
        (arbitrary_string(), arbitrary_string())
            .prop_map(|(user, msg)| ExamplePacket::Chat { user, msg }),
        prop::collection::vec(any::<u32>(), 0..8).prop_map(ExamplePacket::Stats),
    ]
}

/// Strategy for a valid frame.
fn arbitrary_frame() -> impl Strategy<Value = Frame> {
    (arbitrary_headers(), arbitrary_packet())
        .prop_map(|(headers, packet)| Frame { headers, packet })
}

/// Compare packets without requiring `PartialEq` on the example type.
fn packets_match(left: &ExamplePacket, right: &ExamplePacket) -> bool {
    match (left, right) {
        (ExamplePacket::Ping, ExamplePacket::Ping) => true,
        (
            ExamplePacket::Chat {
                user: left_user,
                msg: left_msg,
            },
            ExamplePacket::Chat {
                user: right_user,
                msg: right_msg,
            },
        ) => left_user == right_user && left_msg == right_msg,
        (ExamplePacket::Stats(left_values), ExamplePacket::Stats(right_values)) => {
            left_values == right_values
        }
        _ => false,
    }
}

/// Flip the byte selected by `index` when the buffer is not empty.
fn flip_byte(bytes: &mut [u8], index: Index, mask: u8) {
    if !bytes.is_empty() {
        let position = index.index(bytes.len());
        if let Some(byte) = bytes.get_mut(position) {
            *byte ^= mask;
        }
    }
}

proptest! {
    /// Mutations of a valid frame must be accepted only when the raw decoder agrees.
    ///
    /// Byte flips and truncation keep the input near-valid, so the acceptance
    /// branch is exercised instead of relying on uniform random bytes.
    #[test]
    fn preflight_acceptance_implies_raw_decode(
        frame in arbitrary_frame(),
        first in any::<Index>(),
        first_mask in any::<u8>(),
        second in any::<Index>(),
        second_mask in any::<u8>(),
        truncation in any::<Index>(),
        should_truncate in any::<bool>(),
    ) {
        let mut bytes = encode_inner(&frame);
        flip_byte(&mut bytes, first, first_mask);
        flip_byte(&mut bytes, second, second_mask);
        if should_truncate {
            bytes.truncate(truncation.index(bytes.len() + 1));
        }
        if let Ok(consumed) = preflight_frame(&bytes) {
            match Frame::from_bytes(&bytes) {
                Ok((_, raw_consumed)) => prop_assert_eq!(consumed, raw_consumed),
                Err(error) => prop_assert!(
                    false,
                    "preflight accepted bytes bincode rejected: {error:?}"
                ),
            }
        }
    }

    /// Every encoded frame decodes identically through both entry points.
    #[test]
    fn encoded_frames_decode_identically(frame in arbitrary_frame()) {
        let bytes = encode_inner(&frame);
        let bounded = decode_frame(&bytes);
        prop_assert!(bounded.is_ok(), "bounded decode failed: {bounded:?}");
        let raw = Frame::from_bytes(&bytes);
        prop_assert!(raw.is_ok(), "raw decode failed: {raw:?}");
        if let (Ok((bounded, bounded_consumed)), Ok((raw, raw_consumed))) = (bounded, raw) {
            prop_assert_eq!(bounded_consumed, raw_consumed);
            prop_assert_eq!(&bounded.headers, &raw.headers);
            prop_assert!(packets_match(&bounded.packet, &raw.packet));
        }
    }

    /// No strict prefix of a valid encoding is a complete frame.
    #[test]
    fn strict_prefixes_of_valid_frames_are_rejected(frame in arbitrary_frame()) {
        let bytes = encode_inner(&frame);
        for end in 0..bytes.len() {
            if let Some(prefix) = bytes.get(..end) {
                prop_assert!(
                    decode_frame(prefix).is_err(),
                    "prefix of length {end} was accepted"
                );
            }
        }
    }

    /// A header count above the policy cap is rejected without entry bytes.
    #[test]
    fn declared_header_counts_beyond_policy_are_rejected(
        count in (MAX_HEADERS + 1)..(MAX_HEADERS + 512),
    ) {
        let bytes = encode_u64(u64::try_from(count).unwrap_or(u64::MAX));
        prop_assert!(preflight_frame(&bytes).is_err());
    }

    /// A header count larger than the remaining bytes is rejected.
    #[test]
    fn header_counts_beyond_remaining_bytes_are_rejected(
        count in 1_usize..MAX_HEADERS,
        shortfall in 1_usize..200,
    ) {
        let required = count.saturating_mul(2);
        let available = required.saturating_sub(shortfall);
        let mut bytes = encode_u64(u64::try_from(count).unwrap_or(u64::MAX));
        bytes.extend(std::iter::repeat_n(0_u8, available));
        prop_assert!(preflight_frame(&bytes).is_err());
    }
}
