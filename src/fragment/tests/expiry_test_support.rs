//! Shared arrangement helpers for the deadline-indexed expiry tests.

use std::{
    collections::BTreeSet,
    num::NonZeroUsize,
    time::{Duration, Instant},
};

use crate::fragment::{
    FragmentHeader,
    FragmentIndex,
    MessageId,
    ReassembledMessage,
    Reassembler,
    ReassemblyError,
};

/// Timeout used by the tests that do not need a bespoke value.
pub(super) const TIMEOUT: Duration = Duration::from_secs(30);

/// Build a reassembler with the default timeout and explicit aggregate caps.
pub(super) fn reassembler_with_caps(
    max_message_size: usize,
    max_concurrent_partials: Option<usize>,
    max_buffered_bytes: Option<usize>,
) -> Reassembler {
    Reassembler::new(
        NonZeroUsize::new(max_message_size).expect("message cap must be non-zero"),
        TIMEOUT,
        max_concurrent_partials
            .map(|limit| NonZeroUsize::new(limit).expect("partial cap must be non-zero")),
        max_buffered_bytes
            .map(|limit| NonZeroUsize::new(limit).expect("byte cap must be non-zero")),
    )
}

/// Build a reassembler with a bespoke timeout and no aggregate caps.
pub(super) fn reassembler_with_timeout(timeout: Duration) -> Reassembler {
    Reassembler::new(
        NonZeroUsize::new(64).expect("message cap must be non-zero"),
        timeout,
        None,
        None,
    )
}

/// Build a header for one fragment.
pub(super) const fn header(message_id: u64, index: u32, is_last: bool) -> FragmentHeader {
    FragmentHeader::new(
        MessageId::new(message_id),
        FragmentIndex::new(index),
        is_last,
    )
}

/// Build the non-final first fragment header for `message_id`.
pub(super) const fn first(message_id: u64) -> FragmentHeader { header(message_id, 0, false) }

/// Classified outcome of one push, kept for assertion by the helpers below.
pub(super) enum PushResult {
    /// The series still needs more fragments, or a duplicate was suppressed.
    Buffered,
    /// The fragment completed the message.
    Completed(ReassembledMessage),
    /// The fragment was rejected.
    Rejected(ReassemblyError),
}

impl PushResult {
    /// Return the completed message, or `None` for another outcome.
    pub(super) fn completed(self) -> Option<ReassembledMessage> {
        match self {
            Self::Completed(message) => Some(message),
            Self::Buffered | Self::Rejected(_) => None,
        }
    }

    /// Return the rejection error, or `None` for another outcome.
    pub(super) fn rejected(self) -> Option<ReassemblyError> {
        match self {
            Self::Rejected(error) => Some(error),
            Self::Buffered | Self::Completed(_) => None,
        }
    }
}

/// Push one fragment and assert the expiry index still mirrors the buffer map.
pub(super) fn push_and_index(
    reassembler: &mut Reassembler,
    header: FragmentHeader,
    payload: &[u8],
    now: Instant,
) -> PushResult {
    let result = reassembler.push_at(header, payload, now);
    assert_mirrored(reassembler);
    match result {
        Ok(None) => PushResult::Buffered,
        Ok(Some(message)) => PushResult::Completed(message),
        Err(error) => PushResult::Rejected(error),
    }
}

/// Push a fragment that must be accepted without completing the series.
pub(super) fn push_ok(
    reassembler: &mut Reassembler,
    header: FragmentHeader,
    payload: &[u8],
    now: Instant,
) {
    assert!(
        matches!(
            push_and_index(reassembler, header, payload, now),
            PushResult::Buffered
        ),
        "the fragment must not complete the message",
    );
}

/// Purge at `now`, returning the evicted identifiers as an order-free set.
pub(super) fn purge(reassembler: &mut Reassembler, now: Instant) -> BTreeSet<u64> {
    let evicted = reassembler
        .purge_expired_at(now)
        .into_iter()
        .map(MessageId::get)
        .collect();
    assert_mirrored(reassembler);
    evicted
}

/// Assert the expiry index holds exactly one record per buffered partial.
pub(super) fn assert_mirrored(reassembler: &Reassembler) {
    assert_eq!(
        reassembler.expiry_index_len(),
        reassembler.buffered_len(),
        "the expiry index must hold exactly one record per buffered partial",
    );
}
