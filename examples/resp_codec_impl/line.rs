//! Bounded CRLF line scanning for the RESP parser.
//!
//! The scan never consumes partial input: it reports `Ok(None)` when the line
//! may still complete, and it enforces the line-length bound on every byte it
//! examines.

use std::io;

use bytes::BytesMut;

/// Find a bounded CRLF line without consuming partial input.
pub(super) fn parse_line(
    buf: &BytesMut,
    start: usize,
    max_len: usize,
) -> Result<Option<(&[u8], usize)>, io::Error> {
    match scan_line(buf, start, max_len)? {
        LineScan::Found(line, next) => Ok(Some((line, next))),
        LineScan::Incomplete | LineScan::Continue => Ok(None),
    }
}

/// Examine each buffered byte from `start` until one decides the scan.
fn scan_line(buf: &BytesMut, start: usize, max_len: usize) -> Result<LineScan<'_>, io::Error> {
    for index in start..buf.len() {
        let scan = scan_byte(buf, start, index, max_len)?;
        if !matches!(scan, LineScan::Continue) {
            return Ok(scan);
        }
    }
    Ok(LineScan::Continue)
}

/// What examining one byte of a bounded line scan decided.
enum LineScan<'a> {
    /// Keep scanning at the next byte.
    Continue,
    /// A `\r` was the last buffered byte, so the line may still complete.
    Incomplete,
    /// The line, and the index just past its CRLF.
    Found(&'a [u8], usize),
}

/// Examine the byte at `index`, enforcing the line-length bound first.
fn scan_byte(
    buf: &BytesMut,
    start: usize,
    index: usize,
    max_len: usize,
) -> Result<LineScan<'_>, io::Error> {
    if index.saturating_sub(start) > max_len {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
    }
    if buf.get(index).copied() != Some(b'\r') {
        return Ok(LineScan::Continue);
    }
    match buf.get(index + 1).copied() {
        None => Ok(LineScan::Incomplete),
        Some(b'\n') => {
            let line = buf
                .get(start..index)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "line bounds"))?;
            Ok(LineScan::Found(line, index + 2))
        }
        Some(_) => Ok(LineScan::Continue),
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

    use super::parse_line;

    /// A scanner result normalised for comparison.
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

    /// Empty input cannot decide a line and is not an error.
    #[test]
    fn empty_input_is_incomplete() {
        let buf = BytesMut::new();
        assert_eq!(
            outcome(parse_line(&buf, 0, 4)),
            Outcome::Incomplete,
            "an empty buffer must wait for more input"
        );
    }

    /// A buffer without any carriage return cannot complete a line.
    #[test]
    fn absent_delimiter_is_incomplete() {
        let buf = BytesMut::from(b"+OK".as_slice());
        assert_eq!(
            outcome(parse_line(&buf, 1, 8)),
            Outcome::Incomplete,
            "a delimiter-free line must wait for more input"
        );
    }

    /// A line whose length equals the cap is accepted.
    #[test]
    fn exact_limit_line_is_found() {
        let buf = BytesMut::from(b"ab\r\n".as_slice());
        assert_eq!(
            outcome(parse_line(&buf, 0, 2)),
            Outcome::Found(b"ab".to_vec(), 4),
            "a line of exactly the cap must be found"
        );
    }

    /// The byte at the first offset beyond the cap is rejected before inspection.
    #[test]
    fn over_limit_line_is_rejected() {
        let buf = BytesMut::from(b"abc\r\n".as_slice());
        assert_eq!(
            outcome(parse_line(&buf, 0, 2)),
            Outcome::Rejected(io::ErrorKind::InvalidData, "line too long".to_owned()),
            "a line longer than the cap must be rejected"
        );
    }

    /// A CR at the end of the buffer waits for its LF.
    #[test]
    fn split_crlf_waits_for_lf() {
        let buf = BytesMut::from(b"ab\r".as_slice());
        assert_eq!(
            outcome(parse_line(&buf, 0, 2)),
            Outcome::Incomplete,
            "a trailing carriage return must wait for its line feed"
        );
    }

    /// A trailing CR beyond the cap is rejected rather than treated as pending.
    #[test]
    fn trailing_cr_beyond_cap_is_rejected() {
        let buf = BytesMut::from(b"abc\r".as_slice());
        assert_eq!(
            outcome(parse_line(&buf, 0, 2)),
            Outcome::Rejected(io::ErrorKind::InvalidData, "line too long".to_owned()),
            "the length bound must apply before the trailing-CR check"
        );
    }

    /// A CR not followed by LF is ordinary line content.
    #[test]
    fn malformed_cr_is_line_content() {
        let buf = BytesMut::from(b"a\rb\r\n".as_slice());
        assert_eq!(
            outcome(parse_line(&buf, 0, 8)),
            Outcome::Found(b"a\rb".to_vec(), 5),
            "a lone carriage return must remain part of the line"
        );
    }

    /// A LF without a preceding CR is ordinary line content.
    #[test]
    fn lone_lf_is_line_content() {
        let buf = BytesMut::from(b"a\nb\r\n".as_slice());
        assert_eq!(
            outcome(parse_line(&buf, 0, 8)),
            Outcome::Found(b"a\nb".to_vec(), 5),
            "a lone line feed must remain part of the line"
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
