//! Shared test helper functions for message assembler tests.
//!
//! These factory functions reduce test setup duplication by providing
//! sensible defaults for `FirstFrameHeader` and `ContinuationFrameHeader`
//! construction, plus first-frame submission helpers that pair a header with
//! a matching body.

use std::time::Instant;

use super::{
    AssembledMessage,
    ContinuationFrameHeader,
    EnvelopeRouting,
    FirstFrameHeader,
    FirstFrameInput,
    FrameSequence,
    MessageAssemblyError,
    MessageAssemblyState,
    MessageKey,
};

/// Creates a `FirstFrameHeader` with sensible defaults.
///
/// Uses `metadata_len: 0`, `total_body_len: None`, and the provided
/// `body_len` and `is_last` values.
pub fn first_header(key: u64, body_len: usize, is_last: bool) -> FirstFrameHeader {
    FirstFrameHeader {
        message_key: MessageKey(key),
        metadata_len: 0,
        body_len,
        total_body_len: None,
        is_last,
    }
}

/// Creates a `FirstFrameHeader` with a declared total body length for early validation.
///
/// This is useful for testing early rejection based on declared message size.
pub fn first_header_with_total(key: u64, body_len: usize, total: usize) -> FirstFrameHeader {
    FirstFrameHeader {
        message_key: MessageKey(key),
        metadata_len: 0,
        body_len,
        total_body_len: Some(total),
        is_last: false,
    }
}

/// Creates a `ContinuationFrameHeader` with a sequence number.
pub fn continuation_header(
    key: u64,
    seq: u32,
    body_len: usize,
    is_last: bool,
) -> ContinuationFrameHeader {
    ContinuationFrameHeader {
        message_key: MessageKey(key),
        sequence: Some(FrameSequence(seq)),
        body_len,
        is_last,
    }
}

/// Creates a `ContinuationFrameHeader` without sequence tracking.
///
/// Used for protocols that do not track continuation frame ordering.
pub fn continuation_header_untracked(
    key: u64,
    body_len: usize,
    is_last: bool,
) -> ContinuationFrameHeader {
    ContinuationFrameHeader {
        message_key: MessageKey(key),
        sequence: None,
        body_len,
        is_last,
    }
}

/// Submit a first frame carrying `body` bytes at the wall clock.
///
/// The header matches the body and metadata is empty, so a test that needs a
/// declared total or an explicit clock builds its own input.
pub fn submit_first(
    state: &mut MessageAssemblyState,
    key: u64,
    body: &[u8],
    is_last: bool,
) -> Result<Option<AssembledMessage>, MessageAssemblyError> {
    let header = first_header(key, body.len(), is_last);
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], body)
        .expect("first-frame header lengths match the payload");
    state.accept_first_frame(input)
}

/// Submit a first frame carrying `body` bytes at an explicit clock reading.
pub fn submit_first_at(
    state: &mut MessageAssemblyState,
    key: u64,
    body: &[u8],
    now: Instant,
) -> Result<Option<AssembledMessage>, MessageAssemblyError> {
    let header = first_header(key, body.len(), false);
    let input = FirstFrameInput::new(&header, EnvelopeRouting::default(), vec![], body)
        .expect("first-frame header lengths match the payload");
    state.accept_first_frame_at(input, now)
}
