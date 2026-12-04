//! Bounded CRLF line scanning for the RESP parser.
//!
//! The scan never consumes partial input: it reports `Ok(None)` when the line
//! may still complete. The line-length bound is enforced by bounding the
//! search window rather than by examining every buffered byte, and the
//! example's framing policy stays local:
//!
//! - A line may hold at most `max_len` bytes before its CRLF.
//! - A carriage return at exactly `max_len` is still searched for its line feed; the first offset
//!   beyond that bound is out of range.
//! - A trailing carriage return, or a delimiter-free buffer no longer than `max_len + 1` bytes, is
//!   incomplete rather than an error.
//! - A carriage return not followed by a line feed, and a line feed without a carriage return,
//!   remain line content.
//!
//! [`RespAdapter`](super::codec::RespAdapter) applies a second, whole-frame cap
//! after this scan, so this module mirrors only the parser's line-length
//! policy and does not claim to bound a complete frame.

use std::io;

use bytes::BytesMut;

/// A search window bounded by the buffered tail and the line-length cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SearchWindow {
    /// Number of offsets that could hold a carriage return.
    candidates: usize,
    /// Number of bytes to search, including the LF lookahead for the last
    /// candidate.
    search_len: usize,
}

impl SearchWindow {
    /// Bound a scan over a tail of `tail_len` bytes for a `max_len` line.
    ///
    /// Both lengths are relative to the tail, so the computation never forms
    /// `start + max_len + 1` and cannot overflow a caller's offset.
    const fn new(tail_len: usize, max_len: usize) -> Self {
        let candidates = bounded_min(tail_len, max_len.saturating_add(1));
        let search_len = bounded_min(tail_len, candidates.saturating_add(1));
        Self {
            candidates,
            search_len,
        }
    }
}

/// Return the smaller of two lengths in a `const` context.
const fn bounded_min(left: usize, right: usize) -> usize { if left < right { left } else { right } }

/// Find a bounded CRLF line without consuming partial input.
pub(super) fn parse_line(
    buf: &BytesMut,
    start: usize,
    max_len: usize,
) -> Result<Option<(&[u8], usize)>, io::Error> {
    let Some(tail) = buf.get(start..) else {
        return Ok(None);
    };
    let window = SearchWindow::new(tail.len(), max_len);
    let searchable = tail
        .get(..window.search_len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "line bounds"))?;
    match memchr::memmem::find(searchable, b"\r\n") {
        Some(position) => {
            let line = tail
                .get(..position)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "line bounds"))?;
            Ok(Some((line, start + position + 2)))
        }
        None if tail.len() > window.candidates => {
            Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"))
        }
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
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
    #[case::cr_at_limit_without_lf(b"abc\r", 0, 2)]
    #[case::unterminated_within_limit(b"abc", 0, 2)]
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
            "the scanner must produce the intended outcome for {input:?} at start {start} with \
             limit {max_len}"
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
        /// Arbitrary bytes, starts, and limits agree with the bytewise oracle.
        #[test]
        fn arbitrary_scans_match_the_oracle(
            input in proptest::collection::vec(crlf_biased_byte(), 0..=64),
            start in 0usize..=72,
            max_len in prop_oneof![0usize..=32, Just(usize::MAX)],
        ) {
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
}
