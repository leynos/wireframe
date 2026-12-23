//! Unit and property tests for protocol error erasure.
//!
//! The erased value must come back as exactly the type and value that went
//! in, and the adapter must forward a recovered error to the protocol while
//! withholding one the protocol does not declare.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use futures::{StreamExt, stream};
use proptest::prelude::*;
use rstest::rstest;
use tracing_test::traced_test;

use super::{ErasedProtocol, ErasedProtocolError, erase_response_error};
use crate::{
    close::CloseMode,
    hooks::{ConnectionContext, WireframeProtocol},
    inactivity::{InactivityDecision, InactivityExpiry},
    response::{FrameStream, Response, WireframeError},
};

/// Typed protocol error used as the declared error type.
#[derive(Clone, Debug, PartialEq, Eq)]
enum QueryError {
    /// The peer cancelled the query.
    Cancelled,
    /// A row exceeded the frame budget by the recorded size.
    RowTooLarge(usize),
}

/// Errors a protocol's `handle_error` hook received, in order.
type Received = Arc<Mutex<Vec<QueryError>>>;

/// Protocol that records every typed error it is handed.
struct RecordingProtocol {
    /// Shared record of the errors the hook received.
    received: Received,
}

impl WireframeProtocol for RecordingProtocol {
    type Frame = Vec<u8>;
    type ProtocolError = QueryError;

    fn handle_error(&self, error: QueryError, _ctx: &mut ConnectionContext) {
        self.received
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(error);
    }
}

/// Protocol that answers an inactivity expiry with a frame and a re-arm.
struct ProbingProtocol;

impl WireframeProtocol for ProbingProtocol {
    type Frame = Vec<u8>;
    type ProtocolError = QueryError;

    fn on_inactivity_expired(
        &self,
        expiry: &mut InactivityExpiry<Self::Frame>,
        _ctx: &mut ConnectionContext,
    ) -> InactivityDecision {
        expiry.push_frame(b"probe".to_vec());
        InactivityDecision::Rearm
    }
}

/// The adapter is what every application installs, so a hook it left to its
/// default would be disabled for all of them: an expiry would always close.
#[test]
fn adapter_forwards_the_inactivity_expiry_to_the_protocol() {
    let adapter = ErasedProtocol::new(ProbingProtocol);
    let mut expiry = InactivityExpiry::new(std::time::Duration::from_secs(60));

    let decision = adapter.on_inactivity_expired(&mut expiry, &mut ConnectionContext::default());

    assert_eq!(decision, InactivityDecision::Rearm);
    assert_eq!(expiry.into_frames(), vec![b"probe".to_vec()]);
}

/// Build an adapter and the record its protocol appends to.
fn recording_adapter() -> (ErasedProtocol<RecordingProtocol>, Received) {
    let received = Received::default();
    let protocol = RecordingProtocol {
        received: Arc::clone(&received),
    };
    (ErasedProtocol::new(protocol), received)
}

/// Snapshot the errors recorded so far.
fn recorded(received: &Received) -> Vec<QueryError> {
    received
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

#[rstest]
#[case::unit_variant(QueryError::Cancelled)]
#[case::payload_variant(QueryError::RowTooLarge(4096))]
fn downcast_recovers_the_erased_value(#[case] error: QueryError) {
    let erased = ErasedProtocolError::new(error.clone());

    assert!(erased.is::<QueryError>());
    assert_eq!(erased.downcast_ref::<QueryError>(), Some(&error));
    assert_eq!(erased.downcast::<QueryError>().ok(), Some(error));
}

#[test]
fn downcast_to_another_type_returns_the_value_intact() {
    let erased = ErasedProtocolError::new(QueryError::RowTooLarge(9));

    let returned = erased
        .downcast::<String>()
        .expect_err("a query error is not a string");

    assert_eq!(
        returned.downcast::<QueryError>().ok(),
        Some(QueryError::RowTooLarge(9)),
        "a failed downcast must hand the original value back"
    );
}

#[test]
fn debug_and_type_name_describe_the_erased_value() {
    let erased = ErasedProtocolError::new(QueryError::RowTooLarge(9));

    assert_eq!(format!("{erased:?}"), "RowTooLarge(9)");
    assert!(
        erased.type_name().ends_with("QueryError"),
        "the type name must identify the erased type: {}",
        erased.type_name()
    );
}

#[test]
fn erasing_twice_does_not_nest() {
    let once = ErasedProtocolError::new(QueryError::Cancelled);
    let twice = ErasedProtocolError::new(once);

    assert_eq!(
        twice.downcast::<QueryError>().ok(),
        Some(QueryError::Cancelled)
    );
}

#[test]
fn unit_error_round_trips() {
    let erased = ErasedProtocolError::new(());

    assert_eq!(erased.downcast::<()>().ok(), Some(()));
}

/// Erasing a closing reply keeps its close mode and the reply it wraps.
///
/// The close wrapper carries no protocol error of its own, so erasure has to
/// recurse into the reply without dropping the mode the handler asked for.
#[rstest]
#[case::immediate(CloseMode::Immediate)]
#[case::graceful(CloseMode::graceful(Duration::from_secs(5)))]
fn erasing_a_closing_reply_keeps_its_mode(#[case] mode: CloseMode) {
    let response = Response::<Vec<u8>, QueryError>::Single(vec![b'x']).close_after(mode);

    let erased = erase_response_error(response);

    match erased {
        Response::CloseAfter { reply, mode: kept } => {
            assert_eq!(kept, mode, "the close mode must survive erasure");
            assert!(
                matches!(*reply, Response::Single(frame) if frame == vec![b'x']),
                "the wrapped reply must survive erasure"
            );
        }
        _ => panic!("erasure must keep the close wrapper"),
    }
}

#[rstest]
#[case::unit_variant(QueryError::Cancelled)]
#[case::payload_variant(QueryError::RowTooLarge(1))]
fn adapter_forwards_the_declared_error_type(#[case] error: QueryError) {
    let (adapter, received) = recording_adapter();

    adapter.handle_error(
        ErasedProtocolError::new(error.clone()),
        &mut ConnectionContext::default(),
    );

    assert_eq!(recorded(&received), vec![error]);
}

#[test]
#[traced_test]
fn adapter_withholds_an_undeclared_error_type() {
    let (adapter, received) = recording_adapter();

    adapter.handle_error(
        ErasedProtocolError::new("undeclared-value-7f3a"),
        &mut ConnectionContext::default(),
    );

    assert!(
        recorded(&received).is_empty(),
        "the protocol must not be handed an error of a type it does not declare"
    );
    assert!(
        logs_contain("handle_error skipped"),
        "the mismatch must be reported"
    );
    for type_field in ["raised_type=\"&str\"", "QueryError"] {
        assert!(
            logs_contain(type_field),
            "the mismatch warning must name both types; missing {type_field}"
        );
    }
    assert!(
        !logs_contain("undeclared-value-7f3a"),
        "the mismatch warning must name the types, never the error value"
    );
}

#[test]
fn adapter_matches_on_the_value_an_erased_handler_error_wraps() {
    let (adapter, received) = recording_adapter();
    // A handler whose error type is the erased type raises an already erased
    // value; erasing it again at registration must not hide what it wraps.
    let raised = ErasedProtocolError::new(ErasedProtocolError::new(QueryError::Cancelled));

    adapter.handle_error(raised, &mut ConnectionContext::default());

    assert_eq!(recorded(&received), vec![QueryError::Cancelled]);
}

/// Protocol that declares the erased type and so accepts every error.
struct AcceptingProtocol {
    /// `Debug` output of each error the hook received.
    received: Arc<Mutex<Vec<String>>>,
}

impl WireframeProtocol for AcceptingProtocol {
    type Frame = Vec<u8>;
    type ProtocolError = ErasedProtocolError;

    fn handle_error(&self, error: ErasedProtocolError, _ctx: &mut ConnectionContext) {
        self.received
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(format!("{error:?}"));
    }
}

#[test]
fn adapter_passes_every_error_to_a_protocol_declaring_the_erased_type() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let adapter = ErasedProtocol::new(AcceptingProtocol {
        received: Arc::clone(&received),
    });
    let mut ctx = ConnectionContext::default();

    adapter.handle_error(ErasedProtocolError::new(QueryError::Cancelled), &mut ctx);
    adapter.handle_error(ErasedProtocolError::new(7_u8), &mut ctx);

    assert_eq!(
        *received.lock().unwrap_or_else(PoisonError::into_inner),
        vec![String::from("Cancelled"), String::from("7")],
        "a protocol that declares the erased type must receive errors of every type"
    );
}

#[tokio::test]
async fn erasing_a_stream_keeps_frames_and_wraps_protocol_errors() {
    let stream: FrameStream<u8, QueryError> = stream::iter(vec![
        Ok(1),
        Err(WireframeError::Protocol(QueryError::Cancelled)),
    ])
    .boxed();

    let Response::Stream(mut erased) = erase_response_error(Response::Stream(stream)) else {
        panic!("a stream response must stay a stream");
    };

    assert!(matches!(erased.next().await, Some(Ok(1))));
    let Some(Err(WireframeError::Protocol(error))) = erased.next().await else {
        panic!("the protocol error must survive erasure as a protocol error");
    };
    assert_eq!(
        error.downcast::<QueryError>().ok(),
        Some(QueryError::Cancelled)
    );
    assert!(erased.next().await.is_none());
}

#[tokio::test]
async fn erasing_a_stream_keeps_transport_errors() {
    let stream: FrameStream<u8, QueryError> = stream::iter(vec![Err(WireframeError::from_io(
        std::io::Error::other("socket closed"),
    ))])
    .boxed();

    let Response::Stream(mut erased) = erase_response_error(Response::Stream(stream)) else {
        panic!("a stream response must stay a stream");
    };

    assert!(
        matches!(erased.next().await, Some(Err(WireframeError::Io(_)))),
        "a transport error is not a protocol error and must not be erased"
    );
}

#[test]
fn erasing_a_buffered_response_keeps_its_frames() {
    let erased = erase_response_error(Response::<u8, QueryError>::Vec(vec![1, 2]));

    assert!(matches!(erased, Response::Vec(frames) if frames == vec![1, 2]));
}

proptest! {
    /// Erasure is lossless for any value: the same type comes back equal, and
    /// a different type is refused without losing the value.
    #[test]
    fn erasure_round_trips_any_value(value in any::<(u64, String)>()) {
        let erased = ErasedProtocolError::new(value.clone());
        prop_assert_eq!(format!("{erased:?}"), format!("{value:?}"));

        let Err(refused) = erased.downcast::<u64>() else {
            return Err(TestCaseError::fail("a tuple must not downcast to u64"));
        };
        prop_assert_eq!(refused.downcast::<(u64, String)>().ok(), Some(value));
    }
}
