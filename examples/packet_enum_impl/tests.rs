//! Regression coverage for the example's decoding, middleware and log safety.
//!
//! The shared encoders below mirror bincode's wire format so the preflight,
//! serializer and connection suites can craft edge cases that a derived
//! encoder would never produce. The log-safety suites drive the decode
//! middleware under a capturing subscriber so peer-controlled chat text cannot
//! forge extra records (CWE-117).

use bincode::config;
use wireframe::{app::Envelope, serializer::Serializer};

use super::{packet::Frame, serializer::PacketEnumSerializer};

mod connection;
mod log_safety;
mod log_safety_properties;
mod middleware;
mod preflight;
mod properties;
mod serializer;

/// Default frame limit used by the example application's codec.
const CODE_LIMIT: usize = 1024;

/// Correlation identifier used by the connection-level fixtures.
const CORRELATION_ID: u64 = 7;

/// Serialize a [`Frame`] with standard bincode.
fn encode_inner(frame: &Frame) -> Vec<u8> {
    bincode::encode_to_vec(frame, config::standard()).expect("encode inner frame")
}

/// Encode one varint `u64`.
fn encode_u64(value: u64) -> Vec<u8> {
    bincode::encode_to_vec(value, config::standard()).expect("encode u64")
}

/// Encode one varint `u32`.
fn encode_u32(value: u32) -> Vec<u8> {
    bincode::encode_to_vec(value, config::standard()).expect("encode u32")
}

/// Encode a length-prefixed byte string exactly as bincode would.
fn encode_bytes(value: &[u8]) -> Vec<u8> {
    let mut encoded = encode_u64(u64::try_from(value.len()).expect("length fits in u64"));
    encoded.extend_from_slice(value);
    encoded
}

/// Concatenate encoded pieces without relying on slice indexing.
fn concat(parts: &[&[u8]]) -> Vec<u8> {
    let capacity: usize = parts.iter().map(|part| part.len()).sum();
    let mut joined = Vec::with_capacity(capacity);
    for part in parts {
        joined.extend_from_slice(part);
    }
    joined
}

/// Build a length-prefixed wire frame carrying an outer envelope.
fn wire_frame(id: u32, correlation_id: Option<u64>, payload: Vec<u8>) -> Vec<u8> {
    let envelope = Envelope::new(id, correlation_id, payload);
    let encoded = PacketEnumSerializer::default()
        .serialize(&envelope)
        .expect("encode envelope");
    let mut codec = wireframe_testing::new_test_codec(CODE_LIMIT);
    wireframe_testing::encode_frame(&mut codec, encoded).expect("frame envelope")
}

/// Payload that declares a huge header map without providing any entries.
fn huge_header_count_payload() -> Vec<u8> { encode_u64(100_000) }

/// Build a 256-header Ping frame whose first key is `key_len` bytes of `a`.
///
/// The remaining 255 entries are empty, so the map's outstanding entry claims
/// stay high while the first key is read.
fn header_claim_payload(key_len: usize) -> Vec<u8> {
    let mut bytes = encode_u64(256);
    bytes.extend(encode_u64(
        u64::try_from(key_len).expect("key length fits in u64"),
    ));
    bytes.extend(std::iter::repeat_n(b'a', key_len));
    bytes.extend(encode_u64(0));
    bytes.extend(std::iter::repeat_n(0_u8, 255 * 2));
    bytes.extend(encode_u32(0));
    bytes
}
