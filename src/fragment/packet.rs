//! Shared helpers for applying transport-level fragmentation to packets.
//!
//! This module provides the [`Fragmentable`] trait and [`fragment_packet`]
//! function used by both the connection actor and the application layer to
//! split oversized payloads into transport-safe fragment frames.

use super::{
    FragmentationError,
    Fragmenter,
    encode_fragment_payload,
    shared::{SharedFragment, SharedFragmentBatch, SharedPacket},
};
#[cfg(test)]
use super::{MessageId, plan::FragmentCursor};

/// Component values extracted from or used to build a [`Fragmentable`] packet.
///
/// This type mirrors [`crate::app::PacketParts`] but lives in the fragment
/// module to avoid a layering violation where fragmentation depends on app
/// types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FragmentParts {
    /// Application route or packet identifier preserved across fragmentation.
    id: u32,
    /// Optional request correlation value preserved on each emitted frame.
    correlation_id: Option<u64>,
    /// Payload bytes being passed between packet and transport layers.
    payload: Vec<u8>,
}

impl FragmentParts {
    /// Construct a new set of fragment parts.
    #[must_use]
    pub const fn new(id: u32, correlation_id: Option<u64>, payload: Vec<u8>) -> Self {
        Self {
            id,
            correlation_id,
            payload,
        }
    }

    /// Return the message identifier.
    #[must_use]
    pub const fn id(&self) -> u32 { self.id }

    /// Retrieve the correlation identifier, if present.
    #[must_use]
    pub const fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    /// Consume the parts and return the raw payload bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::fragment::FragmentParts;
    ///
    /// let parts = FragmentParts::new(1, None, vec![7, 8]);
    /// assert_eq!(parts.into_payload(), vec![7, 8]);
    /// ```
    #[must_use]
    pub fn into_payload(self) -> Vec<u8> { self.payload }
}

/// A packet that can be decomposed into parts and reconstructed for fragmentation.
///
/// This trait captures the minimal interface required by the fragmentation layer
/// to split oversized packets into smaller frames and reassemble them. It
/// intentionally avoids depending on application-layer types like
/// [`crate::app::Packet`].
///
/// Types implementing [`crate::app::Packet`] automatically implement this trait
/// via a blanket implementation in the `app` module.
pub trait Fragmentable: Send + Sync + 'static + Sized {
    /// Consume the packet and return its identifier, correlation id and payload bytes.
    fn into_fragment_parts(self) -> FragmentParts;

    /// Construct a new packet from raw parts.
    fn from_fragment_parts(parts: FragmentParts) -> Self;
}

/// Fragment a packet using the provided fragmenter, returning one or more frames.
///
/// Small payloads that fit within the fragment cap are returned unchanged.
///
/// # Errors
///
/// Returns [`FragmentationError`] if fragmenting the payload fails or if
/// encoding the fragment header and payload into an on-wire frame fails.
pub fn fragment_packet<E: Fragmentable>(
    fragmenter: &Fragmenter,
    packet: E,
) -> Result<Vec<E>, FragmentationError> {
    fragment_packet_inner(fragmenter, packet, |_, _| {})
}

/// Split a packet into frames while letting a caller observe the shared
/// pre-encode views.
fn fragment_packet_inner<E, Observe>(
    fragmenter: &Fragmenter,
    packet: E,
    observe: Observe,
) -> Result<Vec<E>, FragmentationError>
where
    E: Fragmentable,
    Observe: FnOnce(&SharedPacket, &[SharedFragment]),
{
    let owner = SharedPacket::from_parts(packet.into_fragment_parts());
    let batch = fragmenter.fragment_shared(owner.payload())?;
    observe(&owner, batch.fragments());
    rebuild_packet(owner, batch)
}

/// Rebuild a packet from its shared batch, reading each view by borrow.
fn rebuild_packet<E: Fragmentable>(
    owner: SharedPacket,
    batch: SharedFragmentBatch,
) -> Result<Vec<E>, FragmentationError> {
    let Some(fragments) = batch.into_fragmented() else {
        return Ok(vec![E::from_fragment_parts(owner.into_fragment_parts())]);
    };
    let mut frames = Vec::with_capacity(fragments.len());
    for fragment in &fragments {
        let encoded = encode_fragment_payload(fragment.header(), fragment.payload_bytes())?;
        frames.push(E::from_fragment_parts(FragmentParts::new(
            owner.route(),
            owner.correlation_id(),
            encoded,
        )));
    }
    Ok(frames)
}

/// Fragment a packet and observe the shared owner and pre-encode views.
#[cfg(test)]
pub(crate) fn fragment_packet_observing<E: Fragmentable>(
    fragmenter: &Fragmenter,
    packet: E,
    observe: impl FnOnce(&SharedPacket, &[SharedFragment]),
) -> Result<Vec<E>, FragmentationError> {
    fragment_packet_inner(fragmenter, packet, observe)
}

/// Fragment a packet from a custom cursor, returning before any rebuild when
/// the cursor is invalid.
#[cfg(test)]
pub(crate) fn fragment_packet_at_for_tests<E: Fragmentable>(
    fragmenter: &Fragmenter,
    packet: E,
    cursor: FragmentCursor,
) -> Result<Vec<E>, FragmentationError> {
    let owner = SharedPacket::from_parts(packet.into_fragment_parts());
    let batch =
        fragmenter.fragment_shared_from_for_tests(MessageId::new(0), owner.payload(), cursor)?;
    rebuild_packet(owner, batch)
}
