//! Boundary and oracle tests for bounded CRLF scanning.
//!
//! The bytewise scanner that shipped before the `memchr` adoption is kept
//! here as a behavioural oracle. Every replacement search must agree with
//! it on incomplete results, line bytes, absolute next offsets, and error
//! kind and message.

use std::io;

use bytes::BytesMut;
use proptest::prelude::*;
use rstest::rstest;

use super::{SearchWindow, parse_line};

/// A scanner result normalized for comparison.
///
/// `io::Error` does not implement `PartialEq`, so error outcomes keep the
/// kind and rendered message instead.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The line was found, with the bytes before its CRLF and the absolute
    /// index just past the delimiter.
    Found(Vec<u8>, usize),
    /// The buffered bytes cannot decide the line yet.
    Incomplete,
    /// The scanner rejected the input.
    Rejected(io::ErrorKind, String),
}

/// Convert one scanner result into its comparable form.
fn outcome(result: Result<Option<(&[u8], usize)>, io::Error>) -> Outcome {
    match result {
        Ok(Some((line, next))) => Outcome::Found(line.to_vec(), next),
        Ok(None) => Outcome::Incomplete,
        Err(error) => Outcome::Rejected(error.kind(), error.to_string()),
    }
}

/// The pre-`memchr` bytewise scanner, retained as a behavioural oracle.
fn oracle_parse_line(
    buf: &BytesMut,
    start: usize,
    max_len: usize,
) -> Result<Option<(&[u8], usize)>, io::Error> {
    match oracle_scan_line(buf, start, max_len)? {
        OracleLineScan::Found(line, next) => Ok(Some((line, next))),
        OracleLineScan::Incomplete | OracleLineScan::Continue => Ok(None),
    }
}

/// Examine each buffered byte from `start` until one decides the scan.
fn oracle_scan_line(
    buf: &BytesMut,
    start: usize,
    max_len: usize,
) -> Result<OracleLineScan<'_>, io::Error> {
    for index in start..buf.len() {
        let scan = oracle_scan_byte(buf, start, index, max_len)?;
        if !matches!(scan, OracleLineScan::Continue) {
            return Ok(scan);
        }
    }
    Ok(OracleLineScan::Continue)
}

/// What examining one byte of a bounded line scan decided.
enum OracleLineScan<'a> {
    /// Keep scanning at the next byte.
    Continue,
    /// A `\r` was the last buffered byte, so the line may still complete.
    Incomplete,
    /// The line, and the index just past its CRLF.
    Found(&'a [u8], usize),
}

/// Examine the byte at `index`, enforcing the line-length bound first.
fn oracle_scan_byte(
    buf: &BytesMut,
    start: usize,
    index: usize,
    max_len: usize,
) -> Result<OracleLineScan<'_>, io::Error> {
    if index.saturating_sub(start) > max_len {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
    }
    if buf.get(index).copied() != Some(b'\r') {
        return Ok(OracleLineScan::Continue);
    }
    match buf.get(index + 1).copied() {
        None => Ok(OracleLineScan::Incomplete),
        Some(b'\n') => {
            let line = buf
                .get(start..index)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "line bounds"))?;
            Ok(OracleLineScan::Found(line, index + 2))
        }
        Some(_) => Ok(OracleLineScan::Continue),
    }
}

/// Bytes biased towards CR and LF so generated scans reach delimiter paths.
fn crlf_biased_byte() -> impl Strategy<Value = u8> {
    prop_oneof![Just(b'\r'), Just(b'\n'), any::<u8>()]
}

/// Offset of the first CRLF in `tail`, if any.
fn first_delimiter(tail: &[u8]) -> Option<usize> {
    tail.windows(2)
        .position(|pair| pair.first() == Some(&b'\r') && pair.get(1) == Some(&b'\n'))
}

/// The scanned tail starting at `start`, or an empty tail past the buffer end.
fn tail_from(input: &[u8], start: usize) -> &[u8] { input.get(start..).unwrap_or(&[]) }

/// A limit strategy biased towards the boundaries that decide one scan.
///
/// The boundaries are relative to the scanned tail, because that is what the
/// scanner bounds: a delimiter at tail offset 3 must bias the limit around 3
/// whatever the buffer prefix before `start` contains.
fn biased_max_len(tail_len: usize, delimiter: Option<usize>) -> impl Strategy<Value = usize> {
    let boundary = delimiter.unwrap_or(tail_len);
    prop_oneof![
        Just(0usize),
        Just(1usize),
        Just(boundary.saturating_sub(1)),
        Just(boundary),
        Just(boundary.saturating_add(1)),
        Just(tail_len),
        Just(usize::MAX),
        0usize..=tail_len.saturating_add(2),
    ]
}

/// A generated buffer, start offset, and tail-relative biased limit.
fn scan_case() -> impl Strategy<Value = (Vec<u8>, usize, usize)> {
    proptest::collection::vec(crlf_biased_byte(), 0..=64).prop_flat_map(|input| {
        let input_len = input.len();
        (0usize..=input_len.saturating_add(2)).prop_flat_map(move |start| {
            let tail = tail_from(&input, start);
            let max_len = biased_max_len(tail.len(), first_delimiter(tail));
            (Just(input.clone()), Just(start), max_len)
        })
    })
}

/// A window boundary case and the searched length it must produce.
#[rstest]
#[case::empty_tail(0, 0, 0)]
#[case::empty_tail_with_limit(0, 8, 0)]
#[case::tail_inside_cap(2, 8, 2)]
#[case::tail_at_cap(8, 8, 8)]
#[case::tail_one_past_cap(9, 8, 9)]
#[case::tail_two_past_cap(10, 8, 10)]
#[case::zero_limit(6, 0, 2)]
#[case::limit_max(6, usize::MAX, 6)]
#[case::tail_max(usize::MAX, 4, 6)]
#[case::both_max(usize::MAX, usize::MAX, usize::MAX)]
fn search_window_stays_within_the_tail_and_cap(
    #[case] tail_len: usize,
    #[case] max_len: usize,
    #[case] expected_search_len: usize,
) {
    let window = SearchWindow::new(tail_len, max_len);
    assert_eq!(
        window.search_len, expected_search_len,
        "the search window must cover every candidate CR and one LF lookahead"
    );
    assert!(
        window.search_len <= tail_len,
        "the search window must not exceed the buffered tail"
    );
    assert!(
        window.search_len <= max_len.saturating_add(2),
        "the search window must not exceed the cap plus CRLF lookahead"
    );
    assert!(
        window.candidates <= max_len.saturating_add(1),
        "the candidate count must include exactly the offsets at or below the cap"
    );
    assert!(
        window.candidates <= tail_len,
        "the candidate count must not exceed the buffered tail"
    );
}

proptest! {
    /// Arbitrary tail lengths and caps keep the same relative bounds.
    #[test]
    fn search_window_is_bounded_for_arbitrary_lengths(
        tail_len in any::<usize>(),
        max_len in any::<usize>(),
    ) {
        let window = SearchWindow::new(tail_len, max_len);
        prop_assert!(window.search_len <= tail_len);
        prop_assert!(window.search_len <= max_len.saturating_add(2));
        prop_assert!(window.candidates <= max_len.saturating_add(1));
        prop_assert!(window.candidates <= tail_len);
    }
}

/// Production search agrees with the bytewise oracle at every boundary.
#[rstest]
#[case::empty_input(b"", 0, 8)]
#[case::absent_delimiter(b"+OK", 1, 8)]
#[case::line_at_exact_limit(b"ab\r\n", 0, 2)]
#[case::line_over_limit(b"abc\r\n", 0, 2)]
#[case::split_crlf(b"ab\r", 0, 2)]
#[case::trailing_cr(b"ab\r", 2, 2)]
#[case::lone_cr_in_content(b"a\rb\r\n", 0, 8)]
#[case::lone_lf_in_content(b"a\nb\r\n", 0, 8)]
#[case::offset_start(b"xxab\r\n", 2, 2)]
#[case::start_past_end(b"ab\r\n", 8, 2)]
#[case::start_equals_len(b"ab\r\n", 4, 8)]
#[case::start_usize_max(b"ab\r\n", usize::MAX, 8)]
#[case::cr_at_limit_without_lf(b"abc\r", 0, 2)]
#[case::unterminated_within_limit(b"abc", 0, 2)]
#[case::zero_limit_with_crlf(b"\r\n", 0, 0)]
#[case::zero_limit_with_a(b"a", 0, 0)]
#[case::zero_limit_with_cr(b"\r", 0, 0)]
#[case::max_len_usize_max(b"ab\r\n", 0, usize::MAX)]
#[case::adjacent_crs(b"\r\r\n", 0, 8)]
#[case::first_of_multiple_delimiters(b"a\r\nb\r\n", 0, 8)]
#[case::cr_followed_by_other(b"ab\rX", 0, 2)]
#[case::offset_start_with_tail(b"xxabc\r\nTAIL", 2, 3)]
#[case::offset_start_trailing_cr(b"xxabc\r", 2, 3)]
#[case::offset_start_unterminated(b"xxabcd", 2, 3)]
#[case::offset_start_over_limit(b"xxabcd\r\n", 2, 3)]
fn parse_line_matches_bytewise_oracle(
    #[case] input: &[u8],
    #[case] start: usize,
    #[case] max_len: usize,
) {
    let buf = BytesMut::from(input);
    assert_eq!(
        outcome(parse_line(&buf, start, max_len)),
        outcome(oracle_parse_line(&buf, start, max_len)),
        "production and oracle must agree for {input:?} at start {start} with limit {max_len}"
    );
}

/// Direct boundary outcomes, specified independently of the oracle.
#[rstest]
#[case::empty_input(b"", 0, 4, Outcome::Incomplete)]
#[case::absent_delimiter(b"+OK", 1, 8, Outcome::Incomplete)]
#[case::exact_limit_line(
    b"ab\r\n",
    0,
    2,
    Outcome::Found(b"ab".to_vec(), 4)
)]
#[case::over_limit_line(
    b"abc\r\n",
    0,
    2,
    Outcome::Rejected(io::ErrorKind::InvalidData, "line too long".to_owned())
)]
#[case::split_crlf(b"ab\r", 0, 2, Outcome::Incomplete)]
#[case::trailing_cr_beyond_cap(
    b"abc\r",
    0,
    2,
    Outcome::Rejected(io::ErrorKind::InvalidData, "line too long".to_owned())
)]
#[case::malformed_cr(
    b"a\rb\r\n",
    0,
    8,
    Outcome::Found(b"a\rb".to_vec(), 5)
)]
#[case::lone_lf(b"a\nb\r\n", 0, 8, Outcome::Found(b"a\nb".to_vec(), 5))]
#[case::zero_limit_with_crlf(
    b"\r\n",
    0,
    0,
    Outcome::Found(b"".to_vec(), 2)
)]
#[case::zero_limit_with_a(b"a", 0, 0, Outcome::Incomplete)]
#[case::zero_limit_with_cr(b"\r", 0, 0, Outcome::Incomplete)]
#[case::start_equals_len(b"ab\r\n", 4, 8, Outcome::Incomplete)]
#[case::start_usize_max(b"ab\r\n", usize::MAX, 8, Outcome::Incomplete)]
#[case::max_len_usize_max(
    b"ab\r\n",
    0,
    usize::MAX,
    Outcome::Found(b"ab".to_vec(), 4)
)]
#[case::adjacent_crs(b"\r\r\n", 0, 8, Outcome::Found(b"\r".to_vec(), 3))]
#[case::first_of_multiple_delimiters(
    b"a\r\nb\r\n",
    0,
    8,
    Outcome::Found(b"a".to_vec(), 3)
)]
#[case::cr_followed_by_other(
    b"ab\rX",
    0,
    2,
    Outcome::Rejected(io::ErrorKind::InvalidData, "line too long".to_owned())
)]
#[case::offset_start_with_tail(
    b"xxabc\r\nTAIL",
    2,
    3,
    Outcome::Found(b"abc".to_vec(), 7)
)]
#[case::offset_start_trailing_cr(b"xxabc\r", 2, 3, Outcome::Incomplete)]
#[case::offset_start_unterminated(b"xxabcd", 2, 3, Outcome::Incomplete)]
#[case::offset_start_over_limit(
    b"xxabcd\r\n",
    2,
    3,
    Outcome::Rejected(io::ErrorKind::InvalidData, "line too long".to_owned())
)]
fn boundary_outcomes_are_intended(
    #[case] input: &[u8],
    #[case] start: usize,
    #[case] max_len: usize,
    #[case] expected: Outcome,
) {
    let buf = BytesMut::from(input);
    assert_eq!(
        outcome(parse_line(&buf, start, max_len)),
        expected,
        "the scanner must produce the intended outcome for {input:?} at start {start} with limit \
         {max_len}"
    );
}

/// Consecutive frames are found at increasing absolute offsets.
#[test]
fn multiple_frames_yield_successive_lines() {
    let buf = BytesMut::from(b"+OK\r\n:1\r\n".as_slice());
    assert_eq!(
        outcome(parse_line(&buf, 1, 8)),
        Outcome::Found(b"OK".to_vec(), 5),
        "the first line must end at its delimiter"
    );
    assert_eq!(
        outcome(parse_line(&buf, 5, 8)),
        Outcome::Found(b":1".to_vec(), 9),
        "the second line must start at the first frame's boundary"
    );
}

/// Scanning starts at the supplied offset, not the buffer start.
#[test]
fn start_offset_bounds_the_scan() {
    let buf = BytesMut::from(b"xxab\r\n".as_slice());
    assert_eq!(
        outcome(parse_line(&buf, 2, 2)),
        Outcome::Found(b"ab".to_vec(), 6),
        "a scan must ignore bytes before its start offset"
    );
    assert_eq!(
        outcome(parse_line(&buf, 8, 2)),
        Outcome::Incomplete,
        "a start past the buffer end must be incomplete"
    );
}

proptest! {
    /// Arbitrary bytes, starts, and biased limits agree with the oracle.
    #[test]
    fn arbitrary_scans_match_the_oracle((input, start, max_len) in scan_case()) {
        let buf = BytesMut::from(input.as_slice());
        prop_assert_eq!(
            outcome(parse_line(&buf, start, max_len)),
            outcome(oracle_parse_line(&buf, start, max_len)),
            "production and oracle must agree for input {:?}, start {}, limit {}",
            input,
            start,
            max_len,
        );
    }
}
