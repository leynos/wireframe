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
//! - A trailing carriage return at or below the cap, or a delimiter-free buffer no longer than
//!   `max_len + 1` bytes, is incomplete rather than an error. A trailing carriage return beyond the
//!   cap is rejected.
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

    /// Whether a tail longer than the candidate count exceeds the line cap.
    const fn is_exceeded_by(self, tail_len: usize) -> bool { tail_len > self.candidates }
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
    let Some(position) = memchr::memmem::find(searchable, b"\r\n") else {
        return if window.is_exceeded_by(tail.len()) {
            Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"))
        } else {
            Ok(None)
        };
    };
    let line = tail
        .get(..position)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "line bounds"))?;
    Ok(Some((line, start + position + 2)))
}

#[cfg(test)]
#[path = "line_tests.rs"]
mod tests;
