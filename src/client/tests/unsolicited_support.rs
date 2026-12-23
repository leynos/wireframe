//! Shared frames and routers for the routed client tests.

use std::num::NonZeroUsize;

use tokio::sync::mpsc;

use super::streaming_infra::TestStreamEnvelope;
use crate::{
    client::{InboundClass, UnsolicitedRouter},
    correlation::CorrelatableFrame,
};

/// Message identifier the test protocol uses for unsolicited frames.
pub(super) const PUSH_ID: u32 = 7;
/// Message identifier the test protocol uses for replies.
pub(super) const REPLY_ID: u32 = 1;
/// Message identifier the test protocol uses as its stream terminator.
pub(super) const TERMINATOR_ID: u32 = 0;
/// Correlation identifier used by tests with an explicitly stamped request.
pub(super) const TEST_CID: u64 = 42;

/// Build a test frame with explicit identifiers.
pub(super) fn frame(id: u32, correlation_id: Option<u64>, payload: &[u8]) -> TestStreamEnvelope {
    TestStreamEnvelope {
        id,
        correlation_id,
        payload: payload.to_vec(),
    }
}

/// Build a reply frame carrying `correlation_id`.
pub(super) fn reply(correlation_id: u64, payload: &[u8]) -> TestStreamEnvelope {
    frame(REPLY_ID, Some(correlation_id), payload)
}

/// Build an unsolicited frame with the protocol's notification identifier.
pub(super) fn push(correlation_id: Option<u64>, payload: &[u8]) -> TestStreamEnvelope {
    frame(PUSH_ID, correlation_id, payload)
}

/// Build a stream terminator with an optional correlation identifier.
pub(super) fn terminator(correlation_id: Option<u64>) -> TestStreamEnvelope {
    frame(TERMINATOR_ID, correlation_id, &[])
}

/// Build a request carrying an explicit correlation identifier.
pub(super) fn request(correlation_id: u64) -> TestStreamEnvelope {
    frame(REPLY_ID, Some(correlation_id), &[])
}

/// Build a capacity `capacity` default router and its receiver.
pub(super) fn router<P>(capacity: usize) -> (UnsolicitedRouter<P>, mpsc::Receiver<P>) {
    let non_zero = NonZeroUsize::new(capacity).expect("test capacity must be non-zero");
    UnsolicitedRouter::channel(non_zero)
}

/// Classify a frame, assigning `push_class` to messages with identifier
/// [`PUSH_ID`].
fn classify_with_push(
    packet: &TestStreamEnvelope,
    expected: u64,
    push_class: InboundClass,
) -> InboundClass {
    if packet.id == PUSH_ID {
        push_class
    } else if packet.correlation_id() == Some(expected) {
        InboundClass::Reply
    } else {
        InboundClass::Unsolicited
    }
}

/// A classifier that treats message identifier [`PUSH_ID`] as unsolicited even
/// when its correlation identifier coincides with the in-flight request.
pub(super) fn notification_classifier(packet: &TestStreamEnvelope, expected: u64) -> InboundClass {
    classify_with_push(packet, expected, InboundClass::Unsolicited)
}

/// A classifier that discards message identifier [`PUSH_ID`] even when its
/// correlation identifier coincides with the in-flight request.
pub(super) fn ignoring_push_classifier(packet: &TestStreamEnvelope, expected: u64) -> InboundClass {
    classify_with_push(packet, expected, InboundClass::Ignore)
}
