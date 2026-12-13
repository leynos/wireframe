//! Tests for outbound fragmentation and fragment batch helpers.

use std::num::NonZeroUsize;

use bincode::{BorrowDecode, Encode};
use rstest::rstest;

use crate::fragment::{
    FragmentBatch,
    FragmentFrame,
    FragmentIndex,
    FragmentationError,
    Fragmenter,
    MessageId,
    fragmenter::FragmentCursor,
};

#[derive(Debug, Encode, BorrowDecode)]
struct DummyMessage(Vec<u8>);

/// Result alias for fallible fragmenter test helpers.
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Checks a batch fragment's payload and last-fragment flag.
///
/// Reports a mismatch as an error rather than asserting: the lookup can fail,
/// and a helper is arrangement rather than a test, so it hands the verdict back
/// to the calling test.
fn check_fragment(
    batch: &FragmentBatch,
    index: usize,
    payload: &[u8],
    is_last: bool,
) -> TestResult {
    let fragment = batch
        .fragments()
        .get(index)
        .ok_or("fragment missing at requested index")?;
    if fragment.payload() != payload {
        return Err(format!(
            "fragment {index} payload {:?} did not match expected {payload:?}",
            fragment.payload()
        )
        .into());
    }
    if fragment.header().is_last_fragment() != is_last {
        return Err(format!("fragment {index} last-fragment flag should be {is_last}").into());
    }
    Ok(())
}

/// Concatenate the payload slices of a fragment sequence.
pub(super) fn concatenate_payloads(fragments: &[FragmentFrame]) -> Vec<u8> {
    fragments
        .iter()
        .flat_map(|fragment| fragment.payload().iter().copied())
        .collect()
}

#[test]
fn fragmenter_splits_payload_into_multiple_frames() {
    let fragmenter = Fragmenter::new(NonZeroUsize::new(3).expect("non-zero"));
    let payload: Vec<u8> = (0..8).collect();
    let batch = fragmenter
        .fragment_bytes(payload)
        .expect("fragment payload");

    assert_eq!(batch.len(), 3, "batch.len() should equal 3");
    assert!(
        batch.is_fragmented(),
        "assertion failed: batch.is_fragmented()"
    );
    assert_eq!(
        batch.message_id(),
        MessageId::new(0),
        "batch.message_id() should equal MessageId::new(0)"
    );

    check_fragment(&batch, 0, &[0, 1, 2], false).expect("check fragment 0");
    check_fragment(&batch, 1, &[3, 4, 5], false).expect("check fragment 1");
    check_fragment(&batch, 2, &[6, 7], true).expect("check fragment 2");
}

#[test]
fn fragmenter_handles_empty_payload() {
    let fragmenter = Fragmenter::new(NonZeroUsize::new(8).expect("non-zero"));
    let batch = fragmenter.fragment_bytes([]).expect("fragment empty");

    assert_eq!(batch.len(), 1, "batch.len() should equal 1");
    assert!(!batch.is_empty(), "assertion failed: !batch.is_empty()");
    assert!(
        !batch.is_fragmented(),
        "assertion failed: !batch.is_fragmented()"
    );
    let fragment = batch
        .fragments()
        .first()
        .expect("batch should contain at least one fragment");
    assert_eq!(
        fragment.payload(),
        [0u8; 0],
        "fragment.payload() should equal []"
    );
    assert!(
        fragment.header().is_last_fragment(),
        "assertion failed: fragment.header().is_last_fragment()"
    );
    assert_eq!(
        fragment.header().fragment_index(),
        FragmentIndex::zero(),
        "fragment.header().fragment_index() should equal FragmentIndex::zero()"
    );
}

#[test]
fn fragmenter_fragments_messages_and_increments_ids() {
    let fragmenter =
        Fragmenter::with_starting_id(NonZeroUsize::new(4).expect("non-zero"), MessageId::new(7));

    let batch = fragmenter
        .fragment_message(&DummyMessage(vec![1, 2, 3, 4, 5]))
        .expect("fragment message");
    assert_eq!(
        batch.message_id(),
        MessageId::new(7),
        "batch.message_id() should equal MessageId::new(7)"
    );
    assert_eq!(batch.len(), 2, "batch.len() should equal 2");
    assert!(
        batch.is_fragmented(),
        "assertion failed: batch.is_fragmented()"
    );

    let next_payload = vec![9, 9, 9];
    let next = fragmenter
        .fragment_bytes(next_payload)
        .expect("fragment bytes");
    assert_eq!(
        next.message_id(),
        MessageId::new(8),
        "next.message_id() should equal MessageId::new(8)"
    );
    assert_eq!(next.len(), 1, "next.len() should equal 1");
    assert!(
        !next.is_fragmented(),
        "assertion failed: !next.is_fragmented()"
    );
}

/// Extract the message from a caught panic payload.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or_default()
}

/// The checked increment behind `try_update` returns the configured
/// `u64::MAX - 1`, leaving the counter at `u64::MAX`; the following allocation
/// panics rather than wrapping. The panic check is scoped to the second call so
/// an early panic cannot satisfy it.
#[test]
fn fragmenter_allocates_last_representable_id_before_exhaustion() {
    let fragmenter = Fragmenter::with_starting_id(
        NonZeroUsize::new(4).expect("non-zero"),
        MessageId::new(u64::MAX - 1),
    );

    assert_eq!(
        fragmenter.next_message_id(),
        MessageId::new(u64::MAX - 1),
        "the first allocation should return the configured starting id"
    );

    let exhausted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fragmenter.next_message_id()
    }))
    .expect_err("the exhausted counter should panic rather than wrap");
    // Dereference the box so the helper inspects the panic payload rather
    // than the boxed `dyn Any` itself.
    let message = panic_message(&*exhausted);
    assert!(
        message.contains("message id counter exhausted at"),
        "unexpected panic message: {message}"
    );
}

#[test]
fn fragment_batch_into_iterator_yields_all_fragments() {
    let fragmenter = Fragmenter::new(NonZeroUsize::new(2).expect("non-zero"));
    let payload = [1_u8, 2, 3];
    let batch = fragmenter
        .fragment_bytes(payload)
        .expect("split into fragments");

    let payloads: Vec<Vec<u8>> = batch
        .into_iter()
        .map(|fragment| fragment.payload().to_vec())
        .collect();
    assert_eq!(
        payloads,
        vec![vec![1, 2], vec![3]],
        "payloads should equal vec![vec![1, 2], vec![3]]"
    );
}

#[test]
fn fragmenter_respects_explicit_message_ids() {
    let fragmenter =
        Fragmenter::with_starting_id(NonZeroUsize::new(2).expect("non-zero"), MessageId::new(10));
    let payload = [7_u8, 8, 9];
    let batch = fragmenter
        .fragment_with_id(MessageId::new(500), payload)
        .expect("fragment with explicit id");
    assert_eq!(
        batch.message_id(),
        MessageId::new(500),
        "batch.message_id() should equal MessageId::new(500)"
    );
    assert_eq!(batch.len(), 2, "batch.len() should equal 2");

    let next = fragmenter.fragment_bytes([1_u8]).expect("next fragment");
    assert_eq!(
        next.message_id(),
        MessageId::new(10),
        "next.message_id() should equal MessageId::new(10)"
    );
}

#[test]
fn fragmenter_returns_error_for_out_of_bounds_slice() {
    let fragmenter = Fragmenter::new(NonZeroUsize::new(4).expect("non-zero"));
    let payload = [1_u8, 2, 3, 4];

    let err = fragmenter
        .build_fragments_from_for_tests(
            MessageId::new(1),
            &payload,
            FragmentCursor::new(payload.len() + 1, FragmentIndex::zero()),
        )
        .expect_err("invalid slice should produce an error");
    match err {
        FragmentationError::SliceBounds { offset, end, total } => {
            assert_eq!(
                offset,
                payload.len() + 1,
                "offset should equal payload.len() + 1"
            );
            assert_eq!(end, payload.len() + 1, "end should equal payload.len() + 1");
            assert_eq!(total, payload.len(), "total should equal payload.len()");
        }
        other => panic!("expected SliceBounds, got {other:?}"),
    }
}

/// A cursor at or just before the payload end stays within bounds.
///
/// The exact-end case proves the bound check accepts equality and yields no
/// frames, while the one-byte-before case proves the loop still emits the final
/// fragment.
#[rstest]
#[case(4, Vec::<Vec<u8>>::new())]
#[case(3, vec![vec![4_u8]])]
fn build_fragments_from_accepts_cursor_at_payload_boundary(
    #[case] offset: usize,
    #[case] expected_payloads: Vec<Vec<u8>>,
) {
    let fragmenter = Fragmenter::new(NonZeroUsize::new(4).expect("non-zero fragment size"));
    let payload = [1_u8, 2, 3, 4];

    let fragments = fragmenter
        .build_fragments_from_for_tests(
            MessageId::new(1),
            &payload,
            FragmentCursor::new(offset, FragmentIndex::zero()),
        )
        .expect("a cursor at or before the payload end must be accepted");

    let payloads: Vec<Vec<u8>> = fragments
        .iter()
        .map(|fragment| fragment.payload().to_vec())
        .collect();
    assert_eq!(
        payloads, expected_payloads,
        "fragment payloads should match the expected sequence"
    );

    for (position, fragment) in fragments.iter().enumerate() {
        assert_eq!(
            fragment.header().is_last_fragment(),
            position + 1 == fragments.len(),
            "only the final fragment should carry the last-fragment flag"
        );
    }
}

/// `FragmentBatch::into_fragments` returns the same frames the batch iterates.
#[rstest]
#[case(4)]
#[case(9)]
fn fragment_batch_into_fragments_preserves_frame_sequence(#[case] payload_len: usize) {
    const MAX_FRAGMENT_SIZE: usize = 4;
    let fragmenter = Fragmenter::new(NonZeroUsize::new(MAX_FRAGMENT_SIZE).expect("non-zero"));
    let payload: Vec<u8> = (0..payload_len)
        .map(|offset| u8::try_from(offset).expect("payload offset fits in u8"))
        .collect();
    let message_id = MessageId::new(600);

    let batch = fragmenter
        .fragment_with_id(message_id, payload.clone())
        .expect("split payload into fragments");
    let iterated: Vec<FragmentFrame> = batch.clone().into_iter().collect();
    let fragments = batch.into_fragments();

    assert_eq!(
        fragments.len(),
        payload_len.div_ceil(MAX_FRAGMENT_SIZE),
        "into_fragments must return one frame per payload chunk"
    );
    assert_eq!(
        fragments, iterated,
        "into_fragments must match the batch's IntoIterator output"
    );
    for (position, fragment) in fragments.iter().enumerate() {
        assert_eq!(
            fragment.header().fragment_index(),
            FragmentIndex::new(u32::try_from(position).expect("fragment position fits in u32")),
            "fragment indices must ascend from zero"
        );
        assert_eq!(
            fragment.header().is_last_fragment(),
            position + 1 == fragments.len(),
            "only the final fragment should carry the last-fragment flag"
        );
    }
    assert_eq!(
        concatenate_payloads(&fragments),
        payload,
        "concatenating fragment payloads must reconstruct the message"
    );
}

/// Concurrent callers each receive a distinct identifier and none observes the
/// exhaustion panic, so the compare-exchange behind `try_update` retries on
/// contention rather than failing.
#[test]
fn fragmenter_allocates_distinct_ids_under_contention() -> TestResult {
    const THREADS: usize = 8;
    const IDS_PER_THREAD: usize = 2_000;

    let fragmenter = std::sync::Arc::new(Fragmenter::new(
        NonZeroUsize::new(8).ok_or("fragment size must be non-zero")?,
    ));
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let thread_fragmenter = std::sync::Arc::clone(&fragmenter);
            std::thread::spawn(move || {
                (0..IDS_PER_THREAD)
                    .map(|_| thread_fragmenter.next_message_id())
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut ids = std::collections::HashSet::new();
    for handle in handles {
        let batch = handle.join().map_err(|_| "id allocation thread panicked")?;
        ids.extend(batch);
    }
    if ids.len() != THREADS * IDS_PER_THREAD {
        return Err(format!(
            "expected {} distinct identifiers, observed {}",
            THREADS * IDS_PER_THREAD,
            ids.len()
        )
        .into());
    }
    Ok(())
}
