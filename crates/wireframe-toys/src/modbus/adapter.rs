//! Modbus adapter turning request frames into handler requests and replies.
//!
//! The transaction identifier stays in [`ModbusReplyContext`] so the handler
//! never sees it; the unit identifier and protocol data unit travel to the
//! handler in [`ModbusRequest`].

use std::convert::Infallible;

use wireframe::{
    adapter::{AbandonCause, ActionSink, Disposition, NativeAdapter, Operation, OutboundSink},
    app::ConnectionView,
};

use super::{
    frame::{ModbusRequestFrame, ModbusResponseFrame, TransactionId},
    handler::{ModbusCompletion, ModbusRequest},
};

/// Reply context holding the transaction identifier echoed on the wire.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ModbusReplyContext {
    /// Transaction identifier matched between request and reply.
    transaction_id: TransactionId,
}

impl ModbusReplyContext {
    /// Build a reply context for `transaction_id`.
    #[must_use]
    pub const fn new(transaction_id: TransactionId) -> Self { Self { transaction_id } }

    /// Return the transaction identifier.
    #[must_use]
    pub const fn transaction_id(self) -> TransactionId { self.transaction_id }
}

/// Modbus protocol adapter implementing the native adapter contract.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModbusAdapter;

impl ModbusAdapter {
    /// Build a new adapter.
    #[must_use]
    pub const fn new() -> Self { Self }
}

impl NativeAdapter for ModbusAdapter {
    type Inbound = ModbusRequestFrame;
    type Outbound = ModbusResponseFrame;
    type Request = ModbusRequest;
    type Completion = ModbusCompletion;
    type ReplyContext = ModbusReplyContext;
    type State = ();
    type Error = Infallible;

    fn open(&self, _connection: &ConnectionView<'_>) {}

    fn classify(
        &self,
        _state: &mut (),
        frame: ModbusRequestFrame,
        actions: &mut ActionSink<'_, Self>,
    ) -> Result<(), Infallible> {
        let (header, pdu) = frame.into_parts();
        actions.dispatch(
            ModbusRequest::new(header.unit_id(), pdu),
            ModbusReplyContext::new(header.transaction_id()),
        );
        Ok(())
    }

    // @codescene(disable:"Excess Number of Function Arguments") `NativeAdapter::complete` takes
    // the four contract inputs plus `&self`; the signature is prescribed by the approved
    // native adapter contract. (2026-12-24)
    fn complete(
        &self,
        _state: &mut (),
        operation: Operation<ModbusReplyContext>,
        completion: ModbusCompletion,
        out: &mut OutboundSink<'_, ModbusResponseFrame>,
    ) -> Result<Disposition, Infallible> {
        let (_, context) = operation.into_parts();
        out.send(ModbusResponseFrame::new(
            context.transaction_id(),
            completion.unit_id(),
            completion.pdu().clone(),
        ));
        Ok(Disposition::Continue)
    }

    fn abandon(
        &self,
        _state: &mut (),
        _operation: Operation<ModbusReplyContext>,
        _cause: AbandonCause,
    ) {
    }
}
