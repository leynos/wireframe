//! `LayoutWriter` encodes peer-defined fields through a checked bit cursor.
//! `LayoutSession` uses it for measurement and emission, so `Encode`
//! implementations share bounds and work limits without a staging vector.

use super::{ChargedBytes, LayoutError, LayoutSession, fields};
use crate::frame::Endianness;

/// Encode a value using the peer's context. Implementations must be
/// deterministic because measurement and emission use the same method.
pub trait Encode<Context> {
    /// Append the layout in wire order, including any required padding.
    ///
    /// # Errors
    /// Return a layout error if the value cannot be represented.
    fn encode(
        &self,
        writer: &mut LayoutWriter<'_, '_>,
        context: &Context,
    ) -> Result<(), LayoutError>;
}

/// Checked sequential writer. Measurement exposes the same interface as
/// emission so extensions cannot switch to an unbounded allocation path.
pub struct LayoutWriter<'op, 'budget> {
    /// Absent during the sizing pass.
    output: Option<&'op mut [u8]>,
    /// Current bit offset.
    position: usize,
    /// Maximum extent in bits for this field or unit.
    ceiling: usize,
    /// A child extent mismatch is an invalid layout even during measurement.
    declared_extent: bool,
    /// Shared work and storage controls.
    session: &'op mut LayoutSession<'budget>,
    /// Nesting allowance for this path.
    depth: usize,
    /// Number of collection elements still allowed.
    elements: usize,
}

impl LayoutSession<'_> {
    /// Measure an aligned unit before reserving its final output bytes.
    ///
    /// # Errors
    /// Reject layouts exceeding policy or missing their final padding.
    pub fn measure<T: Encode<C>, C>(
        &mut self,
        value: &T,
        context: &C,
    ) -> Result<usize, LayoutError> {
        let bits = self.write_pass(value, context, None)?;
        if !bits.is_multiple_of(8) {
            return Err(LayoutError::Output);
        }
        Ok(bits >> 3)
    }

    /// Measure, reserve and write directly into the final shared allocation.
    /// The backing charge follows the returned handle and its subranges.
    ///
    /// # Errors
    /// Refuse exhausted capacity before allocation. On emission failure the
    /// private destination and both reservations are dropped.
    pub fn encode<T: Encode<C>, C>(
        &mut self,
        value: &T,
        context: &C,
    ) -> Result<ChargedBytes, LayoutError> {
        let size = self.measure(value, context)?;
        let result = ChargedBytes::build(self.budget, size, |output| {
            self.encode_into(value, context, output)
        });
        self.finish(result)
    }

    /// Emit directly into a private destination of the measured length.
    /// The caller owns its reservation and must discard output on error.
    ///
    /// # Errors
    /// Reject excess capacity, short writes and oversized output.
    pub fn encode_into<T: Encode<C>, C>(
        &mut self,
        value: &T,
        context: &C,
        output: &mut [u8],
    ) -> Result<(), LayoutError> {
        if output.len() > self.limits.output.get() {
            return self.refuse();
        }
        self.write_pass(value, context, Some(output)).map(|_| ())
    }

    /// Bound both measurement and emitting passes by the same policy.
    fn write_pass<T: Encode<C>, C>(
        &mut self,
        value: &T,
        context: &C,
        output: Option<&mut [u8]>,
    ) -> Result<usize, LayoutError> {
        self.charge(1)?;
        let capacity = output
            .as_deref()
            .map_or_else(|| self.limits.output.get(), <[u8]>::len);
        let ceiling = self.byte_width(capacity)?;
        let mut writer = LayoutWriter {
            output,
            ceiling,
            declared_extent: false,
            position: 0,
            depth: self.limits.depth.get(),
            elements: self.limits.elements.get(),
            session: self,
        };
        let result = value.encode(&mut writer, context).map(|()| writer.position);
        let emitting = writer.output.is_some();
        let written = self.finish(result)?;
        if emitting && written != ceiling {
            return Err(LayoutError::Output);
        }
        Ok(written)
    }
}

impl LayoutWriter<'_, '_> {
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

    /// Admit the next field before the first destination access.
    fn end(&mut self, length: usize) -> Result<usize, LayoutError> {
        self.session.charge(length)?;
        let Some(end) = self.position.checked_add(length) else {
            return self.refuse_extent();
        };
        if end > self.ceiling {
            return self.refuse_extent();
        }
        Ok(end)
    }

    /// Preserve policy exhaustion at the unit boundary and report child
    /// extent mismatches as invalid output in both passes.
    const fn refuse_extent(&mut self) -> Result<usize, LayoutError> {
        if self.output.is_some() || self.declared_extent {
            Err(LayoutError::Output)
        } else {
            self.session.refuse()
        }
    }

    /// Check representability during measurement as well as emission.
    fn check_width(width: u8, value: u64) -> Result<(), LayoutError> {
        if !(1..=64).contains(&width) || value.checked_shr(u32::from(width)).unwrap_or(0) != 0 {
            return Err(LayoutError::Output);
        }
        Ok(())
    }

    /// Write one to 64 bits, most significant bit first.
    ///
    /// # Errors
    /// Reject values wider than the field and exhaustion of output or work.
    pub fn bits(&mut self, width: u8, value: u64) -> Result<(), LayoutError> {
        Self::check_width(width, value)?;
        let end = self.end(usize::from(width))?;
        if let Some(output) = self.output.as_deref_mut() {
            fields::write_bits(output, self.position, width, value)?;
        }
        self.position = end;
        Ok(())
    }

    /// Fill the remaining bits of the current byte with zeroes.
    ///
    /// # Errors
    /// Reject exhaustion of output or work.
    pub fn padding(&mut self) -> Result<(), LayoutError> {
        let width = super::padding_width(self.position);
        if width != 0 {
            self.bits(width, 0)?;
        }
        Ok(())
    }

    /// Emit a byte-aligned unsigned integer.
    ///
    /// # Errors
    /// Reject invalid widths, overflow, unaligned writes or insufficient space.
    pub fn integer(&mut self, bytes: u8, order: Endianness, value: u64) -> Result<(), LayoutError> {
        Self::check_width(bytes.checked_mul(8).ok_or(LayoutError::Output)?, value)?;
        self.aligned(usize::from(bytes), |field| {
            fields::write_integer(field, order, value)
        })
    }

    /// Append an aligned byte field.
    ///
    /// # Errors
    /// Reject misalignment or a field beyond the permitted output.
    pub fn bytes(&mut self, input: &[u8]) -> Result<(), LayoutError> {
        self.aligned(input.len(), |field| {
            field.copy_from_slice(input);
            Ok(())
        })
    }

    /// Expose exactly the admitted bytes to the private primitive.
    fn aligned(
        &mut self,
        bytes: usize,
        emit: impl FnOnce(&mut [u8]) -> Result<(), LayoutError>,
    ) -> Result<(), LayoutError> {
        if !self.position.is_multiple_of(8) {
            return Err(LayoutError::Output);
        }
        let length = self.session.byte_width(bytes)?;
        let end = self.end(length)?;
        if let Some(output) = self.output.as_deref_mut() {
            let field = output
                .get_mut((self.position >> 3)..(end >> 3))
                .ok_or(LayoutError::Output)?;
            emit(field).map_err(|error| error.shifted(self.position))?;
        }
        self.position = end;
        Ok(())
    }

    /// Debit collection cardinality before walking elements, even empty ones.
    ///
    /// # Errors
    /// Refuse counts exceeding the remaining cardinality or work allowance.
    pub fn collection(&mut self, count: usize) -> Result<(), LayoutError> {
        let Some(remaining) = self.elements.checked_sub(count) else {
            return self.session.refuse();
        };
        self.session.charge(count)?;
        self.elements = remaining;
        Ok(())
    }

    /// Encode a child within a declared length and the remaining depth.
    ///
    /// # Errors
    /// Reject a mismatched child size, misalignment or exhausted depth.
    pub fn nested<T: Encode<C>, C>(
        &mut self,
        bytes: usize,
        value: &T,
        context: &C,
    ) -> Result<(), LayoutError> {
        let Some(depth) = self.depth.checked_sub(1) else {
            return self.session.refuse();
        };
        if !self.position.is_multiple_of(8) {
            return Err(LayoutError::Output);
        }
        let length = self.session.byte_width(bytes)?;
        let end = self.end(length)?;
        let output = self
            .output
            .as_deref_mut()
            .map(|dest| {
                dest.get_mut((self.position >> 3)..(end >> 3))
                    .ok_or(LayoutError::Output)
            })
            .transpose()?;
        let mut child = LayoutWriter {
            output,
            position: 0,
            ceiling: length,
            declared_extent: true,
            session: self.session,
            depth,
            elements: self.elements,
        };
        let result = value.encode(&mut child, context);
        self.elements = child.elements;
        let written = child.position;
        self.session
            .finish(result)
            .map_err(|error| error.shifted(self.position))?;
        if written != length {
            return Err(LayoutError::Output);
        }
        self.position = end;
        Ok(())
    }
}
