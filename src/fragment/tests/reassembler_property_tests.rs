//! Property tests for the reassembler's retained-byte ledger.
//!
//! The ledger must always equal the sum of the live partial payload lengths,
//! whatever mix of admission, continuation, completion, rejection, and expiry
//! the reassembler sees.

use std::{
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use proptest::prelude::*;

use crate::fragment::{FragmentHeader, FragmentIndex, MessageId, Reassembler};

/// One mutation applied to the reassembler under test.
#[derive(Clone, Copy, Debug)]
enum Operation {
    /// Start a partial message, possibly completing a single-fragment message.
    First {
        /// Message identity.
        message_id: u8,
        /// Payload length.
        payload_len: usize,
        /// Whether this fragment completes the message.
        is_last: bool,
        /// Clock offset in milliseconds.
        millis: u64,
    },
    /// Continue or complete an existing partial message.
    Continuation {
        /// Message identity.
        message_id: u8,
        /// Fragment index carried by the frame.
        index: u32,
        /// Payload length.
        payload_len: usize,
        /// Whether this fragment completes the message.
        is_last: bool,
        /// Clock offset in milliseconds.
        millis: u64,
    },
    /// Sweep expired partials at an explicit clock reading.
    Purge {
        /// Clock offset in milliseconds.
        millis: u64,
    },
}

/// Generate one operation with small identities and payloads so the caps and
/// expiry boundary are reached frequently.
fn operation() -> impl Strategy<Value = Operation> {
    prop_oneof![
        4 => (0_u8..4, 0_usize..8, any::<bool>(), 0_u64..120_000).prop_map(
            |(message_id, payload_len, is_last, millis)| Operation::First {
                message_id,
                payload_len,
                is_last,
                millis,
            },
        ),
        4 => (0_u8..4, 1_u32..4, 0_usize..8, any::<bool>(), 0_u64..120_000).prop_map(
            |(message_id, index, payload_len, is_last, millis)| Operation::Continuation {
                message_id,
                index,
                payload_len,
                is_last,
                millis,
            },
        ),
        1 => (0_u64..120_000).prop_map(|millis| Operation::Purge { millis }),
    ]
}

/// Build a non-zero limit from a generated value.
fn nz(value: usize) -> NonZeroUsize { NonZeroUsize::new(value).expect("test limits are non-zero") }

/// Build the reassembler with caps small enough to exercise rejection.
fn subject() -> Reassembler {
    Reassembler::new(nz(64), Duration::from_secs(30), Some(nz(2)), Some(nz(12)))
}

/// Apply one operation at `base + millis`.
fn apply(reassembler: &mut Reassembler, base: Instant, operation: Operation) {
    match operation {
        Operation::First {
            message_id,
            payload_len,
            is_last,
            millis,
        } => {
            let header = FragmentHeader::new(
                MessageId::new(u64::from(message_id)),
                FragmentIndex::zero(),
                is_last,
            );
            let payload = vec![0_u8; payload_len];
            let _outcome = reassembler.push_at(header, &payload, at(base, millis));
        }
        Operation::Continuation {
            message_id,
            index,
            payload_len,
            is_last,
            millis,
        } => {
            let header = FragmentHeader::new(
                MessageId::new(u64::from(message_id)),
                FragmentIndex::new(index),
                is_last,
            );
            let payload = vec![0_u8; payload_len];
            let _outcome = reassembler.push_at(header, &payload, at(base, millis));
        }
        Operation::Purge { millis } => {
            reassembler.purge_expired_at(at(base, millis));
        }
    }
}

/// The clock reading an operation names.
fn at(base: Instant, millis: u64) -> Instant { base + Duration::from_millis(millis) }

/// Check that the incremental ledger still matches a full scan and that the
/// expiry index mirrors the buffered partials.
fn assert_invariants(reassembler: &Reassembler) -> Result<(), TestCaseError> {
    prop_assert_eq!(
        reassembler.buffered_bytes(),
        reassembler.recompute_buffered_bytes(),
        "the running ledger must equal the sum of live partial lengths"
    );
    prop_assert_eq!(
        reassembler.buffered_len(),
        reassembler.expiry_index_len(),
        "the expiry index must hold one record per buffered partial"
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        ..ProptestConfig::default()
    })]

    /// Arbitrary operation sequences preserve the ledger and the expiry index.
    #[test]
    fn ledger_survives_arbitrary_operations(
        operations in proptest::collection::vec(operation(), 0..24),
    ) {
        let mut reassembler = subject();
        let base = Instant::now();

        for operation in operations {
            apply(&mut reassembler, base, operation);
            assert_invariants(&reassembler)?;
        }

        // A sweep beyond every generated timestamp releases all retained state.
        reassembler.purge_expired_at(base + Duration::from_secs(600));
        prop_assert_eq!(reassembler.buffered_len(), 0);
        prop_assert_eq!(reassembler.buffered_bytes(), 0);
        prop_assert_eq!(reassembler.expiry_index_len(), 0);
        prop_assert_eq!(reassembler.recompute_buffered_bytes(), 0);
    }
}
