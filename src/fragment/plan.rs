//! Checked cursor walk shared by the owned and shared outbound fragment paths.
//!
//! The public [`Fragmenter`](crate::fragment::Fragmenter) path returns owned
//! frame payloads, while the crate-private packet path returns `Bytes` views
//! over one owner. Both must apply identical bounds and index rules, and both
//! must reject an invalid plan before encoding or rebuilding any packet. This
//! module holds that single walk: it turns a payload length and a start cursor
//! into validated headers and byte ranges.

use std::ops::Range;

use super::{FragmentHeader, FragmentIndex, FragmentationError, MessageId};

/// Cursor used while walking a payload into sequential fragment slices.
///
/// Keeping the byte offset and protocol index together prevents a fragment
/// from being labelled with a position that does not match its payload slice.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FragmentCursor {
    /// Byte offset at which the next fragment starts.
    offset: usize,
    /// Protocol index assigned to the next fragment.
    index: FragmentIndex,
}

impl FragmentCursor {
    /// Pair a payload offset with its corresponding fragment index.
    #[must_use]
    pub(crate) const fn new(offset: usize, index: FragmentIndex) -> Self { Self { offset, index } }

    /// Return the byte offset at which the next fragment starts.
    #[must_use]
    pub(crate) const fn offset(&self) -> usize { self.offset }
}

/// One validated fragment: its protocol header and its byte range.
///
/// Ranges are half-open and always satisfy `start <= end <= payload_len` once
/// returned by [`plan_fragments`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedFragment {
    /// Header carrying identity, order, and completion state on the wire.
    header: FragmentHeader,
    /// Start of the fragment slice in the payload.
    start: usize,
    /// Exclusive end of the fragment slice in the payload.
    end: usize,
}

impl PlannedFragment {
    /// Construct a planned fragment from its header and validated range.
    #[must_use]
    const fn new(header: FragmentHeader, start: usize, end: usize) -> Self {
        Self { header, start, end }
    }

    /// Return the fragment header.
    #[must_use]
    pub(crate) const fn header(&self) -> FragmentHeader { self.header }

    /// Return the start offset of the fragment slice.
    #[must_use]
    pub(crate) const fn start(&self) -> usize { self.start }

    /// Return the exclusive end offset of the fragment slice.
    #[must_use]
    pub(crate) const fn end(&self) -> usize { self.end }

    /// Return the fragment's byte range in the payload.
    #[must_use]
    pub(crate) const fn range(&self) -> Range<usize> { self.start..self.end }
}

/// Plan every fragment for a payload of `total` bytes from `cursor`.
///
/// Empty payloads ignore `cursor` and produce one empty final fragment at
/// index zero, matching the existing owned path. Non-empty payloads take
/// `max` bytes per fragment while more remain, with the final fragment
/// carrying the remaining bytes and the last-fragment marker.
///
/// # Errors
///
/// Returns [`FragmentationError::SliceBounds`] when `cursor` starts past the
/// payload, or [`FragmentationError::IndexOverflow`] when another fragment is
/// required after index `u32::MAX`. No partial plan is returned on either
/// error.
pub(crate) fn plan_fragments(
    max: usize,
    message_id: MessageId,
    total: usize,
    mut cursor: FragmentCursor,
) -> Result<Vec<PlannedFragment>, FragmentationError> {
    if total == 0 {
        let header = FragmentHeader::new(message_id, FragmentIndex::zero(), true);
        return Ok(vec![PlannedFragment::new(header, 0, 0)]);
    }
    if cursor.offset > total {
        return Err(FragmentationError::SliceBounds {
            offset: cursor.offset,
            end: cursor.offset,
            total,
        });
    }
    let mut planned = Vec::with_capacity(total.div_ceil(max));
    while cursor.offset < total {
        let end = cursor.offset.saturating_add(max).min(total);
        let is_last = end == total;
        planned.push(PlannedFragment::new(
            FragmentHeader::new(message_id, cursor.index, is_last),
            cursor.offset,
            end,
        ));
        if is_last {
            break;
        }
        cursor.offset = end;
        cursor.index = cursor
            .index
            .checked_increment()
            .ok_or(FragmentationError::IndexOverflow { last: cursor.index })?;
    }
    Ok(planned)
}
