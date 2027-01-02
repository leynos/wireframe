//! Keep shared byte storage charged for as long as any view remains live.
//! The parent `retention` module uses `LayoutBudget` to admit storage and
//! `Reservation` to track the backing bytes and each retained view.

use std::{ops::Range, sync::Arc};

use bytes::Bytes;

use super::{LayoutBudget, LayoutError, Reservation};

/// Shared bytes whose backing allocation and every live view stay charged.
///
/// Create a value with [`Self::copy_from_slice`]. Views share the one backing
/// charge and each hold one additional item charge. The wrapper intentionally
/// does not implement [`Clone`], since that would create an unmetered owner.
#[derive(Debug)]
pub struct ChargedBytes {
    /// Drop the view before the backing reservation.
    view: Bytes,
    /// Population charge for this view.
    item: Reservation,
    /// Shared owner of the storage reservation.
    backing: Arc<ChargedBacking>,
}

/// Keep the entire allocation charged even for an empty slice.
#[derive(Debug)]
struct ChargedBacking {
    /// Original storage.
    bytes: Bytes,
    /// Held until the original bytes are dropped.
    _charge: Reservation,
}

impl ChargedBytes {
    /// Views must retain permits from the session's own scope.
    pub(in crate::layout) fn belongs_to(&self, budget: &LayoutBudget) -> bool {
        Arc::ptr_eq(&self.item.scope, &budget.scope)
    }

    /// Copy bytes after reserving the backing allocation and first view.
    ///
    /// # Errors
    ///
    /// Returns [`LayoutError::Limit`] before allocating when the byte or item
    /// budget is exhausted.
    pub fn copy_from_slice(budget: &LayoutBudget, source: &[u8]) -> Result<Self, LayoutError> {
        Self::build(budget, source.len(), |output| {
            output.copy_from_slice(source);
            Ok(())
        })
    }

    /// Build final shared storage after one combined byte and item reservation.
    ///
    /// The callback writes into the exact-sized private destination. If it
    /// refuses, both the allocation and its charges are discarded together.
    pub(in crate::layout) fn build(
        budget: &LayoutBudget,
        length: usize,
        fill: impl FnOnce(&mut [u8]) -> Result<(), LayoutError>,
    ) -> Result<Self, LayoutError> {
        let reservation = budget.reserve(length, 1)?;
        let (backing_charge, item_charge) = reservation.split();
        // A fixed slice requests precisely the admitted payload, with no
        // spare growth capacity or previous buffer live during allocation.
        isize::try_from(length).map_err(|_| LayoutError::Limit)?;
        let mut owned = vec![0_u8; length].into_boxed_slice();
        fill(&mut owned)?;
        let bytes = Bytes::from(owned);
        let view = bytes.clone();
        let backing = Arc::new(ChargedBacking {
            bytes,
            _charge: backing_charge,
        });
        Ok(Self {
            view,
            item: item_charge,
            backing,
        })
    }

    /// Retain a checked subrange as another charged item.
    ///
    /// The backing allocation remains charged once while every live view
    /// consumes an item permit.
    ///
    /// # Errors
    ///
    /// Returns [`LayoutError::Malformed`] when `range` is outside this view,
    /// or [`LayoutError::Limit`] when the item budget is exhausted.
    pub fn subrange(&self, range: Range<usize>) -> Result<Self, LayoutError> {
        if self.view.get(range.clone()).is_none() {
            return Err(LayoutError::Malformed);
        }
        self.checked_view(|| Ok(range))
    }

    /// Reserve before checking input completeness. Failure drops the permit.
    pub(in crate::layout) fn checked_view(
        &self,
        bounds: impl FnOnce() -> Result<Range<usize>, LayoutError>,
    ) -> Result<Self, LayoutError> {
        let item = self.item.retain_items(1)?;
        let range = bounds()?;
        if self.view.get(range.clone()).is_none() {
            return Err(LayoutError::Malformed);
        }
        let view = self.view.slice(range);
        Ok(Self {
            view,
            item,
            backing: Arc::clone(&self.backing),
        })
    }

    /// Borrow the bytes in this view without creating another owner.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] { &self.view }

    /// The number of bytes in this view.
    #[must_use]
    pub const fn len(&self) -> usize { self.view.len() }

    /// Whether this view is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.view.is_empty() }

    /// The full backing allocation retained by this view.
    #[must_use]
    pub fn backing_len(&self) -> usize { self.backing.bytes.len() }
}
