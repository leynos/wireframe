//! Discarding a Hotline toy constructor or accessor must be rejected.
//!
//! The toy's newtypes, payload, frames, header, handshake, handler, adapter,
//! framing and server entry point expose value-returning functions that are
//! `#[must_use]`, so discarding any of them must warn.
#![deny(unused_must_use)]

use wireframe::adapter::FrameLimits;
use wireframe_toys::hotline::{
    adapter::{HotlineAdapter, HotlineReplyContext, HotlineState},
    frame::{
        HotlinePayload,
        HotlineRequestFrame,
        HotlineResponseFrame,
        ParameterSize,
        ReplyStatus,
        TransactionHeader,
        TransactionId,
        TransactionType,
        TRANSACTION_LOGIN,
    },
    framing::HotlineFraming,
    handshake::HotlineHandshake,
    handler::{HotlineCompletion, HotlineHandler, HotlineRequest},
    server::hotline_toy,
};

fn main() {
    TransactionId::new(1);
    TransactionType::new(107);
    ParameterSize::new(2);
    ReplyStatus::new(0);
    let payload = HotlinePayload::new(vec![0, 0]);
    payload.as_bytes();
    HotlinePayload::empty();
    let header = TransactionHeader::request(
        TRANSACTION_LOGIN,
        TransactionId::new(1),
        ParameterSize::new(2),
        ParameterSize::new(2),
    );
    header.flags();
    header.is_reply();
    header.transaction_type();
    header.transaction_id();
    header.error_code();
    header.total_size();
    header.data_size();
    let request = HotlineRequestFrame::new(header, payload.clone());
    request.header();
    request.payload();
    let response = HotlineResponseFrame::direct_reply(
        TransactionId::new(1),
        ReplyStatus::SUCCESS,
        payload.clone(),
    )
    .expect("empty payload fits");
    response.header();
    response.payload();
    response.into_parts();
    HotlineResponseFrame::notification(TRANSACTION_LOGIN, TransactionId::new(1), payload.clone())
        .expect("empty payload fits")
        .into_parts();
    HotlineHandshake::normal();
    let handler_request = HotlineRequest::new(TRANSACTION_LOGIN, payload.clone());
    handler_request.transaction_type();
    handler_request.payload();
    HotlineCompletion::new(ReplyStatus::SUCCESS, Vec::new());
    HotlineCompletion::success();
    HotlineCompletion::error("unsupported").status();
    HotlineCompletion::success().fields();
    HotlineHandler::new();
    HotlineAdapter::new();
    HotlineReplyContext::new(TransactionId::new(1)).transaction_id();
    HotlineState::default().notifications_issued();
    payload.into_bytes();
    HotlineFraming::with_limits(FrameLimits::default());
    hotline_toy();
}
