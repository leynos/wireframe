//! Generated invariants for the typed reader and synchronous decoder adapters.
//!
//! Transport partitioning is compared with an unchunked reader and known wire
//! boundaries. Bincode acts as the prefix-decoding oracle; mapping properties
//! exercise wire offsets independently of any concrete preamble encoding.

use std::{
    cell::Cell,
    convert::Infallible,
    io::{self, Cursor},
    pin::Pin,
    task::{Context, Poll},
};

use bincode::error::DecodeError;
use proptest::prelude::*;
use tokio::io::{AsyncRead, ReadBuf};

use super::super::{
    MAX_PREAMBLE_LEN,
    PreambleDecodeStep,
    decode_bincode_prefix,
    read_preamble_with_decoder,
};

/// Deliver generated transport partitions, retaining a partition across reads
/// when the framework requests fewer bytes than that partition contains.
struct PartitionedReader<'a> {
    bytes: &'a [u8],
    partitions: std::vec::IntoIter<usize>,
    remaining: usize,
}

impl AsyncRead for PartitionedReader<'_> {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let reader = self.get_mut();
        if reader.remaining == 0 {
            reader.remaining = reader.partitions.next().unwrap_or(usize::MAX);
        }
        let count = reader
            .remaining
            .min(output.remaining())
            .min(reader.bytes.len());
        let (chunk, rest) = reader.bytes.split_at(count);
        output.put_slice(chunk);
        reader.bytes = rest;
        reader.remaining -= count;
        Poll::Ready(Ok(()))
    }
}

/// Inspect a first-byte stage, then request the complete generated wire buffer.
/// The consumed boundary deliberately leaves application bytes buffered.
fn staged_decode(
    bytes: &[u8],
    wire_len: usize,
    consumed: usize,
) -> PreambleDecodeStep<Vec<u8>, Infallible> {
    if bytes.is_empty() {
        PreambleDecodeStep::NeedMore { additional: 1 }
    } else if bytes.len() < wire_len {
        PreambleDecodeStep::NeedMore {
            additional: wire_len - bytes.len(),
        }
    } else {
        PreambleDecodeStep::Complete {
            value: bytes.split_at(consumed).0.to_vec(),
            consumed,
        }
    }
}

/// Generate arbitrary bytes as well as valid encodings cut at every possible
/// prefix length, so malformed, incomplete and complete outcomes are reachable.
fn bincode_prefixes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        proptest::collection::vec(any::<u8>(), 0..32),
        (any::<bool>(), any::<[u8; 8]>(), 0_usize..=9).prop_map(|(flag, number_bytes, length)| {
            let mut bytes = vec![u8::from(flag)];
            bytes.extend_from_slice(&number_bytes);
            bytes.truncate(length);
            bytes
        }),
    ]
}

proptest! {
    #[test]
    fn transport_partitions_preserve_decoded_value_and_leftovers(
        payload in proptest::collection::vec(any::<u8>(), 1..=512),
        leftover in proptest::collection::vec(any::<u8>(), 0..=128),
        partitions in proptest::collection::vec(1_usize..=128, 1..=32),
    ) {
        let mut wire = payload.clone();
        wire.extend_from_slice(&leftover);
        let decode = |bytes: &[u8]| staged_decode(bytes, wire.len(), payload.len());
        let mut cursor = Cursor::new(wire.as_slice());
        let mut partitioned = PartitionedReader {
            bytes: &wire,
            partitions: partitions.into_iter(),
            remaining: 0,
        };
        let unchunked = futures::executor::block_on(read_preamble_with_decoder(
            &mut cursor, decode,
        ))?;
        let chunked = futures::executor::block_on(read_preamble_with_decoder(
            &mut partitioned, decode,
        ))?;
        prop_assert_eq!(&chunked, &unchunked);
        prop_assert_eq!(chunked, (payload, leftover));
        prop_assert!(partitioned.bytes.is_empty(), "read the full requested increment");
    }

    #[test]
    fn prefix_helper_agrees_with_bincode(bytes in bincode_prefixes()) {
        let configuration = bincode::config::standard()
            .with_big_endian()
            .with_fixed_int_encoding()
            .with_limit::<MAX_PREAMBLE_LEN>();
        let oracle_result = bincode::borrow_decode_from_slice::<(bool, u64), _>(
            &bytes, configuration,
        );
        let helper_step = decode_bincode_prefix::<(bool, u64), Infallible>(&bytes);
        match (oracle_result, helper_step) {
            (Ok(expected), PreambleDecodeStep::Complete { value, consumed }) => {
                prop_assert_eq!((value, consumed), expected);
            }
            (Err(DecodeError::UnexpectedEnd { additional: expected }),
             PreambleDecodeStep::NeedMore { additional }) => {
                prop_assert_eq!(additional, expected);
            }
            (Err(expected), PreambleDecodeStep::Malformed(actual)) => {
                prop_assert!(!matches!(expected, DecodeError::UnexpectedEnd { .. }),
                    "incomplete input must request more bytes");
                prop_assert_eq!(std::mem::discriminant(&actual), std::mem::discriminant(&expected));
                prop_assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
            }
            (expected, actual) => prop_assert!(false,
                "prefix classification differs: bincode={expected:?}, helper={actual:?}"),
        }
    }

    #[test]
    fn completion_mapping_preserves_arbitrary_wire_boundaries(
        value in any::<u16>(),
        consumed in any::<usize>(),
        reason in any::<u32>(),
        accept in any::<bool>(),
    ) {
        let calls = Cell::new(0);
        let mapping_result = PreambleDecodeStep::Complete { value, consumed }.try_map(|decoded| {
            calls.set(calls.get() + 1);
            if accept { Ok(u64::from(decoded)) } else { Err(reason) }
        });
        prop_assert_eq!(calls.get(), 1);
        match mapping_result {
            PreambleDecodeStep::Complete { value: mapped, consumed: boundary } => {
                prop_assert!(accept);
                prop_assert_eq!(mapped, u64::from(value));
                prop_assert_eq!(boundary, consumed);
            }
            PreambleDecodeStep::Rejected(actual) => {
                prop_assert!(!accept);
                prop_assert_eq!(actual, reason);
            }
            other => prop_assert!(false, "unexpected mapped completion: {other:?}"),
        }
    }

    #[test]
    fn noncomplete_mapping_preserves_payloads_without_validation(
        additional in any::<usize>(),
        reason in any::<u32>(),
        invalid_boolean in 2_u8..=u8::MAX,
    ) {
        let calls = Cell::new(0);
        let map = |value: u16| {
            calls.set(calls.get() + 1);
            Ok(u64::from(value))
        };
        let pending = PreambleDecodeStep::<u16, u32>::NeedMore { additional }.try_map(map);
        let rejected = PreambleDecodeStep::<u16, u32>::Rejected(reason).try_map(map);
        let malformed = PreambleDecodeStep::<u16, u32>::Malformed(
            DecodeError::InvalidBooleanValue(invalid_boolean),
        ).try_map(map);
        prop_assert!(matches!(pending, PreambleDecodeStep::NeedMore { additional: n } if n == additional),
            "preserve the exact additional-byte request");
        prop_assert!(matches!(rejected, PreambleDecodeStep::Rejected(r) if r == reason));
        prop_assert!(matches!(malformed,
            PreambleDecodeStep::Malformed(DecodeError::InvalidBooleanValue(b)) if b == invalid_boolean));
        prop_assert_eq!(calls.get(), 0);
    }
}
