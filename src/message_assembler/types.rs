//! Public types for message assembly inputs and outputs.
//!
//! This module contains `FirstFrameInput`, `FirstFrameInputError`,
//! `EnvelopeRouting`, and `AssembledMessage`, extracted from `state.rs`
//! to meet the 400-line file limit.

use thiserror::Error;

use super::{
    AssembledBody,
    AssemblyCharge,
    FirstFrameHeader,
    MessageAssemblyError,
    MessageKey,
    StorageRefused,
    retention::Payload,
};

/// Envelope identifier from the enclosing transport frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct EnvelopeId(pub u32);

impl From<u32> for EnvelopeId {
    fn from(value: u32) -> Self { Self(value) }
}

impl From<EnvelopeId> for u32 {
    fn from(value: EnvelopeId) -> Self { value.0 }
}

/// Correlation identifier from the enclosing transport frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CorrelationId(pub u64);

impl From<u64> for CorrelationId {
    fn from(value: u64) -> Self { Self(value) }
}

impl From<CorrelationId> for u64 {
    fn from(value: CorrelationId) -> Self { value.0 }
}

/// Routing metadata from the transport envelope that carried a first frame.
///
/// Captured at first-frame time so the completed [`AssembledMessage`] can
/// be dispatched to the correct handler and logged under the original
/// correlation identifier, regardless of which continuation frame
/// completed the assembly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnvelopeRouting {
    /// Envelope identifier from the enclosing transport frame.
    pub envelope_id: EnvelopeId,
    /// Correlation identifier from the enclosing transport frame.
    pub correlation_id: Option<CorrelationId>,
}

/// Input data for a first frame.
///
/// Groups the header and payload components that comprise a first frame,
/// along with the [`EnvelopeRouting`] metadata so the assembler can
/// preserve it for the completed message.
///
/// # Examples
///
/// ```
/// use wireframe::message_assembler::{
///     CorrelationId,
///     EnvelopeId,
///     EnvelopeRouting,
///     FirstFrameHeader,
///     FirstFrameInput,
///     MessageKey,
/// };
///
/// let header = FirstFrameHeader {
///     message_key: MessageKey(1),
///     metadata_len: 2,
///     body_len: 5,
///     total_body_len: None,
///     is_last: false,
/// };
/// let routing = EnvelopeRouting {
///     envelope_id: EnvelopeId(42),
///     correlation_id: Some(CorrelationId(7)),
/// };
/// let input = FirstFrameInput::new(&header, routing, vec![0x01, 0x02], b"hello")
///     .expect("header lengths match payload sizes");
/// assert_eq!(input.header.message_key, MessageKey(1));
/// assert_eq!(input.routing.envelope_id, EnvelopeId(42));
/// ```
#[derive(Debug)]
pub struct FirstFrameInput<'a> {
    /// The frame header.
    pub header: &'a FirstFrameHeader,
    /// Envelope routing metadata from the enclosing transport frame.
    pub routing: EnvelopeRouting,
    /// Protocol-specific metadata.
    pub metadata: Vec<u8>,
    /// Body payload slice.
    pub body: &'a [u8],
}

/// Error returned when [`FirstFrameInput`] validation fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum FirstFrameInputError {
    /// Metadata length in header does not match actual metadata size.
    #[error("metadata length mismatch: header declares {header_len} bytes, got {actual_len}")]
    MetadataLengthMismatch {
        /// Length declared in header.
        header_len: usize,
        /// Actual length of metadata slice.
        actual_len: usize,
    },
    /// Body length in header does not match actual body size.
    #[error("body length mismatch: header declares {header_len} bytes, got {actual_len}")]
    BodyLengthMismatch {
        /// Length declared in header.
        header_len: usize,
        /// Actual length of body slice.
        actual_len: usize,
    },
}

impl<'a> FirstFrameInput<'a> {
    /// Create a new first frame input, validating header lengths against payloads.
    ///
    /// # Errors
    ///
    /// Returns an error if `header.metadata_len` does not match `metadata.len()`
    /// or `header.body_len` does not match `body.len()`.
    pub fn new(
        header: &'a FirstFrameHeader,
        routing: EnvelopeRouting,
        metadata: Vec<u8>,
        body: &'a [u8],
    ) -> Result<Self, FirstFrameInputError> {
        if header.metadata_len != metadata.len() {
            return Err(FirstFrameInputError::MetadataLengthMismatch {
                header_len: header.metadata_len,
                actual_len: metadata.len(),
            });
        }
        if header.body_len != body.len() {
            return Err(FirstFrameInputError::BodyLengthMismatch {
                header_len: header.body_len,
                actual_len: body.len(),
            });
        }
        Ok(Self {
            header,
            routing,
            metadata,
            body,
        })
    }
}

/// Container for a fully assembled message.
///
/// Preserves [`EnvelopeRouting`] from the first frame so that completed
/// messages are dispatched to the correct handler and logged under the
/// original correlation identifier. Messages created from a shared storage
/// budget keep their reservation with their backing bytes. Each additional
/// view needs its own item permit. The backing charge remains held until
/// the last message or body is dropped.
///
/// # Examples
///
/// ```
/// use wireframe::message_assembler::{
///     AssembledMessage,
///     CorrelationId,
///     EnvelopeId,
///     EnvelopeRouting,
///     MessageKey,
/// };
///
/// // Normally obtained from MessageAssemblyState::accept_first_frame or
/// // accept_continuation_frame when a message completes.
/// let routing = EnvelopeRouting {
///     envelope_id: EnvelopeId(42),
///     correlation_id: Some(CorrelationId(7)),
/// };
/// let msg = AssembledMessage::new(MessageKey(1), routing, vec![0x01], vec![0x02, 0x03]);
/// assert_eq!(msg.message_key(), MessageKey(1));
/// assert_eq!(msg.routing().envelope_id, EnvelopeId(42));
/// assert_eq!(msg.routing().correlation_id, Some(CorrelationId(7)));
/// assert_eq!(msg.metadata(), &[0x01]);
/// assert_eq!(msg.body(), &[0x02, 0x03]);
/// ```
#[derive(Debug, PartialEq, Eq)]
pub struct AssembledMessage {
    /// Key that correlated all frames contributing to this message.
    message_key: MessageKey,
    /// Envelope routing metadata preserved from the first frame.
    routing: EnvelopeRouting,
    /// Metadata and body storage, optionally retained under a shared charge.
    storage: Payload,
}

impl AssembledMessage {
    /// Create a new assembled message.
    #[must_use]
    pub const fn new(
        message_key: MessageKey,
        routing: EnvelopeRouting,
        metadata: Vec<u8>,
        body: Vec<u8>,
    ) -> Self {
        Self {
            message_key,
            routing,
            storage: Payload::Direct(metadata, body),
        }
    }

    /// Build a message that carries its retained allocation charge.
    pub(super) const fn with_charge(
        message_key: MessageKey,
        routing: EnvelopeRouting,
        storage: Payload,
    ) -> Self {
        Self {
            message_key,
            routing,
            storage,
        }
    }

    /// Copy a single-frame body into storage covered by `reservation`.
    pub(super) fn try_copy_with_charge(
        input: FirstFrameInput<'_>,
        reservation: Box<dyn AssemblyCharge>,
    ) -> Result<Self, MessageAssemblyError> {
        let key = input.header.message_key;
        let body = super::retention::copy_body(input.body, key)?;
        Ok(Self::with_charge(
            key,
            input.routing,
            Payload::retained(input.metadata, body, reservation),
        ))
    }

    /// Message key that correlated the frames.
    #[must_use]
    pub const fn message_key(&self) -> MessageKey { self.message_key }

    /// Envelope routing metadata from the first frame.
    #[must_use]
    pub const fn routing(&self) -> EnvelopeRouting { self.routing }

    /// Protocol-specific metadata from the first frame.
    #[must_use]
    pub fn metadata(&self) -> &[u8] { self.storage.parts().0 }

    /// Reassembled body bytes.
    #[must_use]
    pub fn body(&self) -> &[u8] { self.storage.parts().1 }

    /// Share a retained message or copy a directly constructed message.
    ///
    /// # Errors
    /// Return [`StorageRefused`] if another view would exceed the item limit.
    pub fn try_clone(&self) -> Result<Self, StorageRefused> {
        Ok(Self::with_charge(
            self.message_key,
            self.routing,
            self.storage.try_clone()?,
        ))
    }

    /// Transfer the body and its view permit without allocating another buffer.
    /// Direct messages drop their metadata immediately. Shared messages keep
    /// the complete backing allocation alive with its reservation.
    ///
    /// ```
    /// use wireframe::message_assembler::{AssembledMessage, EnvelopeRouting, MessageKey};
    /// let message = AssembledMessage::new(MessageKey(1), EnvelopeRouting::default(), vec![], vec![7]);
    /// let sibling = message.try_clone().expect("direct message");
    /// assert_eq!(message.into_body().as_ref(), sibling.body());
    /// ```
    #[must_use]
    pub fn into_body(self) -> AssembledBody {
        AssembledBody(match self.storage {
            Payload::Direct(_, body) => Payload::Direct(Vec::new(), body),
            shared @ Payload::Shared { .. } => shared,
        })
    }
}
