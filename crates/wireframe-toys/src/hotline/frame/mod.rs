//! Twenty-byte Hotline transaction header and inbound/outbound frame types.
//!
//! Inbound requests and notifications, and outbound replies and notifications,
//! are distinct types over one header layout so a reply can never be handed to
//! the adapter as an inbound request. A transaction whose total size differs
//! from its data size is rejected because bounded reassembly belongs to a
//! later roadmap item.

mod header;

use bytes::{BufMut, BytesMut};
pub use header::{
    MAX_TRANSACTION_PAYLOAD,
    ParameterSize,
    ReplyStatus,
    TRANSACTION_HEADER_LEN,
    TRANSACTION_LOGIN,
    TRANSACTION_NOTIFICATION,
    TRANSACTION_REPLY,
    TransactionHeader,
    TransactionId,
    TransactionType,
};
use thiserror::Error;

/// Hotline parameter stream.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HotlinePayload {
    /// Encoded parameter stream, at least the two-byte field count.
    bytes: Vec<u8>,
}

impl HotlinePayload {
    /// Build a payload from encoded bytes.
    #[must_use]
    pub const fn new(bytes: Vec<u8>) -> Self { Self { bytes } }

    /// Build the empty parameter list `00 00`.
    #[must_use]
    pub fn empty() -> Self { Self::new(vec![0, 0]) }

    /// Borrow the encoded parameter stream.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] { &self.bytes }

    /// Consume the payload and return its bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> { self.bytes }
}

/// Errors raised while parsing or encoding a Hotline transaction.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum HotlineFrameError {
    /// Either size word was zero, which the protocol rejects.
    #[error("hotline transaction size words must be non-zero")]
    ZeroSize,
    /// The reply marker byte was neither zero nor one.
    #[error("hotline reply marker {0} is neither 0 nor 1")]
    InvalidReplyMarker(u8),
    /// The transaction was fragmented, which this toy does not assemble.
    #[error("hotline transaction fragmentation is unsupported")]
    FragmentationUnsupported,
    /// The parameter stream was smaller than the two-byte field count.
    #[error("hotline transaction payload is too small")]
    PayloadTooSmall,
    /// The parameter stream exceeded the toy's bound.
    #[error("hotline transaction payload {0} exceeds the bound")]
    PayloadTooLarge(usize),
}

/// A complete inbound Hotline transaction frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HotlineRequestFrame {
    /// Parsed header.
    header: TransactionHeader,
    /// Parameter stream.
    payload: HotlinePayload,
}

impl HotlineRequestFrame {
    /// Build an inbound frame.
    #[must_use]
    pub const fn new(header: TransactionHeader, payload: HotlinePayload) -> Self {
        Self { header, payload }
    }

    /// Borrow the header.
    #[must_use]
    pub const fn header(&self) -> &TransactionHeader { &self.header }

    /// Borrow the payload.
    #[must_use]
    pub const fn payload(&self) -> &HotlinePayload { &self.payload }

    /// Split into header and payload.
    #[must_use]
    pub fn into_parts(self) -> (TransactionHeader, HotlinePayload) { (self.header, self.payload) }
}

/// A complete outbound Hotline transaction frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HotlineResponseFrame {
    /// Header carrying reply marker, type, identifier and status.
    header: TransactionHeader,
    /// Parameter stream.
    payload: HotlinePayload,
}

impl HotlineResponseFrame {
    /// Build a direct reply to `transaction_id` with `status`.
    ///
    /// # Errors
    ///
    /// Returns [`HotlineFrameError::PayloadTooLarge`] when the payload length
    /// does not fit the header's 32-bit size words.
    pub fn direct_reply(
        transaction_id: TransactionId,
        status: ReplyStatus,
        payload: HotlinePayload,
    ) -> Result<Self, HotlineFrameError> {
        let size = size_word(payload.as_bytes().len())?;
        let header = TransactionHeader::direct_reply(transaction_id, status, size);
        Ok(Self { header, payload })
    }

    /// Build a server notification with `transaction_id`.
    ///
    /// # Errors
    ///
    /// Returns [`HotlineFrameError::PayloadTooLarge`] when the payload length
    /// does not fit the header's 32-bit size words.
    pub fn notification(
        transaction_type: TransactionType,
        transaction_id: TransactionId,
        payload: HotlinePayload,
    ) -> Result<Self, HotlineFrameError> {
        let size = size_word(payload.as_bytes().len())?;
        let header = TransactionHeader::notification(transaction_type, transaction_id, size);
        Ok(Self { header, payload })
    }

    /// Borrow the header.
    #[must_use]
    pub const fn header(&self) -> &TransactionHeader { &self.header }

    /// Borrow the payload.
    #[must_use]
    pub const fn payload(&self) -> &HotlinePayload { &self.payload }

    /// Consume the frame into its parts.
    #[must_use]
    pub fn into_parts(self) -> (TransactionHeader, HotlinePayload) { (self.header, self.payload) }
}

/// Convert a payload length to its wire size word.
fn size_word(len: usize) -> Result<ParameterSize, HotlineFrameError> {
    u32::try_from(len)
        .map(ParameterSize::new)
        .map_err(|_| HotlineFrameError::PayloadTooLarge(len))
}

/// Write the header fields into `dst`.
fn write_header(header: TransactionHeader, dst: &mut BytesMut) {
    dst.put_u8(header.flags());
    dst.put_u8(u8::from(header.is_reply()));
    dst.put_u16(header.transaction_type().value());
    dst.put_u32(header.transaction_id().value());
    dst.put_u32(header.error_code().value());
    dst.put_u32(header.total_size().value());
    dst.put_u32(header.data_size().value());
}

/// Decode one complete inbound transaction from `src`.
pub(crate) fn decode_request(
    src: &mut BytesMut,
) -> Result<Option<HotlineRequestFrame>, HotlineFrameError> {
    if src.len() < TRANSACTION_HEADER_LEN {
        return Ok(None);
    }
    let Some(header_bytes) = src.first_chunk::<TRANSACTION_HEADER_LEN>() else {
        return Ok(None);
    };
    let header = TransactionHeader::parse(*header_bytes)?;
    let data_size = usize::try_from(header.data_size().value())
        .map_err(|_| HotlineFrameError::PayloadTooLarge(usize::MAX))?;
    let total = TRANSACTION_HEADER_LEN + data_size;
    if src.len() < total {
        return Ok(None);
    }
    let mut frame = src.split_to(total);
    let payload = frame.split_off(TRANSACTION_HEADER_LEN).to_vec();
    Ok(Some(HotlineRequestFrame {
        header,
        payload: HotlinePayload::new(payload),
    }))
}

/// Encode one outbound transaction into `dst`.
pub(crate) fn encode_response(
    frame: HotlineResponseFrame,
    dst: &mut BytesMut,
) -> Result<(), HotlineFrameError> {
    let (header, payload) = frame.into_parts();
    let bytes = payload.as_bytes();
    if bytes.len() < header::MIN_TRANSACTION_PAYLOAD {
        return Err(HotlineFrameError::PayloadTooSmall);
    }
    if bytes.len() > MAX_TRANSACTION_PAYLOAD {
        return Err(HotlineFrameError::PayloadTooLarge(bytes.len()));
    }
    write_header(header, dst);
    dst.put_slice(bytes);
    Ok(())
}

/// Encode a parameter list from field id and value pairs.
///
/// # Errors
///
/// Returns [`HotlineFrameError::PayloadTooLarge`] when the encoded list would
/// exceed [`MAX_TRANSACTION_PAYLOAD`] or a field exceeds 65,535 bytes.
pub fn encode_parameters(fields: &[(u16, Vec<u8>)]) -> Result<HotlinePayload, HotlineFrameError> {
    let count =
        u16::try_from(fields.len()).map_err(|_| HotlineFrameError::PayloadTooLarge(usize::MAX))?;
    let mut out = BytesMut::new();
    out.put_u16(count);
    for (id, value) in fields {
        let len = u16::try_from(value.len())
            .map_err(|_| HotlineFrameError::PayloadTooLarge(value.len()))?;
        out.put_u16(*id);
        out.put_u16(len);
        out.put_slice(value);
    }
    if out.len() > MAX_TRANSACTION_PAYLOAD {
        return Err(HotlineFrameError::PayloadTooLarge(out.len()));
    }
    Ok(HotlinePayload::new(out.to_vec()))
}
