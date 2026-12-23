//! Model-based property test for deadline-indexed fragment expiry.
//!
//! The subject's ordered expiry index must behave exactly like a linear scan
//! of a plain map: the same admission outcomes, the same evictions, and the
//! same retained bytes after every action.

use std::{
    collections::{BTreeSet, HashMap},
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use proptest::prelude::*;

use crate::fragment::{
    FragmentError,
    FragmentHeader,
    FragmentIndex,
    MessageId,
    ReassembledMessage,
    Reassembler,
    ReassemblyError,
};

/// Timeout shared by the subject and the reference model.
const TIMEOUT: Duration = Duration::from_millis(80);
/// Per-message cap shared by the subject and the reference model.
const MAX_MESSAGE_SIZE: usize = 8;

/// One generated action applied to the subject and the reference model.
#[derive(Clone, Debug)]
enum Action {
    /// Advance the clock and push one fragment.
    Push {
        message_id: u64,
        index: u32,
        is_last: bool,
        payload_len: usize,
        advance_millis: u64,
    },
    /// Advance the clock without pushing.
    Advance { millis: u64 },
    /// Move the clock backwards without pushing.
    Rewind { millis: u64 },
    /// Sweep expiry at the current clock reading.
    Purge,
}

/// Generate one action with small identifiers so interleavings are frequent.
fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        6 => (0_u64..6, 0_u32..3, any::<bool>(), 0_usize..12, 0_u64..40).prop_map(
            |(message_id, index, is_last, payload_len, advance_millis)| Action::Push {
                message_id,
                index,
                is_last,
                payload_len,
                advance_millis,
            },
        ),
        2 => (0_u64..40).prop_map(|millis| Action::Advance { millis }),
        2 => (0_u64..40).prop_map(|millis| Action::Rewind { millis }),
        2 => Just(Action::Purge),
    ]
}

/// Partial assembly in the linear-scan reference model.
struct ReferencePartial {
    /// Clock reading when the first fragment arrived.
    started_at: Instant,
    /// Payload bytes retained so far.
    payload: Vec<u8>,
    /// Next fragment index the series will accept without a gap.
    next_index: u32,
}

/// Plain-map reference implementing the reassembler's documented rules.
#[derive(Default)]
struct ReferenceModel {
    /// Buffered partials keyed by raw message identifier.
    partials: HashMap<u64, ReferencePartial>,
}

/// Observable push outcome, comparable across the subject and the model.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The series still needs more fragments, or a duplicate was suppressed.
    Incomplete,
    /// The fragment completed the message.
    Complete { message_id: u64, payload: Vec<u8> },
    /// The fragment broke an admission rule.
    Rejected(ReassemblyError),
}

impl ReferenceModel {
    /// Create an empty reference model.
    fn new() -> Self { Self::default() }

    /// Number of buffered partials.
    fn len(&self) -> usize { self.partials.len() }

    /// Payload bytes retained across every buffered partial.
    fn buffered_bytes(&self) -> usize {
        self.partials.values().map(|part| part.payload.len()).sum()
    }

    /// Sweep expired partials with a full linear scan.
    fn purge(&mut self, now: Instant) -> BTreeSet<u64> {
        let mut evicted = BTreeSet::new();
        self.partials.retain(|message_id, part| {
            let expired = now.saturating_duration_since(part.started_at) >= TIMEOUT;
            if expired {
                evicted.insert(*message_id);
            }
            !expired
        });
        evicted
    }

    /// Admit one fragment using the linear-scan rules.
    fn push(&mut self, header: FragmentHeader, payload: &[u8], now: Instant) -> Outcome {
        self.purge(now);
        let message_id = header.message_id().get();
        let index = header.fragment_index().get();

        if let Some(part) = self.partials.get_mut(&message_id) {
            if index < part.next_index {
                return Outcome::Incomplete;
            }
            if index > part.next_index {
                let expected = part.next_index;
                self.partials.remove(&message_id);
                return Outcome::Rejected(index_mismatch(expected, index));
            }
            return self.append_or_complete(header, payload);
        }

        if index != 0 {
            return Outcome::Rejected(index_mismatch(0, index));
        }
        let attempted = payload.len();
        let limit = max_message_size();
        if attempted > MAX_MESSAGE_SIZE {
            return Outcome::Rejected(ReassemblyError::MessageTooLarge {
                message_id: header.message_id(),
                attempted,
                limit,
            });
        }
        if header.is_last_fragment() {
            return Outcome::Complete {
                message_id,
                payload: payload.to_vec(),
            };
        }
        self.partials.insert(
            message_id,
            ReferencePartial {
                started_at: now,
                payload: payload.to_vec(),
                next_index: 1,
            },
        );
        Outcome::Incomplete
    }

    /// Append a fragment that matches the expected index, or complete the
    /// message when the fragment is final.
    fn append_or_complete(&mut self, header: FragmentHeader, payload: &[u8]) -> Outcome {
        let message_id = header.message_id().get();
        let Some(part) = self.partials.get_mut(&message_id) else {
            return Outcome::Incomplete;
        };
        let attempted = part.payload.len().saturating_add(payload.len());
        if attempted > MAX_MESSAGE_SIZE {
            self.partials.remove(&message_id);
            return Outcome::Rejected(ReassemblyError::MessageTooLarge {
                message_id: header.message_id(),
                attempted,
                limit: max_message_size(),
            });
        }
        part.payload.extend_from_slice(payload);
        part.next_index = header.fragment_index().get().saturating_add(1);
        if header.is_last_fragment() {
            let completed = self
                .partials
                .remove(&message_id)
                .expect("partial is present");
            return Outcome::Complete {
                message_id,
                payload: completed.payload,
            };
        }
        Outcome::Incomplete
    }
}

/// Build the index-mismatch error the series reports for a gap.
const fn index_mismatch(expected: u32, found: u32) -> ReassemblyError {
    ReassemblyError::Fragment(FragmentError::IndexMismatch {
        expected: FragmentIndex::new(expected),
        found: FragmentIndex::new(found),
    })
}

/// Build the non-zero per-message cap shared by the subject and the model.
fn max_message_size() -> NonZeroUsize {
    NonZeroUsize::new(MAX_MESSAGE_SIZE).expect("the test cap is non-zero")
}

/// Reduce a subject push result to the comparable outcome shape.
fn observed(result: Result<Option<ReassembledMessage>, ReassemblyError>) -> Outcome {
    match result {
        Ok(Some(message)) => Outcome::Complete {
            message_id: message.message_id().get(),
            payload: message.payload().to_vec(),
        },
        Ok(None) => Outcome::Incomplete,
        Err(error) => Outcome::Rejected(error),
    }
}

/// Compare the subject's derived state with the linear-scan reference model.
fn assert_state_matches(
    reassembler: &Reassembler,
    model: &ReferenceModel,
    step: usize,
) -> Result<(), TestCaseError> {
    prop_assert_eq!(
        reassembler.buffered_len(),
        model.len(),
        "buffered length diverged at step {}",
        step,
    );
    prop_assert_eq!(
        reassembler.buffered_bytes(),
        model.buffered_bytes(),
        "buffered bytes diverged at step {}",
        step,
    );
    prop_assert_eq!(
        reassembler.expiry_index_len(),
        reassembler.buffered_len(),
        "expiry index diverged at step {}",
        step,
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        ..ProptestConfig::default()
    })]

    #[test]
    fn indexed_expiry_matches_a_linear_scan_model(
        actions in proptest::collection::vec(action(), 1..120),
    ) {
        let base = Instant::now();
        let mut now = base;
        let mut reassembler = Reassembler::new(max_message_size(), TIMEOUT, None, None);
        let mut model = ReferenceModel::new();

        for (step, action) in actions.iter().enumerate() {
            match action {
                Action::Push {
                    message_id,
                    index,
                    is_last,
                    payload_len,
                    advance_millis,
                } => {
                    now = now
                        .checked_add(Duration::from_millis(*advance_millis))
                        .unwrap_or(now);
                    let payload = vec![0xa5_u8; *payload_len];
                    let header = FragmentHeader::new(
                        MessageId::new(*message_id),
                        FragmentIndex::new(*index),
                        *is_last,
                    );
                    let actual = observed(reassembler.push_at(header, &payload, now));
                    let expected = model.push(header, &payload, now);
                    prop_assert_eq!(&actual, &expected, "push outcome diverged at step {}", step);
                }
                Action::Advance { millis } => {
                    now = now
                        .checked_add(Duration::from_millis(*millis))
                        .unwrap_or(now);
                }
                Action::Rewind { millis } => {
                    now = now
                        .checked_sub(Duration::from_millis(*millis))
                        .unwrap_or(now);
                }
                Action::Purge => {
                    let actual: BTreeSet<u64> = reassembler
                        .purge_expired_at(now)
                        .into_iter()
                        .map(MessageId::get)
                        .collect();
                    let expected = model.purge(now);
                    prop_assert_eq!(actual, expected, "evicted set diverged at step {}", step);
                }
            }

            assert_state_matches(&reassembler, &model, step)?;
        }
    }
}
