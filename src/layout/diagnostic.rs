//! Define stable layout diagnostics independently of private field adapters.
//! `LayoutError` uses these values to report field paths and bit offsets while
//! keeping `LayoutReader` and `LayoutWriter` callers independent of Deku.

use super::LayoutError;

/// Diagnostic context for the innermost four fields of a failed operation.
#[derive(Debug, thiserror::Error)]
#[error("{category} at bit {bit_offset}")]
pub struct LayoutDiagnostic {
    /// Always a plain category, even if several fields add context.
    category: LayoutError,
    /// Innermost name first so outer declarations cannot erase it.
    names: [Option<&'static str>; 4],
    /// Offset in the complete body, including enclosing subranges.
    bit_offset: usize,
    /// Private backend diagnostics are for logging only.
    #[source]
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl LayoutDiagnostic {
    /// Iterate from the outermost retained field to the failing field.
    pub fn path(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.names.iter().rev().flatten().copied()
    }

    /// The failing field's start relative to the body, in bits.
    #[must_use]
    pub const fn bit_offset(&self) -> usize { self.bit_offset }
}

impl LayoutError {
    /// Match this category for protocol decisions, including retry policy.
    #[must_use]
    pub const fn category(&self) -> &Self {
        match self {
            Self::Located(detail) => &detail.category,
            other => other,
        }
    }

    /// Inspect field names and location without downcasting the source.
    #[must_use]
    pub const fn diagnostic(&self) -> Option<&LayoutDiagnostic> {
        match self {
            Self::Located(detail) => Some(detail),
            _ => None,
        }
    }

    /// Preserve the underlying category when adding a name at each level.
    pub(super) fn at(self, name: &'static str, bit_offset: usize) -> Self {
        let mut detail = match self {
            Self::Located(detail) => detail,
            category => Box::new(LayoutDiagnostic {
                category,
                names: [None; 4],
                bit_offset,
                source: None,
            }),
        };
        if let Some(slot) = detail.names.iter_mut().find(|entry| entry.is_none()) {
            *slot = Some(name);
        }
        Self::Located(detail)
    }

    /// Nested cursors start at zero within a checked subrange.
    pub(super) fn shifted(mut self, start: usize) -> Self {
        if let Self::Located(detail) = &mut self {
            let Some(offset) = detail.bit_offset.checked_add(start) else {
                return Self::Limit;
            };
            detail.bit_offset = offset;
        }
        self
    }

    /// Preserve context when the enclosing frame rules out a retry.
    pub(super) fn complete(mut self) -> Self {
        let category = match &mut self {
            Self::Located(detail) => &mut detail.category,
            plain => plain,
        };
        if matches!(category, Self::Incomplete { .. }) {
            *category = Self::Malformed;
        }
        self
    }

    /// A backend short read inside a preflighted integer contradicts its width.
    pub(super) fn read_failure(error: deku::DekuError) -> Self {
        let category = if matches!(error, deku::DekuError::IdVariantNotFound) {
            Self::Unsupported
        } else {
            Self::Malformed
        };
        category.backend(error)
    }

    /// Private output failures invalidate the entire destination.
    pub(super) fn write_failure(error: deku::DekuError) -> Self { Self::Output.backend(error) }

    /// Carry the original source through the standard error chain.
    fn backend(self, error: deku::DekuError) -> Self {
        Self::Located(Box::new(LayoutDiagnostic {
            category: self,
            names: [Some("integer"), None, None, None],
            bit_offset: 0,
            source: Some(Box::new(error)),
        }))
    }
}
