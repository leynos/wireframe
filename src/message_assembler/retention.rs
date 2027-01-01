//! Storage admission for buffered messages, independent of the wire format.
//!
//! The tracker asks an injected budget for one charge per message. A partial
//! adjusts that charge during growth. Completion transfers it to the payload
//! so removing the tracker entry cannot release bytes still in use.

use std::{fmt::Debug, sync::Arc};

/// The requested storage change cannot be admitted.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("message storage limit exceeded")]
pub struct StorageRefused;

/// Admission port for a shared message storage limit.
///
/// Implementations must charge one item and the requested capacity atomically.
/// See [`super::MessageAssemblyState::with_budget_limits`] for an example.
pub trait AssemblyBudget: Debug + Send + Sync {
    /// Hold one message and its buffer capacities until the charge drops.
    ///
    /// # Errors
    /// Return [`StorageRefused`] without changing usage if either limit fails.
    fn admit(&self, bytes: usize) -> Result<Box<dyn AssemblyCharge>, StorageRefused>;
}

/// Exclusive permit for growing a partial. Drop releases the remaining
/// capacity and one item. Completed payloads keep the permit until their last
/// owner drops or transfers the buffers to the caller.
pub trait AssemblyCharge: Debug + Send + Sync {
    /// Return the currently held capacity.
    fn bytes(&self) -> usize;

    /// Admit a replacement buffer while its predecessor is still live.
    ///
    /// # Errors
    /// Refuse overflow or insufficient capacity without changing usage.
    fn grow_bytes(&mut self, delta: usize) -> Result<(), StorageRefused>;

    /// Release capacity after dropping a buffer or cancelling allocation.
    ///
    /// # Errors
    /// Refuse a release exceeding the current charge.
    fn shrink_bytes(&mut self, delta: usize) -> Result<(), StorageRefused>;
}

/// The const constructor can hold vectors directly without allocating an owner.
/// Shared storage keeps the charge inseparable from the buffers it covers.
#[derive(Clone, Debug)]
pub(super) enum Payload {
    /// Caller-supplied vectors outside the shared budget.
    Direct(Vec<u8>, Vec<u8>),
    /// Clones share a single storage allocation and its lifetime.
    Shared(Arc<Backing>),
}

/// Field order releases both vectors before their capacity becomes available.
#[derive(Debug)]
pub(super) struct Backing {
    /// Protocol metadata from the first frame.
    metadata: Vec<u8>,
    /// Complete payload retained for delivery.
    body: Vec<u8>,
    /// Keep both capacities charged until the last owner releases them.
    _charge: Box<dyn AssemblyCharge>,
}

impl Payload {
    /// Transfer the partial's buffers and its live charge together.
    pub(super) fn retained(
        metadata: Vec<u8>,
        body: Vec<u8>,
        charge: Box<dyn AssemblyCharge>,
    ) -> Self {
        Self::Shared(Arc::new(Backing {
            metadata,
            body,
            _charge: charge,
        }))
    }

    /// Access both buffers without exposing the accounting policy.
    pub(super) fn parts(&self) -> (&[u8], &[u8]) {
        match self {
            Self::Direct(metadata, body) => (metadata, body),
            Self::Shared(owner) => (&owner.metadata, &owner.body),
        }
    }

    /// Transfer unique storage. A live sibling still needs the original buffer.
    pub(super) fn into_body(self) -> Vec<u8> {
        match self {
            Self::Direct(_, body) => body,
            Self::Shared(owner) => match Arc::try_unwrap(owner) {
                Ok(backing) => backing.body,
                Err(shared) => shared.body.clone(),
            },
        }
    }
}

impl PartialEq for Payload {
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for Payload {}
