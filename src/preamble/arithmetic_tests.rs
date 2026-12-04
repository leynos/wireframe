//! Tests for the checked preamble-growth helper and its `read_more` effects.
//!
//! The arithmetic cases use plain integers, so proving that unrepresentable
//! growth is rejected before use never requires a large allocation.

use std::{
    io::{self, Cursor},
    pin::Pin,
    task::{Context, Poll},
};

use proptest::prelude::*;
use rstest::rstest;
use tokio::io::{AsyncRead, ReadBuf};

use super::{MAX_PREAMBLE_LEN, PREAMBLE_TOO_LONG_ERROR, checked_preamble_end, read_more};

/// Boundary table for the checked preamble-growth helper.
///
/// The accepted rows land exactly on the 1 KiB cap. The rejected rows are one
/// byte past it, an unrepresentable sum, or a start already above the cap.
#[rstest]
#[case::empty_growth(0, 0, Some(0))]
#[case::fill_empty_buffer(0, MAX_PREAMBLE_LEN, Some(MAX_PREAMBLE_LEN))]
#[case::fill_one_byte_short(1, MAX_PREAMBLE_LEN - 1, Some(MAX_PREAMBLE_LEN))]
#[case::zero_growth_at_cap(MAX_PREAMBLE_LEN, 0, Some(MAX_PREAMBLE_LEN))]
#[case::one_past_empty_cap(0, MAX_PREAMBLE_LEN + 1, None)]
#[case::one_past_partial_cap(1, MAX_PREAMBLE_LEN, None)]
#[case::one_past_full_cap(MAX_PREAMBLE_LEN, 1, None)]
#[case::start_above_cap(MAX_PREAMBLE_LEN + 1, 0, None)]
#[case::overflow_from_one(1, usize::MAX, None)]
#[case::overflow_from_max(usize::MAX, 1, None)]
#[case::overflow_from_max_pair(usize::MAX, usize::MAX, None)]
fn checked_preamble_end_accepts_exact_capacity_and_rejects_excess(
    #[case] start: usize,
    #[case] additional: usize,
    #[case] expected: Option<usize>,
) {
    assert_eq!(
        checked_preamble_end(start, additional),
        expected,
        "unexpected checked end for start {start} and additional {additional}"
    );
}

/// Generate starts and growth requests around the cap and the top of `usize`.
///
/// Uniform sampling almost never lands beside a boundary, so explicit values
/// and narrow ranges keep the interesting cases in play without allocating.
fn preamble_growth_values() -> impl Strategy<Value = usize> {
    prop_oneof![
        Just(0),
        Just(1),
        Just(MAX_PREAMBLE_LEN - 1),
        Just(MAX_PREAMBLE_LEN),
        Just(MAX_PREAMBLE_LEN + 1),
        Just(usize::MAX - 1),
        Just(usize::MAX),
        0..=(2 * MAX_PREAMBLE_LEN),
        MAX_PREAMBLE_LEN.saturating_sub(2)..=(MAX_PREAMBLE_LEN + 2),
        (usize::MAX - 4)..=usize::MAX,
    ]
}

proptest! {
    /// The checked helper agrees with a remaining-capacity oracle.
    ///
    /// The oracle subtracts from the cap rather than using `checked_add`, so
    /// the property does not merely repeat the implementation. A rejected
    /// request must be a true overflow or an overflow-free excess, and an
    /// accepted end must satisfy the documented cap, ordering and growth
    /// contract. Only integers are generated, so no large buffer is built.
    #[test]
    fn checked_preamble_end_matches_remaining_capacity_oracle(
        start in preamble_growth_values(),
        additional in preamble_growth_values(),
    ) {
        let expected = if start > MAX_PREAMBLE_LEN {
            None
        } else if additional <= MAX_PREAMBLE_LEN - start {
            Some(start + additional)
        } else {
            None
        };

        let actual = checked_preamble_end(start, additional);
        prop_assert_eq!(actual, expected, "start {} additional {}", start, additional);

        if let Some(end) = actual {
            prop_assert!(end <= MAX_PREAMBLE_LEN, "end {} above the cap", end);
            prop_assert!(end >= start, "end {} below start {}", end, start);
            prop_assert_eq!(end - start, additional);
        }
    }
}

/// Cursor-backed reader that records how often `read_more` polls it.
///
/// The cursor supplies deterministic bytes for successful reads, while the
/// poll counter lets a rejection test prove that no read was attempted.
#[derive(Debug)]
struct PollCountingReader {
    /// Bytes still available to the delegate cursor.
    cursor: Cursor<Vec<u8>>,
    /// Number of completed `poll_read` calls.
    polls: usize,
}

impl PollCountingReader {
    /// Wrap `data` so the delegate cursor can serve it.
    fn new(data: &[u8]) -> Self {
        Self {
            cursor: Cursor::new(data.to_vec()),
            polls: 0,
        }
    }
}

impl AsyncRead for PollCountingReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.polls += 1;
        Pin::new(&mut self.cursor).poll_read(cx, buf)
    }
}

#[tokio::test]
async fn preamble_read_buffer_never_grows_past_ceiling() {
    let mut buffer = vec![0x3c_u8; MAX_PREAMBLE_LEN];
    let capacity = buffer.capacity();
    let pointer = buffer.as_ptr();
    let mut reader = PollCountingReader::new(&[1]);
    let error = read_more(&mut reader, &mut buffer, 1)
        .await
        .expect_err("growth past the preamble cap must fail");
    assert!(
        matches!(
            error,
            bincode::error::DecodeError::Other(PREAMBLE_TOO_LONG_ERROR)
        ),
        "expected the typed preamble-too-long error, got {error:?}"
    );
    assert_eq!(
        buffer.len(),
        MAX_PREAMBLE_LEN,
        "buffer.len() should equal MAX_PREAMBLE_LEN"
    );
    assert!(
        buffer.iter().all(|&byte| byte == 0x3c),
        "the rejected request must not alter the buffer contents"
    );
    assert_eq!(buffer.capacity(), capacity, "the capacity must not change");
    assert_eq!(buffer.as_ptr(), pointer, "the allocation must not move");
    assert_eq!(
        reader.polls, 0,
        "a rejected request must not poll the reader"
    );
    assert_eq!(reader.cursor.position(), 0, "no input may be consumed");
}

#[rstest]
#[case::unrepresentable_total(usize::MAX)]
#[case::one_past_remaining_capacity(MAX_PREAMBLE_LEN - 3 + 1)]
#[tokio::test]
async fn rejected_growth_leaves_the_buffer_and_reader_untouched(#[case] additional: usize) {
    let original = [0x11_u8, 0x22, 0x33];
    let mut buffer = original.to_vec();
    buffer.reserve(MAX_PREAMBLE_LEN);
    let capacity = buffer.capacity();
    let pointer = buffer.as_ptr();
    let mut reader = PollCountingReader::new(&[0x44, 0x55]);

    let error = read_more(&mut reader, &mut buffer, additional)
        .await
        .expect_err("growth past the preamble cap must fail");

    assert!(
        matches!(
            error,
            bincode::error::DecodeError::Other(PREAMBLE_TOO_LONG_ERROR)
        ),
        "expected the typed preamble-too-long error, got {error:?}"
    );
    assert_eq!(buffer.len(), original.len(), "the length must not change");
    assert_eq!(buffer, original, "the contents must not change");
    assert_eq!(buffer.capacity(), capacity, "the capacity must not change");
    assert_eq!(buffer.as_ptr(), pointer, "the allocation must not move");
    assert_eq!(
        reader.polls, 0,
        "a rejected request must not poll the reader"
    );
    assert_eq!(reader.cursor.position(), 0, "no input may be consumed");
}

#[tokio::test]
async fn exact_capacity_growth_appends_after_the_existing_prefix() {
    let prefix = [0x01_u8, 0x02, 0x03];
    let mut buffer = prefix.to_vec();
    let additional = MAX_PREAMBLE_LEN - prefix.len();
    let appended = vec![0xa5_u8; additional];
    let mut reader = PollCountingReader::new(&appended);

    read_more(&mut reader, &mut buffer, additional)
        .await
        .expect("growth landing exactly on the cap must be accepted");

    assert_eq!(
        buffer.len(),
        MAX_PREAMBLE_LEN,
        "buffer.len() should equal MAX_PREAMBLE_LEN"
    );
    assert_eq!(
        buffer.get(..prefix.len()),
        Some(prefix.as_slice()),
        "the existing prefix must be retained"
    );
    assert_eq!(
        buffer.get(prefix.len()..),
        Some(appended.as_slice()),
        "the appended bytes must follow the prefix"
    );
    assert_eq!(
        reader.cursor.position(),
        additional as u64,
        "the reader must deliver exactly the requested bytes"
    );
}

#[tokio::test]
async fn zero_growth_at_the_cap_succeeds_without_polling() {
    let mut buffer = vec![0x7e_u8; MAX_PREAMBLE_LEN];
    let capacity = buffer.capacity();
    let pointer = buffer.as_ptr();
    let mut reader = PollCountingReader::new(&[0x01]);

    read_more(&mut reader, &mut buffer, 0)
        .await
        .expect("a zero-byte request at the cap must succeed");

    assert_eq!(
        buffer.len(),
        MAX_PREAMBLE_LEN,
        "buffer.len() should equal MAX_PREAMBLE_LEN"
    );
    assert!(
        buffer.iter().all(|&byte| byte == 0x7e),
        "zero growth must not alter the buffer contents"
    );
    assert_eq!(buffer.capacity(), capacity, "the capacity must not change");
    assert_eq!(buffer.as_ptr(), pointer, "the allocation must not move");
    assert_eq!(
        reader.polls, 0,
        "a zero-byte request must not poll the reader"
    );
}
