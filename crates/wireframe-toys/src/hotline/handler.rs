//! Login handler for the Hotline toy.
//!
//! A login transaction receives an empty status-zero reply. Any other request
//! type receives status one with error text in field 100, so the status is
//! chosen by the handler rather than by the adapter.

use std::future::Future;

use wireframe::adapter::{NativeHandler, NativeRequestContext};

use super::{
    adapter::HotlineAdapter,
    frame::{HotlinePayload, ReplyStatus, TRANSACTION_LOGIN, TransactionType},
};

/// Field identifier carrying error text in a failed reply.
pub const FIELD_ERROR_TEXT: u16 = 100;

/// Request handed to the Hotline handler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HotlineRequest {
    /// Transaction type of the inbound request.
    transaction_type: TransactionType,
    /// Encoded parameter stream.
    payload: HotlinePayload,
}

impl HotlineRequest {
    /// Build a handler request.
    #[must_use]
    pub const fn new(transaction_type: TransactionType, payload: HotlinePayload) -> Self {
        Self {
            transaction_type,
            payload,
        }
    }

    /// Return the transaction type.
    #[must_use]
    pub const fn transaction_type(&self) -> TransactionType { self.transaction_type }

    /// Borrow the parameter stream.
    #[must_use]
    pub const fn payload(&self) -> &HotlinePayload { &self.payload }
}

/// Completion returned by the Hotline handler.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HotlineCompletion {
    /// Reply status carried in the header's error-code field.
    status: ReplyStatus,
    /// Reply fields in order.
    fields: Vec<(u16, Vec<u8>)>,
}

impl HotlineCompletion {
    /// Build a completion.
    #[must_use]
    pub const fn new(status: ReplyStatus, fields: Vec<(u16, Vec<u8>)>) -> Self {
        Self { status, fields }
    }

    /// Build an empty success completion.
    #[must_use]
    pub const fn success() -> Self {
        Self {
            status: ReplyStatus::SUCCESS,
            fields: Vec::new(),
        }
    }

    /// Build a status-one failure with error text in field 100.
    #[must_use]
    pub fn error(text: &str) -> Self {
        Self {
            status: ReplyStatus::new(1),
            fields: vec![(FIELD_ERROR_TEXT, text.as_bytes().to_vec())],
        }
    }

    /// Return the reply status.
    #[must_use]
    pub const fn status(&self) -> ReplyStatus { self.status }

    /// Borrow the reply fields.
    #[must_use]
    pub fn fields(&self) -> &[(u16, Vec<u8>)] { &self.fields }
}

/// Login handler for the Hotline toy.
#[derive(Clone, Copy, Debug, Default)]
pub struct HotlineHandler;

impl HotlineHandler {
    /// Build a handler.
    #[must_use]
    pub const fn new() -> Self { Self }
}

impl NativeHandler<HotlineAdapter> for HotlineHandler {
    fn handle(
        &self,
        request: HotlineRequest,
        _context: NativeRequestContext<'_>,
    ) -> impl Future<Output = HotlineCompletion> + Send {
        let completion = if request.transaction_type() == TRANSACTION_LOGIN {
            HotlineCompletion::success()
        } else {
            HotlineCompletion::error("unsupported transaction type")
        };
        async move { completion }
    }
}
