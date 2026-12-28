//! Discarding a Modbus toy constructor or accessor must be rejected.
//!
//! The toy's newtypes, frames, PDU, header, handler, adapter and framing
//! expose value-returning functions that are `#[must_use]`, so discarding any
//! of them must warn.
#![deny(unused_must_use)]

use std::sync::Arc;

use wireframe::adapter::FrameLimits;
use wireframe_toys::modbus::{
    adapter::{ModbusAdapter, ModbusReplyContext},
    frame::{
        MbapHeader,
        ModbusPdu,
        ModbusRequestFrame,
        ModbusResponseFrame,
        TransactionId,
        UnitId,
        MBAP_HEADER_LEN,
    },
    framing::ModbusFraming,
    handler::{
        ModbusCompletion,
        ModbusException,
        ModbusHandler,
        ModbusObservation,
        ModbusObserver,
        ModbusRequest,
        RegisterBank,
    },
};

struct RecordingObserver;

impl ModbusObserver for RecordingObserver {
    fn observe(&self, _observation: ModbusObservation) {}
}

fn main() {
    TransactionId::new(1);
    TransactionId::new(1).value();
    UnitId::new(1);
    UnitId::new(1).value();
    ModbusPdu::new(vec![0x03, 0x00, 0x00]);
    let pdu = ModbusPdu::new(vec![0x03, 0x00, 0x00]);
    pdu.function_code();
    pdu.data();
    pdu.as_bytes();
    pdu.clone().into_bytes();
    let mut bytes = [0_u8; MBAP_HEADER_LEN];
    bytes[5] = 6;
    bytes[6] = 0x11;
    let header = MbapHeader::parse(bytes).expect("header parses");
    header.transaction_id();
    header.unit_id();
    header.length();
    ModbusRequestFrame::new(header, pdu.clone());
    let request = ModbusRequestFrame::new(header, pdu.clone());
    request.header();
    request.pdu();
    request.into_parts();
    ModbusResponseFrame::new(TransactionId::new(1), UnitId::new(1), pdu.clone());
    let response = ModbusResponseFrame::new(TransactionId::new(1), UnitId::new(1), pdu.clone());
    response.transaction_id();
    response.unit_id();
    response.pdu();
    ModbusRequest::new(UnitId::new(1), pdu.clone());
    let handler_request = ModbusRequest::new(UnitId::new(1), pdu.clone());
    handler_request.unit_id();
    handler_request.pdu();
    ModbusCompletion::new(UnitId::new(1), pdu.clone());
    let completion = ModbusCompletion::new(UnitId::new(1), pdu.clone());
    completion.unit_id();
    completion.pdu();
    ModbusException::IllegalFunction.code();
    ModbusHandler::new();
    ModbusHandler::with_observer(Arc::new(RecordingObserver));
    ModbusAdapter::new();
    ModbusReplyContext::new(TransactionId::new(1));
    ModbusReplyContext::new(TransactionId::new(1)).transaction_id();
    ModbusFraming::with_limits(FrameLimits::default());
    RegisterBank::new();
}
