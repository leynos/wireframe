//! Hotline transaction identifiers, types and twenty-byte header.
//!
//! The frame parser reads the transaction ID and type from a request.
//! A direct reply preserves the ID and uses the protocol’s reply type.

use bytes::Buf;

use super::HotlineFrameError;

/// Length of the Hotline transaction header in bytes.
pub const TRANSACTION_HEADER_LEN: usize = 20;

/// Largest parameter stream the toy accepts or emits.
pub const MAX_TRANSACTION_PAYLOAD: usize = 64 * 1024;

/// Smallest legal parameter stream: the two-byte zero field count.
pub const MIN_TRANSACTION_PAYLOAD: usize = 2;

/// Correlating transaction identifier copied from request to direct reply.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TransactionId(u32);

impl TransactionId {
    /// Build a transaction identifier from its wire value.
    #[must_use]
    pub const fn new(value: u32) -> Self { Self(value) }

    /// Return the wire value.
    #[must_use]
    pub const fn value(self) -> u32 { self.0 }
}

impl From<u32> for TransactionId {
    fn from(value: u32) -> Self { Self(value) }
}

impl From<TransactionId> for u32 {
    fn from(value: TransactionId) -> Self { value.0 }
}

/// Hotline transaction type code.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TransactionType(u16);

impl TransactionType {
    /// Build a transaction type from its wire value.
    #[must_use]
    pub const fn new(value: u16) -> Self { Self(value) }

    /// Return the wire value.
    #[must_use]
    pub const fn value(self) -> u16 { self.0 }
}

impl From<u16> for TransactionType {
    fn from(value: u16) -> Self { Self(value) }
}

impl From<TransactionType> for u16 {
    fn from(value: TransactionType) -> Self { value.0 }
}

/// Parameter-stream length carried in the header's size words.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ParameterSize(u32);

impl ParameterSize {
    /// Build a parameter-stream length from its wire value.
    #[must_use]
    pub const fn new(value: u32) -> Self { Self(value) }

    /// Return the wire value.
    #[must_use]
    pub const fn value(self) -> u32 { self.0 }
}

/// Reply status carried in the header's error-code field.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ReplyStatus(u32);

impl ReplyStatus {
    /// Zero status carried by a successful reply.
    pub const SUCCESS: Self = Self(0);

    /// Build a reply status from its wire value.
    #[must_use]
    pub const fn new(value: u32) -> Self { Self(value) }

    /// Return the wire value.
    #[must_use]
    pub const fn value(self) -> u32 { self.0 }
}

/// Login transaction type.
pub const TRANSACTION_LOGIN: TransactionType = TransactionType::new(107);

/// Direct reply transaction type; replies do not echo the request type.
pub const TRANSACTION_REPLY: TransactionType = TransactionType::new(0);

/// Server notification type the toy emits after a login.
pub const TRANSACTION_NOTIFICATION: TransactionType = TransactionType::new(108);

/// Parsed twenty-byte Hotline transaction header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransactionHeader {
    /// Flags byte; emitted as zero.
    flags: u8,
    /// Whether this frame is a reply.
    is_reply: bool,
    /// Transaction type.
    transaction_type: TransactionType,
    /// Correlating transaction identifier.
    transaction_id: TransactionId,
    /// Reply status or error code.
    error_code: ReplyStatus,
    /// Total parameter-stream length across all frames.
    total_size: ParameterSize,
    /// Parameter-stream length carried by this frame.
    data_size: ParameterSize,
}

impl TransactionHeader {
    /// Parse and validate a twenty-byte header.
    ///
    /// # Errors
    ///
    /// Returns [`HotlineFrameError::ZeroSize`] when either size word is zero,
    /// [`HotlineFrameError::FragmentationUnsupported`] when the total and data
    /// sizes differ, and [`HotlineFrameError::PayloadTooLarge`] when the
    /// declared stream exceeds the toy's bound.
    pub fn parse(bytes: [u8; TRANSACTION_HEADER_LEN]) -> Result<Self, HotlineFrameError> {
        let mut cursor = bytes.as_slice();
        let flags = cursor.get_u8();
        let is_reply = match cursor.get_u8() {
            0 => false,
            1 => true,
            other => return Err(HotlineFrameError::InvalidReplyMarker(other)),
        };
        let transaction_type = TransactionType::new(cursor.get_u16());
        let transaction_id = TransactionId::new(cursor.get_u32());
        let error_code = ReplyStatus::new(cursor.get_u32());
        let total_size = ParameterSize::new(cursor.get_u32());
        let data_size = ParameterSize::new(cursor.get_u32());
        validate_sizes(total_size, data_size)?;
        Ok(Self {
            flags,
            is_reply,
            transaction_type,
            transaction_id,
            error_code,
            total_size,
            data_size,
        })
    }

    /// Build a request or notification header.
    #[must_use]
    pub const fn request(
        transaction_type: TransactionType,
        transaction_id: TransactionId,
        total_size: ParameterSize,
        data_size: ParameterSize,
    ) -> Self {
        Self {
            flags: 0,
            is_reply: false,
            transaction_type,
            transaction_id,
            error_code: ReplyStatus::SUCCESS,
            total_size,
            data_size,
        }
    }

    /// Build a direct reply header with reply marker and type zero.
    #[must_use]
    pub const fn direct_reply(
        transaction_id: TransactionId,
        status: ReplyStatus,
        size: ParameterSize,
    ) -> Self {
        Self {
            flags: 0,
            is_reply: true,
            transaction_type: TRANSACTION_REPLY,
            transaction_id,
            error_code: status,
            total_size: size,
            data_size: size,
        }
    }

    /// Build a server notification header.
    #[must_use]
    pub const fn notification(
        transaction_type: TransactionType,
        transaction_id: TransactionId,
        size: ParameterSize,
    ) -> Self {
        Self::request(transaction_type, transaction_id, size, size)
    }

    /// Return the flags byte.
    #[must_use]
    pub const fn flags(self) -> u8 { self.flags }

    /// Return whether the frame is a reply.
    #[must_use]
    pub const fn is_reply(self) -> bool { self.is_reply }

    /// Return the transaction type.
    #[must_use]
    pub const fn transaction_type(self) -> TransactionType { self.transaction_type }

    /// Return the transaction identifier.
    #[must_use]
    pub const fn transaction_id(self) -> TransactionId { self.transaction_id }

    /// Return the reply status or error code.
    #[must_use]
    pub const fn error_code(self) -> ReplyStatus { self.error_code }

    /// Return the total parameter-stream length.
    #[must_use]
    pub const fn total_size(self) -> ParameterSize { self.total_size }

    /// Return this frame's parameter-stream length.
    #[must_use]
    pub const fn data_size(self) -> ParameterSize { self.data_size }
}

/// Validate the two size words and derive the parameter-stream length.
fn validate_sizes(
    total_size: ParameterSize,
    data_size: ParameterSize,
) -> Result<usize, HotlineFrameError> {
    let total = total_size.value();
    let data = data_size.value();
    if total == 0 || data == 0 {
        return Err(HotlineFrameError::ZeroSize);
    }
    if total != data {
        return Err(HotlineFrameError::FragmentationUnsupported);
    }
    let size =
        usize::try_from(total).map_err(|_| HotlineFrameError::PayloadTooLarge(usize::MAX))?;
    if size < MIN_TRANSACTION_PAYLOAD {
        return Err(HotlineFrameError::PayloadTooSmall);
    }
    if size > MAX_TRANSACTION_PAYLOAD {
        return Err(HotlineFrameError::PayloadTooLarge(size));
    }
    Ok(size)
}
