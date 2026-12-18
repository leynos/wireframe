//! Tests for the checked preamble-growth helper and its `read_more` effects.
//!
//! The arithmetic cases use plain integers, so proving that unrepresentable
//! growth is rejected before use never requires a large allocation.

use std::{
    convert::Infallible,
    io::{self, Cursor},
    pin::Pin,
    task::{Context, Poll},
};

use proptest::prelude::*;
use rstest::rstest;
use tokio::io::{AsyncRead, ReadBuf};

use super::{MAX_PREAMBLE_LEN, PreambleRejection, checked_preamble_end, read_more};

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

    /// Assert that `read_more` neither polled nor consumed input.
    fn assert_never_polled(&self) {
        assert_eq!(
            self.polls, 0,
            "a rejected or zero-byte request must not poll the reader"
        );
        assert_eq!(self.cursor.position(), 0, "no input may be consumed");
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

/// Assert that `error` is the typed preamble-too-long rejection.
fn assert_preamble_too_long(error: &PreambleRejection<Infallible>) {
    assert!(
        matches!(
            error,
            PreambleRejection::LimitExceeded { decode_error: None }
        ),
        "expected the typed preamble-too-long rejection, got {error:?}"
    );
}

/// Observable allocation state of a buffer before a `read_more` call.
///
/// Capturing contents, capacity and address lets a test prove that a rejected
/// or zero-byte request performed neither a resize nor a reallocation.
#[derive(Debug)]
struct BufferBaseline {
    /// Byte contents at capture time.
    contents: Vec<u8>,
    /// Allocation capacity at capture time.
    capacity: usize,
    /// Allocation address at capture time.
    pointer: *const u8,
}

impl BufferBaseline {
    /// Capture `contents`, `capacity` and `pointer` before the call.
    fn capture(contents: &[u8], capacity: usize, pointer: *const u8) -> Self {
        Self {
            contents: contents.to_vec(),
            capacity,
            pointer,
        }
    }

    /// Assert that `buffer` still has the captured contents and allocation.
    fn assert_unchanged(&self, buffer: &[u8], capacity: usize, pointer: *const u8) {
        assert_eq!(
            buffer.len(),
            self.contents.len(),
            "the length must not change"
        );
        assert_eq!(
            buffer,
            self.contents.as_slice(),
            "the contents must not change"
        );
        assert_eq!(capacity, self.capacity, "the capacity must not change");
        assert_eq!(pointer, self.pointer, "the allocation must not move");
    }
}

/// `read_more` scenario whose buffer and reader must remain untouched.
#[derive(Clone, Copy, Debug)]
enum UntouchedScenario {
    /// A full buffer refuses one more byte.
    AtCap,
    /// An unrepresentable additional length is rejected before arithmetic can
    /// wrap.
    Unrepresentable,
    /// A request one byte past the remaining capacity is rejected.
    PastCapacity,
    /// Zero growth at the cap succeeds without a poll.
    ZeroGrowth,
}

impl UntouchedScenario {
    /// Build the buffer, reader and requested growth for this scenario.
    fn prepare(self) -> (Vec<u8>, PollCountingReader, usize) {
        match self {
            Self::AtCap => (
                vec![0x3c_u8; MAX_PREAMBLE_LEN],
                PollCountingReader::new(&[1]),
                1,
            ),
            Self::Unrepresentable => {
                let mut buffer = vec![0x11_u8, 0x22, 0x33];
                buffer.reserve(MAX_PREAMBLE_LEN);
                (buffer, PollCountingReader::new(&[0x44, 0x55]), usize::MAX)
            }
            Self::PastCapacity => {
                let mut buffer = vec![0x11_u8, 0x22, 0x33];
                buffer.reserve(MAX_PREAMBLE_LEN);
                (
                    buffer,
                    PollCountingReader::new(&[0x44, 0x55]),
                    MAX_PREAMBLE_LEN - 3 + 1,
                )
            }
            Self::ZeroGrowth => (
                vec![0x7e_u8; MAX_PREAMBLE_LEN],
                PollCountingReader::new(&[0x01]),
                0,
            ),
        }
    }
}

#[rstest]
#[case::reject_at_cap(UntouchedScenario::AtCap)]
#[case::reject_unrepresentable(UntouchedScenario::Unrepresentable)]
#[case::reject_past_capacity(UntouchedScenario::PastCapacity)]
#[case::zero_growth_at_cap(UntouchedScenario::ZeroGrowth)]
#[tokio::test]
async fn read_more_leaves_rejected_or_zero_growth_input_untouched(
    #[case] scenario: UntouchedScenario,
) {
    let (mut buffer, mut reader, additional) = scenario.prepare();
    let baseline = BufferBaseline::capture(&buffer, buffer.capacity(), buffer.as_ptr());

    let outcome = read_more::<_, Infallible>(&mut reader, &mut buffer, additional).await;

    match scenario {
        UntouchedScenario::AtCap
        | UntouchedScenario::Unrepresentable
        | UntouchedScenario::PastCapacity => {
            assert_preamble_too_long(&outcome.expect_err("growth past the preamble cap must fail"));
        }
        UntouchedScenario::ZeroGrowth => {
            outcome.expect("a zero-byte request at the cap must succeed");
        }
    }

    baseline.assert_unchanged(&buffer, buffer.capacity(), buffer.as_ptr());
    reader.assert_never_polled();
}

#[tokio::test]
async fn exact_capacity_growth_appends_after_the_existing_prefix() {
    let prefix = [0x01_u8, 0x02, 0x03];
    let mut buffer = prefix.to_vec();
    let additional = MAX_PREAMBLE_LEN - prefix.len();
    let appended = vec![0xa5_u8; additional];
    let mut reader = PollCountingReader::new(&appended);

    read_more::<_, Infallible>(&mut reader, &mut buffer, additional)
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
