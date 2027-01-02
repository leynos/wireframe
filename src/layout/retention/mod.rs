//! Manage hierarchical byte and item limits for layout storage.
//! `LayoutBudget` admits reservations, while sibling modules account for
//! assembly growth and charged shared views held by layout operations.

use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    sync::{Arc, Mutex, MutexGuard},
};

use super::LayoutError;
use crate::retained_bytes::RetainedBytes;

mod assembly;
mod shared;
pub use shared::ChargedBytes;

/// A finite shared byte and item budget for nested layout work.
///
/// A root budget represents a host. Call [`Self::child`] for connection, key,
/// or stage limits. Omitting a key scope is appropriate for protocols without
/// a bounded logical key population.
///
/// ```
/// use std::num::NonZeroUsize;
///
/// use wireframe::layout::{LayoutBudget, LayoutError};
///
/// let result = (|| {
///     let host = LayoutBudget::new(
///         NonZeroUsize::new(64).expect("positive"),
///         NonZeroUsize::new(8).expect("positive"),
///     );
///     let connection = host.child(
///         NonZeroUsize::new(32).expect("positive"),
///         NonZeroUsize::new(4).expect("positive"),
///     )?;
///     let _temporary = connection.reserve(12, 1)?;
///     Ok::<_, LayoutError>(())
/// })();
/// assert!(result.is_ok());
/// ```
#[derive(Clone, Debug)]
pub struct LayoutBudget {
    /// Scope shared by all clones of this budget.
    scope: Arc<Scope>,
}

/// A guard retains its ancestry even after the connection closes.
#[derive(Debug)]
struct Scope {
    /// Stable index for the lifetime of the ledger.
    id: usize,
    /// Host, generation, optional key and stage form at most four scopes.
    depth: u8,
    /// Largest permitted child allocation.
    byte_limit: NonZeroUsize,
    /// Largest permitted child population.
    item_limit: NonZeroUsize,
    /// One lock makes acquisition atomic across all ancestors.
    ledger: Arc<Mutex<Ledger>>,
    /// Keep one item reserved in every ancestor for this scope's lifetime.
    parent_charge: Option<Reservation>,
}

impl Scope {
    /// Walk borrowed ancestors without allocating or taking another lock.
    fn ancestry(&self) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(self), |scope| {
            scope
                .parent_charge
                .as_ref()
                .map(|guard| guard.scope.as_ref())
        })
        .map(|scope| scope.id)
    }
}

/// Storage and item counts are independent, including for empty views.
#[derive(Debug)]
struct ScopeUsage {
    /// Full backing capacity held in this scope.
    bytes: RetainedBytes,
    /// Outstanding handles in this scope.
    items: RetainedBytes,
}

impl ScopeUsage {
    /// Use the same fixed-capacity counters as reassembly.
    fn new(byte_limit: NonZeroUsize, item_limit: NonZeroUsize) -> Self {
        Self {
            bytes: RetainedBytes::new(Some(byte_limit)),
            items: RetainedBytes::new(Some(item_limit)),
        }
    }

    /// Roll back the first dimension if the second cannot be acquired.
    fn acquire(&mut self, bytes: usize, items: usize) -> Result<(), LayoutError> {
        self.bytes
            .try_reserve(bytes)
            .map_err(|_| LayoutError::Limit)?;
        if self.items.try_reserve(items).is_err() {
            Self::release_charge(&mut self.bytes, bytes);
            return Err(LayoutError::Limit);
        }
        Ok(())
    }

    /// A failed release indicates a ledger invariant violation. Leave the
    /// counter unchanged and report the failure even during cancellation.
    fn release_charge(counter: &mut RetainedBytes, amount: usize) {
        if let Err(error) = counter.release(amount) {
            tracing::error!(?error, amount, "layout reservation release failed");
        }
    }

    /// Release only amounts previously acquired by the same guard.
    fn release(&mut self, bytes: usize, items: usize) {
        Self::release_charge(&mut self.bytes, bytes);
        Self::release_charge(&mut self.items, items);
    }
}

/// Single critical section for all live descendants of one host.
#[derive(Debug)]
struct Ledger {
    /// Never reuse an identifier during the host lifetime.
    next_scope_id: usize,
    /// A scope is removed when its last guard and child are gone.
    scopes: BTreeMap<usize, ScopeUsage>,
}

impl Ledger {
    /// Undo a partially acquired path, or release a complete one.
    fn release(&mut self, path: impl Iterator<Item = usize>, bytes: usize, items: usize) {
        for id in path {
            if let Some(usage) = self.scopes.get_mut(&id) {
                usage.release(bytes, items);
            }
        }
    }
}

/// Recover the counters on drop even if a different task panicked.
fn lock(ledger: &Mutex<Ledger>) -> MutexGuard<'_, Ledger> {
    ledger
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl LayoutBudget {
    /// Create a host-level budget with finite byte and retained-item limits.
    #[must_use]
    pub fn new(bytes: NonZeroUsize, items: NonZeroUsize) -> Self {
        let mut scopes = BTreeMap::new();
        scopes.insert(0, ScopeUsage::new(bytes, items));
        let ledger = Arc::new(Mutex::new(Ledger {
            next_scope_id: 1,
            scopes,
        }));
        Self {
            scope: Arc::new(Scope {
                id: 0,
                depth: 1,
                byte_limit: bytes,
                item_limit: items,
                ledger,
                parent_charge: None,
            }),
        }
    }

    /// Add a nested budget that cannot exceed either parent limit.
    ///
    /// Each operation reserves against this scope and every ancestor while
    /// holding one ledger lock. A child therefore cannot over-admit the host
    /// even when other connections reserve concurrently.
    ///
    /// A live child also consumes one item in this scope and every ancestor.
    /// The charge remains held while the child or any reservation made through
    /// it is alive.
    ///
    /// # Errors
    ///
    /// Returns [`LayoutError::Limit`] when either requested child limit is
    /// greater than the parent limit, a fifth scope would be required, or an
    /// ancestor cannot admit the child-scope item.
    pub fn child(&self, bytes: NonZeroUsize, items: NonZeroUsize) -> Result<Self, LayoutError> {
        if self.scope.depth >= 4 {
            return Err(LayoutError::Limit);
        }
        if bytes > self.scope.byte_limit || items > self.scope.item_limit {
            return Err(LayoutError::Limit);
        }

        // Charge the parent path before allocating the child's ledger entry.
        // The guard rolls the charge back if any later checked step fails.
        let parent_charge = self.reserve(0, 1)?;
        let mut ledger = lock(&self.scope.ledger);
        let id = ledger.next_scope_id;
        ledger.next_scope_id = id.checked_add(1).ok_or(LayoutError::Limit)?;
        ledger.scopes.insert(id, ScopeUsage::new(bytes, items));
        drop(ledger);

        Ok(Self {
            scope: Arc::new(Scope {
                id,
                depth: self.scope.depth + 1,
                byte_limit: bytes,
                item_limit: items,
                ledger: Arc::clone(&self.scope.ledger),
                parent_charge: Some(parent_charge),
            }),
        })
    }

    /// Reserve retained bytes and items at this scope and every ancestor.
    ///
    /// Keep the returned guard for as long as an allocation or retained item
    /// remains owned. Dropping it releases all charges, including cancellation
    /// paths.
    ///
    /// # Errors
    ///
    /// Returns [`LayoutError::Limit`] if any applicable scope cannot admit the
    /// complete request. A refusal changes no counters.
    pub fn reserve(&self, bytes: usize, items: usize) -> Result<Reservation, LayoutError> {
        let mut ledger = lock(&self.scope.ledger);
        for (index, id) in self.scope.ancestry().enumerate() {
            let result = ledger
                .scopes
                .get_mut(&id)
                .ok_or(LayoutError::Limit)
                .and_then(|usage| usage.acquire(bytes, items));
            if let Err(error) = result {
                ledger.release(self.scope.ancestry().take(index), bytes, items);
                return Err(error);
            }
        }
        Ok(Reservation {
            scope: Arc::clone(&self.scope),
            bytes,
            items,
        })
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let mut ledger = lock(&self.ledger);
        ledger.scopes.remove(&self.id);
    }
}

/// A guard that releases its complete hierarchical reservation on drop.
#[must_use = "dropping the reservation releases its budget charges"]
#[derive(Debug)]
pub struct Reservation {
    /// Keep ancestors alive while their counters are charged.
    scope: Arc<Scope>,
    /// Bytes to release.
    bytes: usize,
    /// Population to release.
    items: usize,
}

impl Reservation {
    /// The number of bytes held by this reservation.
    #[must_use]
    pub const fn bytes(&self) -> usize { self.bytes }

    /// The number of retained items held by this reservation.
    #[must_use]
    pub const fn items(&self) -> usize { self.items }

    /// Separate allocation lifetime from the first view without reacquiring.
    fn split(mut self) -> (Self, Self) {
        let items = Self {
            scope: Arc::clone(&self.scope),
            bytes: 0,
            items: std::mem::take(&mut self.items),
        };
        (self, items)
    }

    /// Reserve only the additional handle when sharing storage.
    fn retain_items(&self, items: usize) -> Result<Self, LayoutError> {
        LayoutBudget {
            scope: Arc::clone(&self.scope),
        }
        .reserve(0, items)
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        lock(&self.scope.ledger).release(self.scope.ancestry(), self.bytes, self.items);
    }
}

#[cfg(test)]
mod tests;
