//! Validate collection extents before the layout reader requests storage.
//! `LayoutReader` uses this helper to check element counts and byte capacity
//! before `LayoutBudget` can issue a `Reservation`.

/// Peer-supplied count and the two independent per-element widths.
pub(crate) struct Collection {
    /// Number of elements declared on the wire.
    pub(crate) count: usize,
    /// Number of input bits per element.
    pub(crate) stride_bits: usize,
    /// Number of retained bytes per element.
    pub(crate) storage_per_item: usize,
}

impl Collection {
    /// Return the remaining element allowance, wire length and admitted permit.
    ///
    /// The callback owns work and ledger policy. It is never invoked when
    /// either multiplication overflows or the count exceeds the allowance.
    pub(crate) fn admit<T, E>(
        self,
        elements: usize,
        limit: E,
        reserve: impl FnOnce(usize) -> Result<T, E>,
    ) -> Result<(usize, usize, T), E> {
        let Some(left) = elements.checked_sub(self.count) else {
            return Err(limit);
        };
        let Some(bits) = self.count.checked_mul(self.stride_bits) else {
            return Err(limit);
        };
        let Some(bytes) = self.count.checked_mul(self.storage_per_item) else {
            return Err(limit);
        };
        Ok((left, bits, reserve(bytes)?))
    }
}

/// Check the production admission path against wider arithmetic. A bounded
/// count keeps the proof small while arbitrary widths can still overflow.
#[cfg(kani)]
#[kani::proof]
fn collection_admission() {
    let count = usize::from(kani::any::<u8>());
    let elements = usize::from(kani::any::<u8>());
    let stride_bits: usize = kani::any();
    let storage_per_item: usize = kani::any();
    let capacity: usize = kani::any();
    let bits = (count as u128) * (stride_bits as u128);
    let bytes = (count as u128) * (storage_per_item as u128);
    let representable =
        count <= elements && bits <= usize::MAX as u128 && bytes <= usize::MAX as u128;
    let mut requested = false;
    let layout = Collection {
        count,
        stride_bits,
        storage_per_item,
    };
    let result = layout.admit(elements, (), |size| {
        requested = true;
        assert_eq!(size as u128, bytes);
        (size <= capacity).then_some(size).ok_or(())
    });
    assert_eq!(requested, representable);
    assert_eq!(result.is_ok(), representable && bytes <= capacity as u128);
    if let Ok((left, length, permit)) = result {
        assert_eq!(left + count, elements);
        assert_eq!(length as u128, bits);
        assert_eq!(permit as u128, bytes);
    }
}
