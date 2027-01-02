//! Storage admission for buffered messages, independent of the wire format.
//!
//! The tracker asks an injected budget for one charge per message. A partial
//! adjusts that charge during growth. Completion transfers it to the payload
//! so removing the tracker entry cannot release bytes still in use.

use std::{fmt::Debug, sync::Arc};

use super::{MessageAssemblyError, MessageKey};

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
    /// Separate the initial view permit from the backing charge at completion.
    /// Neither charge may be released during this transfer.
    fn finish(self: Box<Self>) -> (Box<dyn AssemblyBacking>, Box<dyn AssemblyView>);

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

/// Byte permit held by the backing allocation until its last owner drops.
pub trait AssemblyBacking: Debug + Send + Sync {
    /// Admit another view before sharing the backing.
    ///
    /// # Errors
    /// Return [`StorageRefused`] when the item limit is exhausted.
    fn view(&self) -> Result<Box<dyn AssemblyView>, StorageRefused>;
}

/// Each live message or extracted body owns one item permit until drop.
pub trait AssemblyView: Debug + Send + Sync {}

/// The const constructor can hold vectors directly without allocating an owner.
/// Shared storage keeps the charge inseparable from the buffers it covers.
#[derive(Debug)]
pub(super) enum Payload {
    /// Caller-supplied vectors outside the shared budget.
    Direct(Vec<u8>, Vec<u8>),
    /// Clones share a single storage allocation and its lifetime.
    Shared {
        /// The byte permit follows the shared owner.
        owner: Arc<Backing>,
        /// This handle alone owns the item permit.
        _view: Box<dyn AssemblyView>,
    },
}

/// Field order releases both vectors before their capacity becomes available.
#[derive(Debug)]
pub(super) struct Backing {
    /// Protocol metadata from the first frame.
    metadata: Vec<u8>,
    /// Complete payload retained for delivery.
    body: Vec<u8>,
    /// Keep both capacities charged until the last owner releases them.
    charge: Box<dyn AssemblyBacking>,
}

impl Payload {
    /// Transfer the partial's buffers and its live charge together.
    pub(super) fn retained(
        metadata: Vec<u8>,
        body: Vec<u8>,
        admission: Box<dyn AssemblyCharge>,
    ) -> Self {
        let (charge, view) = admission.finish();
        Self::Shared {
            owner: Arc::new(Backing {
                metadata,
                body,
                charge,
            }),
            _view: view,
        }
    }

    /// Keep a distinct item permit even if the original drops first.
    pub(super) fn try_clone(&self) -> Result<Self, StorageRefused> {
        match self {
            Self::Direct(metadata, body) => Ok(Self::Direct(metadata.clone(), body.clone())),
            Self::Shared { owner, .. } => {
                let view = owner.charge.view()?;
                Ok(Self::Shared {
                    owner: Arc::clone(owner),
                    _view: view,
                })
            }
        }
    }

    /// Access both buffers without exposing the accounting policy.
    pub(super) fn parts(&self) -> (&[u8], &[u8]) {
        match self {
            Self::Direct(metadata, body) => (metadata, body),
            Self::Shared { owner, .. } => (&owner.metadata, &owner.body),
        }
    }
}

impl PartialEq for Payload {
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for Payload {}

/// A body handed off without copying or detaching its storage permit.
///
/// Borrow bytes through [`AsRef`]. Dropping the body releases its view and,
/// for the final owner, its backing. See [`super::AssembledMessage::into_body`].
#[derive(Debug)]
pub struct AssembledBody(pub(super) Payload);

impl AsRef<[u8]> for AssembledBody {
    fn as_ref(&self) -> &[u8] { self.0.parts().1 }
}

impl AssembledBody {
    /// Preserve the direct vector fast path for unbudgeted transport dispatch.
    pub(crate) fn into_transport(self) -> bytes::Bytes {
        match self.0 {
            Payload::Direct(_, body) => bytes::Bytes::from(body),
            Payload::Shared { .. } => bytes::Bytes::from_owner(self),
        }
    }
}

/// Only expose a buffer if its reported capacity fits the pre-admitted extent.
/// An allocator may grant more than requested even for an exact reservation.
fn checked_capacity(
    buffer: Vec<u8>,
    required: usize,
    admitted: usize,
    key: MessageKey,
) -> Result<Vec<u8>, MessageAssemblyError> {
    if buffer.capacity() < required || buffer.capacity() > admitted {
        return Err(MessageAssemblyError::BufferAllocationFailed { key });
    }
    Ok(buffer)
}

/// Allocate after admission and reject any excess before writing a byte.
pub(super) fn allocate_body(
    size: usize,
    admitted_capacity: usize,
    key: MessageKey,
    #[cfg(test)] extra_capacity: usize,
) -> Result<Vec<u8>, MessageAssemblyError> {
    let mut buffer = Vec::new();
    #[cfg(test)]
    let requested = admitted_capacity.saturating_add(extra_capacity);
    #[cfg(not(test))]
    let requested = admitted_capacity;
    buffer
        .try_reserve_exact(requested)
        .map_err(|_| MessageAssemblyError::BufferAllocationFailed { key })?;
    checked_capacity(buffer, size, admitted_capacity, key)
}

/// Single-frame and partial bodies obey the same capacity bound.
pub(super) fn copy_body(source: &[u8], key: MessageKey) -> Result<Vec<u8>, MessageAssemblyError> {
    let mut buffer = allocate_body(
        source.len(),
        source.len(),
        key,
        #[cfg(test)]
        0,
    )?;
    buffer.extend_from_slice(source);
    Ok(buffer)
}

#[test]
fn excess_capacity_is_rejected_before_copying() {
    let oversized = Vec::with_capacity(9);
    assert!(matches!(
        checked_capacity(oversized, 8, 8, MessageKey(3)),
        Err(MessageAssemblyError::BufferAllocationFailed { key: MessageKey(3) })
    ));
}
