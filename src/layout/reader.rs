//! `LayoutReader` decodes peer-defined fields from a bounded input cursor.
//! `LayoutSession` uses it for prefix and exact decoding, while `Reservation`
//! accounts for admitted collections before callers allocate their storage.

use super::{ChargedBytes, LayoutError, LayoutSession, Reservation, fields};
use crate::frame::Endianness;

/// Decode one value using metadata supplied outside the payload.
///
/// Implementations can borrow input for the lifetime of the decoded view.
/// Dispatch that outlives the frame instead needs an owned value.
pub trait Decode<'input, Context>: Sized {
    /// Read one value in declaration order.
    ///
    /// # Errors
    /// Propagate cursor errors and reject contradictory fields.
    fn decode(
        reader: &mut LayoutReader<'input, '_, '_>,
        context: &Context,
    ) -> Result<Self, LayoutError>;
}

/// Successful value and exact prefix length. Advance the outer input only
/// after accepting this report.
#[derive(Debug)]
pub struct Decoded<T> {
    /// Decoded value, potentially borrowing the original input.
    pub value: T,
    /// Number of bits consumed, including any declared padding.
    pub consumed_bits: usize,
}

/// Forward-only cursor. A custom field can inspect only its declared extent
/// when entered through [`Self::nested`].
pub struct LayoutReader<'input, 'op, 'budget> {
    /// Input slice bounded by the current declaration.
    input: &'input [u8],
    /// Optional owner and starting byte within that view.
    backing: Option<(&'input ChargedBytes, usize)>,
    /// Offset from the start of this slice.
    position: usize,
    /// Cumulative effort and storage reservations.
    session: &'op mut LayoutSession<'budget>,
    /// Remaining counted elements in this attempt.
    elements: usize,
    /// Remaining nesting levels along this path.
    depth: usize,
}

impl LayoutSession<'_> {
    /// Decode from an already bounded unit, retaining the tail for the caller.
    ///
    /// # Errors
    /// Short input reports the missing bits. Retry only with more input
    /// and this same session. A refusal is terminal.
    pub fn prefix<'i, T: Decode<'i, C>, C>(
        &mut self,
        input: &'i [u8],
        context: &C,
    ) -> Result<Decoded<T>, LayoutError> {
        self.read_prefix(input, None, context)
    }

    /// Keep ownership information separate from a borrowed input.
    fn read_prefix<'i, T: Decode<'i, C>, C>(
        &mut self,
        input: &'i [u8],
        owner: Option<&'i ChargedBytes>,
        context: &C,
    ) -> Result<Decoded<T>, LayoutError> {
        self.charge(1)?;
        if input.len() > self.limits.input.get() {
            return self.refuse();
        }
        let mut reader = LayoutReader {
            input,
            backing: owner.map(|view| (view, 0)),
            position: 0,
            elements: self.limits.elements.get(),
            depth: self.limits.depth.get(),
            session: self,
        };
        let result = T::decode(&mut reader, context).map(|value| Decoded {
            value,
            consumed_bits: reader.position,
        });
        self.finish(result)
    }

    /// Require exactly one value inside the supplied frame body.
    ///
    /// # Errors
    /// A truncated complete body is malformed. Extra bits are trailing data.
    pub fn exact<'i, T: Decode<'i, C>, C>(
        &mut self,
        input: &'i [u8],
        context: &C,
    ) -> Result<T, LayoutError> {
        Self::complete(self.prefix(input, context), input.len())
    }

    /// Decode from a charged body, allowing retained views to outlive it.
    ///
    /// # Errors
    /// As for [`Self::exact`]. An unrelated budget is a terminal refusal.
    pub fn shared_exact<'i, T: Decode<'i, C>, C>(
        &mut self,
        input: &'i ChargedBytes,
        context: &C,
    ) -> Result<T, LayoutError> {
        if !input.belongs_to(self.budget) {
            return self.refuse();
        }
        Self::complete(
            self.read_prefix(input.as_slice(), Some(input), context),
            input.len(),
        )
    }

    /// A complete frame cannot grow when a field is short.
    fn complete<T>(
        result: Result<Decoded<T>, LayoutError>,
        length: usize,
    ) -> Result<T, LayoutError> {
        let report = result.map_err(LayoutError::complete)?;
        if Some(report.consumed_bits) != length.checked_mul(8) {
            return Err(LayoutError::Trailing);
        }
        Ok(report.value)
    }
}

impl<'i> LayoutReader<'i, '_, '_> {
    /// Translate the cursor to a byte offset within the supplied view.
    const fn current_backing(&mut self) -> Result<Option<(&'i ChargedBytes, usize)>, LayoutError> {
        let Some((owner, base)) = self.backing else {
            return Ok(None);
        };
        let Some(start) = base.checked_add(self.position >> 3) else {
            return self.session.refuse();
        };
        Ok(Some((owner, start)))
    }

    /// Attach a static field name and starting bit to a failed operation.
    ///
    /// # Errors
    /// Propagate the operation's category and preserve deeper field locations.
    pub fn field<T>(
        &mut self,
        name: &'static str,
        operation: impl FnOnce(&mut Self) -> Result<T, LayoutError>,
    ) -> Result<T, LayoutError> {
        let start = self.position;
        operation(self).map_err(|error| error.at(name, start))
    }

    /// Consume a byte-aligned range and reserve one retained view.
    ///
    /// # Errors
    /// Borrowed input is unsupported. Bounds and item limits are checked
    /// before returning a view into the original backing allocation.
    pub fn shared(&mut self, length: usize) -> Result<ChargedBytes, LayoutError> {
        let (owner, start) = self.current_backing()?.ok_or(LayoutError::Unsupported)?;
        let view = owner.checked_view(|| {
            self.counted_bytes(length)?;
            let end = start.checked_add(length).ok_or(LayoutError::Limit)?;
            Ok(start..end)
        });
        self.session.finish(view)
    }

    /// Check the end before advancing. Overflow is a terminal sizing error.
    const fn end(&mut self, bits: usize) -> Result<usize, LayoutError> {
        let Some(end) = self.position.checked_add(bits) else {
            return self.session.refuse();
        };
        let Some(available) = self.input.len().checked_mul(8) else {
            return self.session.refuse();
        };
        if end > available {
            return Err(LayoutError::Incomplete {
                bits: end - available,
            });
        }
        Ok(end)
    }

    /// Read one to 64 bits, most significant bit first.
    ///
    /// # Errors
    /// Reject invalid widths, missing input and excessive work.
    pub fn bits(&mut self, width: u8) -> Result<u64, LayoutError> {
        let length = usize::from(width);
        self.session.charge(length)?;
        let end = self.end(length)?;
        let value = fields::read_bits(self.input, self.position, width)?;
        self.position = end;
        Ok(value)
    }

    /// Require zero bits up to the next byte boundary.
    ///
    /// # Errors
    /// Reject non-zero padding, missing input or exhausted work.
    pub fn padding(&mut self) -> Result<(), LayoutError> {
        let width = super::padding_width(self.position);
        if width != 0 && self.bits(width)? != 0 {
            return Err(LayoutError::Malformed);
        }
        Ok(())
    }

    /// Inspect a byte-aligned field without allocating.
    ///
    /// # Errors
    /// Reject unaligned, oversized or incomplete ranges.
    pub fn take(&mut self, length: usize) -> Result<&'i [u8], LayoutError> {
        if !self.position.is_multiple_of(8) {
            return Err(LayoutError::Malformed);
        }
        let bits = self.session.byte_width(length)?;
        self.session.charge(bits)?;
        let end = self.end(bits)?;
        let view = self
            .input
            .get((self.position >> 3)..(end >> 3))
            .ok_or(LayoutError::Malformed)?;
        self.position = end;
        Ok(view)
    }

    /// Decode a byte-aligned unsigned integer of one to eight bytes.
    ///
    /// # Errors
    /// Reject unsupported widths or a failed range check.
    pub fn integer(&mut self, bytes: u8, order: Endianness) -> Result<u64, LayoutError> {
        let start = self.position;
        fields::read_integer(self.take(usize::from(bytes))?, order)
            .map_err(|error| error.shifted(start))
    }

    /// Admit a fixed-stride collection before allocating its representation.
    /// Keep the returned permit with the allocation for its entire lifetime.
    /// Audited decoders must check the reported capacity before populating
    /// storage. For a vector, multiply its capacity by the element size with
    /// checked arithmetic and reject overflow or excess over the permit's
    /// byte count. Reserve any growth before allocating a replacement and
    /// keep the old storage charged until it is dropped.
    ///
    /// # Errors
    /// Reject over-budget counts and overflow before checking completeness.
    /// Release provisional charges immediately if the field is incomplete.
    pub fn collection(
        &mut self,
        count: usize,
        stride_bits: usize,
        storage_per_item: usize,
    ) -> Result<Reservation, LayoutError> {
        let layout = super::collection::Collection {
            count,
            stride_bits,
            storage_per_item,
        };
        let admission = layout.admit(self.elements, LayoutError::Limit, |capacity| {
            self.session.charge(count)?;
            self.session.budget.reserve(capacity, count)
        });
        let (left, length, reservation) = self.session.finish(admission)?;
        self.end(length)?;
        self.elements = left;
        Ok(reservation)
    }

    /// Borrowed ranges charge work but retain no per-element storage.
    fn admit_elements(&mut self, count: usize, stride_bits: usize) -> Result<(), LayoutError> {
        let layout = super::collection::Collection {
            count,
            stride_bits,
            storage_per_item: 0,
        };
        let admission = layout.admit(self.elements, LayoutError::Limit, |_| {
            self.session.charge(count)
        });
        let (left, length, ()) = self.session.finish(admission)?;
        self.end(length)?;
        self.elements = left;
        Ok(())
    }

    /// Borrow a counted string without allocating an item per byte.
    ///
    /// # Errors
    /// Reject excessive counts, unaligned cursors and incomplete ranges.
    pub fn counted_bytes(&mut self, length: usize) -> Result<&'i [u8], LayoutError> {
        self.admit_elements(length, 8)?;
        self.take(length)
    }

    /// Borrow big-endian words from a byte count, as in `reader.big_words(4)?`.
    ///
    /// # Errors
    /// Reject odd lengths and enforce the word budget before checking input.
    pub fn big_words(&mut self, length: usize) -> Result<super::BigEndianWords<'i>, LayoutError> {
        if !length.is_multiple_of(2) {
            return Err(LayoutError::Malformed);
        }
        self.counted_words(length >> 1)
    }

    /// Borrow a word count, as in `reader.counted_words(2)?` for four bytes.
    ///
    /// # Errors
    /// Overflow and exhausted budgets are terminal even for a short input.
    pub fn counted_words(
        &mut self,
        count: usize,
    ) -> Result<super::BigEndianWords<'i>, LayoutError> {
        self.admit_elements(count, 16)?;
        let Some(length) = count.checked_mul(2) else {
            return self.session.refuse();
        };
        let (pairs, _) = self.take(length)?.as_chunks::<2>();
        Ok(super::BigEndianWords::new(pairs))
    }

    /// Decode a byte-aligned child inside an exact declared subrange.
    ///
    /// # Errors
    /// Exhausting depth or work is terminal. A complete child cannot request
    /// bytes from a subsequent field.
    pub fn nested<T: Decode<'i, C>, C>(
        &mut self,
        length: usize,
        context: &C,
    ) -> Result<T, LayoutError> {
        let Some(depth) = self.depth.checked_sub(1) else {
            return self.session.refuse();
        };
        let start = self.position;
        let backing = self.current_backing()?;
        let input = self.take(length)?;
        let mut child = LayoutReader {
            backing,
            input,
            position: 0,
            session: self.session,
            elements: self.elements,
            depth,
        };
        let result = T::decode(&mut child, context);
        self.elements = child.elements;
        let consumed = child.position;
        let value = self
            .session
            .finish(result)
            .map_err(|error| error.complete().shifted(start))?;
        if Some(consumed) != length.checked_mul(8) {
            return Err(LayoutError::Trailing);
        }
        Ok(value)
    }
}
