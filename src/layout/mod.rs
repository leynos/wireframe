//! Bounded, forward-only operations on peer-defined binary layouts.
//!
//! The frame codec supplies the input range. The adapter supplies the typed
//! context and retains the reply key. Only the private integer adapter sees
//! the backend's traits. A decode attempt consumes work even when it fails.

mod choice;
mod collection;
mod declaration;
mod diagnostic;
mod fields;
mod reader;
mod retention;
#[cfg(test)]
mod tests;
mod words;
mod writer;

use std::num::NonZeroUsize;

pub use diagnostic::LayoutDiagnostic;
pub use reader::{Decode, Decoded, LayoutReader};
pub use retention::{ChargedBytes, LayoutBudget, Reservation};
pub use words::BigEndianWords;
pub use writer::{Encode, LayoutWriter};

/// How a layout operation failed. Callers match categories, never backend types.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LayoutError {
    /// A prefix needs at least this many additional bits.
    #[error("incomplete prefix, need {bits} more bits")]
    Incomplete {
        /// Minimum additional input at the point of failure.
        bits: usize,
    },
    /// A complete unit contradicts its layout.
    #[error("malformed layout")]
    Malformed,
    /// The peer selected a variant outside this layout.
    #[error("unsupported layout")]
    Unsupported,
    /// Exact decoding left part of the unit unused.
    #[error("trailing data")]
    Trailing,
    /// Terminal failure. Do not retry with another decoder.
    #[error("layout resource limit exceeded")]
    Limit,
    /// The measured length and the encoded value disagree.
    #[error("invalid layout output")]
    Output,
    /// Field context around a Wireframe category, available via [`Self::category`].
    #[error(transparent)]
    Located(Box<LayoutDiagnostic>),
}

/// Finite limits for one unit. Aggregates use [`LayoutBudget`].
#[derive(Clone, Copy, Debug)]
pub struct LayoutLimits {
    /// Maximum inbound unit in bytes.
    pub input: NonZeroUsize,
    /// Maximum outbound unit in bytes.
    pub output: NonZeroUsize,
    /// Maximum total number of counted elements, including empty elements.
    pub elements: NonZeroUsize,
    /// Maximum simultaneous nested field scopes.
    pub depth: NonZeroUsize,
    /// Total work across attempts, in primitive bits and admission steps.
    pub work: NonZeroUsize,
}

/// Per-unit admission state. Reuse this object on an incomplete prefix to
/// preserve the work already spent. A limit refusal poisons the unit.
#[derive(Debug)]
pub struct LayoutSession<'a> {
    /// Immutable policy selected by the adapter.
    limits: LayoutLimits,
    /// Shared reservation scope for allocations and retained views.
    budget: &'a LayoutBudget,
    /// Remaining cumulative effort for the unit.
    remaining: usize,
    /// Sticky refusal prevents recovery through a second decoder.
    refused: bool,
}

impl<'a> LayoutSession<'a> {
    /// Begin a unit against an existing reservation scope.
    #[must_use]
    pub const fn new(limits: LayoutLimits, budget: &'a LayoutBudget) -> Self {
        Self {
            limits,
            budget,
            remaining: limits.work.get(),
            refused: false,
        }
    }

    /// Charge prior to touching any input or output. Empty operations still
    /// consume one step, bounding repeated zero-sized fields.
    fn charge(&mut self, amount: usize) -> Result<(), LayoutError> {
        if self.refused {
            return Err(LayoutError::Limit);
        }
        let Some(left) = self.remaining.checked_sub(amount.max(1)) else {
            return self.refuse();
        };
        self.remaining = left;
        Ok(())
    }

    /// Latch a terminal limit before returning control to a custom field.
    const fn refuse<T>(&mut self) -> Result<T, LayoutError> {
        self.refused = true;
        Err(LayoutError::Limit)
    }

    /// Propagate a refusal even if a custom extension caught the error.
    fn finish<T>(&mut self, result: Result<T, LayoutError>) -> Result<T, LayoutError> {
        if matches!(&result, Err(error) if matches!(error.category(), LayoutError::Limit)) {
            self.refused = true;
            return result;
        }
        if self.refused {
            return self.refuse();
        }
        result
    }
}

/// Number of zero bits needed to reach byte alignment.
fn padding_width(position: usize) -> u8 {
    u8::try_from(position.wrapping_neg() & 7).unwrap_or_default()
}

impl LayoutSession<'_> {
    /// Convert a byte extent without allowing wraparound.
    fn byte_width(&mut self, length: usize) -> Result<usize, LayoutError> {
        length.checked_mul(8).map_or_else(|| self.refuse(), Ok)
    }
}
