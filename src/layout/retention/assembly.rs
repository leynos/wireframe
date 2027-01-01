//! Grow retained assembly storage while preserving hierarchical accounting.
//! This child of `retention` transfers a `Reservation` only after every
//! ancestor `LayoutBudget` accepts the additional bytes and items.

use std::sync::Arc;

use super::{LayoutBudget, Reservation};
use crate::message_assembler::{
    AssemblyBacking,
    AssemblyBudget,
    AssemblyCharge,
    AssemblyView,
    StorageRefused,
};

impl AssemblyBudget for LayoutBudget {
    fn admit(&self, bytes: usize) -> Result<Box<dyn AssemblyCharge>, StorageRefused> {
        let permit = self.reserve(bytes, 1).map_err(|_| StorageRefused)?;
        Ok(Box::new(MessageCharge(permit)))
    }
}

/// Only assembly permits support resizing. Ordinary reservations stay fixed.
#[derive(Debug)]
struct MessageCharge(Reservation);

impl AssemblyView for MessageCharge {}

impl AssemblyBacking for MessageCharge {
    fn view(&self) -> Result<Box<dyn AssemblyView>, StorageRefused> {
        let permit = self.0.retain_items(1).map_err(|_| StorageRefused)?;
        Ok(Box::new(Self(permit)))
    }
}

impl AssemblyCharge for MessageCharge {
    fn finish(self: Box<Self>) -> (Box<dyn AssemblyBacking>, Box<dyn AssemblyView>) {
        let (bytes, item) = self.0.split();
        (Box::new(Self(bytes)), Box::new(Self(item)))
    }

    fn bytes(&self) -> usize { self.0.bytes }

    /// Transfer the additional charge only after every ancestor has admitted it.
    fn grow_bytes(&mut self, delta: usize) -> Result<(), StorageRefused> {
        let total = self.0.bytes.checked_add(delta).ok_or(StorageRefused)?;
        let budget = LayoutBudget {
            scope: Arc::clone(&self.0.scope),
        };
        let mut extension = budget.reserve(delta, 0).map_err(|_| StorageRefused)?;
        self.0.bytes = total;
        extension.bytes = 0;
        Ok(())
    }

    /// Release bytes after the corresponding allocation has been dropped.
    fn shrink_bytes(&mut self, delta: usize) -> Result<(), StorageRefused> {
        let remaining = self.0.bytes.checked_sub(delta).ok_or(StorageRefused)?;
        self.0.bytes = remaining;
        super::lock(&self.0.scope.ledger).release(self.0.scope.ancestry(), delta, 0);
        Ok(())
    }
}
