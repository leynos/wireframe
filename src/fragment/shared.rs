//! Crate-private shared storage for outbound packet fragmentation.
//!
//! The server and client packet paths keep one immutable `bytes::Bytes`
//! payload alive for a whole fragment batch and hand views of that allocation
//! to the fragment encoder. Public fragmentation signatures stay unchanged:
//! the borrowed [`Fragmenter`](crate::fragment::Fragmenter) path still yields
//! owned frames, and the shared types here are internal to the crate.
//!
//! Views are batch-local. A view holds a `Bytes` handle that keeps its parent
//! allocation alive, but no view may be stored on connection state.

use bytes::Bytes;

use super::{FragmentHeader, FragmentParts};

/// Immutable outbound packet payload plus the metadata carried on every frame.
///
/// Consuming [`FragmentParts`] adopts the packet's vector through
/// [`Bytes::from`] without copying. A singleton packet creates no views, so
/// [`Self::into_fragment_parts`] recovers that sole vector instead of copying
/// it back into a new allocation.
#[derive(Debug)]
pub(crate) struct SharedPacket {
    /// Application route or packet identifier preserved across fragments.
    route: u32,
    /// Optional correlation value preserved on each emitted frame.
    correlation_id: Option<u64>,
    /// Shared payload bytes backing every fragment view in the batch.
    payload: Bytes,
}

impl SharedPacket {
    /// Adopt fragment parts, keeping the payload vector as shared storage.
    #[must_use]
    pub(crate) fn from_parts(parts: FragmentParts) -> Self {
        let route = parts.id();
        let correlation_id = parts.correlation_id();
        let payload = Bytes::from(parts.into_payload());
        Self {
            route,
            correlation_id,
            payload,
        }
    }

    /// Return the application route or packet identifier.
    #[must_use]
    pub(crate) const fn route(&self) -> u32 { self.route }

    /// Return the optional request correlation value.
    #[must_use]
    pub(crate) const fn correlation_id(&self) -> Option<u64> { self.correlation_id }

    /// Borrow the shared payload bytes.
    #[must_use]
    pub(crate) const fn payload(&self) -> &Bytes { &self.payload }

    /// Consume the owner and return its fragment parts.
    ///
    /// `Vec::from` recovers the sole payload vector when the shared buffer is
    /// uniquely owned, so a payload that fits one frame passes through without
    /// a copy.
    #[must_use]
    pub(crate) fn into_fragment_parts(self) -> FragmentParts {
        FragmentParts::new(self.route, self.correlation_id, Vec::from(self.payload))
    }
}

/// One validated fragment view into a shared packet payload.
#[derive(Clone, Debug)]
pub(crate) struct SharedFragment {
    /// Header carrying identity, order, and completion state on the wire.
    header: FragmentHeader,
    /// Shared view of this fragment's bytes inside the packet allocation.
    payload: Bytes,
}

impl SharedFragment {
    /// Construct a fragment view from its header and shared payload bytes.
    #[must_use]
    pub(crate) const fn new(header: FragmentHeader, payload: Bytes) -> Self {
        Self { header, payload }
    }

    /// Return the fragment header.
    #[must_use]
    pub(crate) const fn header(&self) -> FragmentHeader { self.header }

    /// Borrow the fragment payload bytes for encoding.
    #[must_use]
    pub(crate) fn payload_bytes(&self) -> &[u8] { self.payload.as_ref() }
}

/// Outcome of splitting a shared packet payload.
#[derive(Debug)]
pub(crate) enum SharedFragmentBatch {
    /// The payload fits one fragment; the owner passes through unchanged.
    Singleton,
    /// The payload spans several fragments, each a view into the owner.
    Fragmented(Vec<SharedFragment>),
}

impl SharedFragmentBatch {
    /// Borrow the fragment views, or an empty slice for a singleton.
    #[must_use]
    pub(crate) const fn fragments(&self) -> &[SharedFragment] {
        match self {
            Self::Singleton => &[],
            Self::Fragmented(fragments) => fragments.as_slice(),
        }
    }

    /// Return the fragment views when the payload was split, or `None` for a
    /// singleton.
    #[must_use]
    pub(crate) fn into_fragmented(self) -> Option<Vec<SharedFragment>> {
        match self {
            Self::Singleton => None,
            Self::Fragmented(fragments) => Some(fragments),
        }
    }
}
