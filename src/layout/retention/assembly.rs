//! Extend a retained assembly without keeping one guard per fragment.

use std::sync::Arc;

use super::{LayoutBudget, LayoutError, Reservation};

impl Reservation {
    /// Transfer the additional charge only after every ancestor has admitted it.
    pub(crate) fn grow_bytes(&mut self, delta: usize) -> Result<(), LayoutError> {
        let total = self.bytes.checked_add(delta).ok_or(LayoutError::Limit)?;
        let budget = LayoutBudget {
            scope: Arc::clone(&self.scope),
        };
        let mut extension = budget.reserve(delta, 0)?;
        self.bytes = total;
        extension.bytes = 0;
        Ok(())
    }
}
