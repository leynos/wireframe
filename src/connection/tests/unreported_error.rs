//! Ownership of a protocol error that fails a streamed response.
//!
//! An actor that owns hooks reports the error itself. A prepared connection's
//! actor owns none, so it must keep the typed error for the hook owner to
//! collect exactly once; losing it would leave `handle_error` with nothing to
//! receive.

use std::{
    future::Future,
    io,
    sync::{Arc, Mutex, PoisonError},
};

use tokio_util::sync::CancellationToken;
use wireframe_testing::logger;

use crate::{
    app::Envelope,
    connection::{
        ConnectionActor,
        ConnectionChannels,
        FrameSink,
        PushSink,
        ResponseOutcome,
        UntrackedActorInit,
    },
    hooks::{ConnectionContext, CustomProtocolHooks},
    push::{PushConfigError, PushQueues},
    response::{FrameStream, Response, WireframeError},
};

/// Typed protocol error raised by the response under test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowTooLarge(usize);

/// Payload standing in for data that must not reach a diagnostic.
const SENSITIVE_SIZE: usize = 987_654_321;
/// Correlation identifier no other test installs, used to find this test's
/// own record in the process-global log.
const CORRELATION: u64 = 1_024_001;

/// Find this test's protocol error warning among the captured records.
///
/// The `log` crate is process-global, so the record is selected by the
/// correlation identifier only this test installs.
fn protocol_error_warning(log: &mut wireframe_testing::LoggerHandle) -> Option<String> {
    let correlation_field = format!("correlation=Some({CORRELATION})");
    std::iter::from_fn(|| log.pop())
        .map(|record| record.args().to_owned())
        .find(|message| {
            message.contains("protocol error ended a response")
                && message.contains(&correlation_field)
        })
}

/// Sink that accepts and discards every frame.
struct DiscardingSink;

impl FrameSink<Envelope> for DiscardingSink {
    // Discarding cannot block, so the future is returned ready rather than
    // declared `async`; a needless `async` is rejected by the project lints.
    fn send_frame(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Ok(()))
    }
}

impl PushSink<Envelope> for DiscardingSink {
    fn send_push(&mut self, _frame: Envelope) -> impl Future<Output = io::Result<()>> + Send {
        std::future::ready(Ok(()))
    }
}

/// Build the channels one actor under test owns.
fn channels() -> Result<ConnectionChannels<Envelope>, PushConfigError> {
    let (queues, handle) = PushQueues::<Envelope>::builder()
        .high_capacity(1)
        .low_capacity(1)
        .build()?;
    Ok(ConnectionChannels::new(queues, handle))
}

/// Build a response that yields one frame and then fails with `error`.
fn failing_response(error: RowTooLarge) -> Response<Envelope, RowTooLarge> {
    let stream: FrameStream<Envelope, RowTooLarge> = Box::pin(futures::stream::iter(vec![
        Ok(Envelope::new(1, None, vec![1])),
        Err(WireframeError::Protocol(error)),
    ]));
    Response::Stream(stream)
}

#[tokio::test]
async fn an_actor_without_hooks_keeps_the_error_for_one_collection() {
    let mut actor: ConnectionActor<Envelope, RowTooLarge> = ConnectionActor::new_prepared_untracked(
        channels().expect("channels should build"),
        CancellationToken::new(),
        None,
        None,
    );

    let mut log = logger();
    log.clear();
    let outcome = actor
        .install_response(
            failing_response(RowTooLarge(SENSITIVE_SIZE)),
            Some(CORRELATION),
            &mut DiscardingSink,
        )
        .await
        .expect("a protocol error is not a transport error");

    assert_eq!(outcome, ResponseOutcome::Failed);
    // A typed protocol error may carry data that does not belong in a log,
    // so the warning identifies the failed response and omits the value.
    let warning = protocol_error_warning(&mut log).expect("the failed response must warn");
    for leaked in ["987654321", "RowTooLarge"] {
        assert!(
            !warning.contains(leaked),
            "the warning must not carry the error value; captured: {warning}"
        );
    }
    assert_eq!(
        actor.take_unreported_protocol_error(),
        Some(RowTooLarge(SENSITIVE_SIZE)),
        "the actor must keep the typed error it could not report"
    );
    assert_eq!(
        actor.take_unreported_protocol_error(),
        None,
        "the error must be collected at most once"
    );
}

#[tokio::test]
async fn an_actor_with_hooks_reports_the_error_itself() {
    let reported = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&reported);
    let hooks = CustomProtocolHooks {
        handle_error: Some(Box::new(move |error: RowTooLarge, _ctx| {
            record
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(error);
        })),
        ..CustomProtocolHooks::default()
    };
    let mut actor: ConnectionActor<Envelope, RowTooLarge> =
        ConnectionActor::new_untracked(UntrackedActorInit {
            channels: channels().expect("channels should build"),
            response: None,
            shutdown: CancellationToken::new(),
            hooks: hooks.into(),
            ctx: ConnectionContext::default(),
        });

    let outcome = actor
        .install_response(failing_response(RowTooLarge(3)), None, &mut DiscardingSink)
        .await
        .expect("a protocol error is not a transport error");

    assert_eq!(outcome, ResponseOutcome::Failed);
    assert_eq!(
        *reported.lock().unwrap_or_else(PoisonError::into_inner),
        vec![RowTooLarge(3)],
        "the actor's own hooks must receive the typed error"
    );
    assert_eq!(
        actor.take_unreported_protocol_error(),
        None,
        "an error the actor reported must not be reported again"
    );
}
