//! What does, and does not, postpone an inactivity expiry.
//!
//! Most cases drive one prepared connection under a paused clock and assert
//! the exact virtual instant at which the deadline expired; the no-deadline
//! case instead asserts that no expiry occurs. The cases cover completed,
//! incomplete and malformed frames under every [`ActivityRule`], the manual
//! rule's explicit touches and disarms, a handler that outlasts the period, a
//! frame read during a blocked write, and a connection configured without a
//! deadline.
//!
//! [`ActivityRule`]: wireframe::inactivity::ActivityRule

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use rstest::rstest;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{sleep, timeout},
};
use wireframe::{
    app::{Envelope, Handler},
    inactivity::{ActivityRule, InactivityConfig, InactivityDecision, InactivityHandle},
    push::PushHandle,
};
use wireframe_testing::TestResult;

use crate::{
    fallible_check::check,
    fallible_check_equal::check_equal,
    inactivity_support::{
        Captured,
        Connection,
        InactivityApp,
        PERIOD,
        ROUTE,
        ScriptedProtocol,
        unfinished_request,
    },
    protocol_request::request_frame,
};

/// Virtual time into the connection at which each test sends its input.
const SENT_AT: Duration = Duration::from_secs(45);

/// How long the blocked-write test keeps its peer from reading.
///
/// Long enough to carry the connection past its deadline from [`SENT_AT`], and
/// shorter than the 30 second grace after which a blocked push is abandoned.
const STALLED_FOR: Duration = Duration::from_secs(20);

/// A complete frame whose payload cannot deserialize as an envelope.
///
/// The codec decodes it, so it is a physical frame; it completes no message.
const MALFORMED_FRAME: [u8; 5] = [0, 0, 0, 1, 0xff];

/// Handler that accepts a request and replies with nothing.
fn silent_handler() -> Handler<Envelope> { Arc::new(|_env: &Envelope, _| Box::pin(async {})) }

/// Handler that keeps the connection busy for `busy` before returning.
fn slow_handler(busy: Duration) -> Handler<Envelope> {
    Arc::new(move |_env: &Envelope, _| Box::pin(sleep(busy)))
}

/// Build an application whose connections expire under `rule`.
fn app(rule: ActivityRule, handler: Handler<Envelope>) -> TestResult<InactivityApp> {
    Ok(InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD).rearm_on(rule))
        .route(ROUTE, handler)?)
}

/// Bytes a test writes to the connection part-way through the period.
#[derive(Clone, Copy, Debug)]
enum Input {
    /// One complete request for the registered route.
    CompleteRequest,
    /// A request frame missing its last byte, never finished.
    UnfinishedFrame,
    /// A complete frame that does not decode as a message.
    MalformedFrame,
}

impl Input {
    /// Return the bytes this input puts on the wire.
    fn bytes(self) -> TestResult<Vec<u8>> {
        match self {
            Self::CompleteRequest => request_frame(ROUTE),
            Self::UnfinishedFrame => unfinished_request(),
            Self::MalformedFrame => Ok(MALFORMED_FRAME.to_vec()),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_that_completes_no_message_expires_after_the_period() -> TestResult {
    let connection =
        Connection::start(app(ActivityRule::CompletedMessage, silent_handler())?).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            let (received, closed_at) = peer.read_until_closed().await?;

            check_equal(&closed_at, &PERIOD, "closed at")?;
            Ok(check(
                received.is_empty(),
                "no frame is owed to an idle peer",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

/// `input` is written at [`SENT_AT`]; the connection must close at `closes_at`.
#[rstest]
#[case::a_completed_message_restarts_the_period(
    ActivityRule::CompletedMessage,
    Input::CompleteRequest,
    SENT_AT + PERIOD
)]
#[case::an_incomplete_frame_does_not_postpone_expiry(
    ActivityRule::CompletedMessage,
    Input::UnfinishedFrame,
    PERIOD
)]
#[case::a_frame_that_completes_no_message_does_not_postpone_expiry(
    ActivityRule::CompletedMessage,
    Input::MalformedFrame,
    PERIOD
)]
#[case::an_incomplete_frame_does_not_count_as_a_frame(
    ActivityRule::InboundFrame,
    Input::UnfinishedFrame,
    PERIOD
)]
#[case::a_decoded_frame_restarts_the_period_when_the_application_says_so(
    ActivityRule::InboundFrame,
    Input::MalformedFrame,
    SENT_AT + PERIOD
)]
#[case::nothing_restarts_a_manual_deadline(ActivityRule::Manual, Input::CompleteRequest, PERIOD)]
#[tokio::test(start_paused = true)]
async fn input_postpones_expiry_only_when_the_rule_counts_it(
    #[case] rule: ActivityRule,
    #[case] input: Input,
    #[case] closes_at: Duration,
) -> TestResult {
    let connection = Connection::start(app(rule, silent_handler())?).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            sleep(SENT_AT).await;
            peer.client.write_all(&input.bytes()?).await?;
            let (_received, closed_at) = peer.read_until_closed().await?;

            Ok(check_equal(&closed_at, &closes_at, "closed at")?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_handler_that_outlasts_the_period_does_not_expire_its_connection() -> TestResult {
    let busy = PERIOD * 2;
    let connection =
        Connection::start(app(ActivityRule::CompletedMessage, slow_handler(busy))?).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            sleep(SENT_AT).await;
            peer.client.write_all(&request_frame(ROUTE)?).await?;
            let (_received, closed_at) = peer.read_until_closed().await?;

            // The period restarts when the reply cycle ends, not when the
            // request arrived, so the connection gets a full period after its
            // handler returns.
            Ok(check_equal(
                &closed_at,
                &(SENT_AT + busy + PERIOD),
                "closed at",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_touch_from_another_task_restarts_a_manual_deadline() -> TestResult {
    let deadline = Captured::<InactivityHandle>::default();
    let captured = deadline.clone();
    let protocol = ScriptedProtocol::new(&[InactivityDecision::Close], None)
        .with_setup(move |_pushes, ctx| captured.set(ctx.inactivity().cloned()));
    let log = protocol.log();
    let connection =
        Connection::start(app(ActivityRule::Manual, silent_handler())?.with_protocol(protocol))
            .await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            sleep(SENT_AT).await;
            deadline.get()?.touch();
            let (_received, closed_at) = peer.read_until_closed().await?;

            check_equal(&closed_at, &(SENT_AT + PERIOD), "closed at")?;
            Ok(check_equal(
                &log.expiries(),
                &vec![PERIOD],
                "expiries the protocol observed",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_connection_without_a_deadline_is_never_closed_for_inactivity() -> TestResult {
    let connection =
        Connection::start(InactivityApp::new()?.route(ROUTE, silent_handler())?).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            // The read must stay pending for the whole quiet interval: a sleep
            // here would not notice a connection the server had already
            // closed.
            let mut byte = [0_u8; 1];
            let quiet = timeout(PERIOD * 10, peer.client.read(&mut byte)).await;
            check(quiet.is_err(), "a connection without a deadline stays open")?;
            peer.client.shutdown().await?;
            let (_received, closed_at) = peer.read_until_closed().await?;

            // Only the peer's own close ended the connection.
            Ok(check_equal(&closed_at, &(PERIOD * 10), "closed at")?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

/// When the peer sends its frame, relative to the deadline a blocked write
/// carries the connection past.
#[derive(Clone, Copy, Debug)]
enum Arrival {
    /// The frame is sent before the deadline passes.
    BeforeDeadline,
    /// The frame is sent after the deadline has passed.
    AfterDeadline,
}

/// A frame read during a blocked write is judged by when it arrived.
///
/// The stream holds one byte, so a push blocks until the peer reads, and the
/// connection reads the peer's frame while that write is pending. The frame is
/// dispatched only once the write completes, after the deadline. Sent before
/// the deadline it is activity, and the connection gets a full period from its
/// dispatch; sent after, it cannot rescue a deadline that had already passed.
#[rstest]
#[case::sent_before_the_deadline_it_counts(Arrival::BeforeDeadline, PERIOD)]
#[case::sent_after_the_deadline_it_does_not(Arrival::AfterDeadline, Duration::ZERO)]
#[tokio::test(start_paused = true)]
async fn a_frame_read_during_a_blocked_write_is_judged_by_its_arrival(
    #[case] arrival: Arrival,
    #[case] open_for: Duration,
) -> TestResult {
    let pushes = Captured::<PushHandle<Bytes>>::default();
    let captured = pushes.clone();
    let protocol = ScriptedProtocol::new(&[InactivityDecision::Close], None)
        .with_setup(move |handle, _ctx| captured.set(Some(handle.clone())));
    let connection = Connection::start_with_buffer(
        app(ActivityRule::InboundFrame, silent_handler())?.with_protocol(protocol),
        1,
    )
    .await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            sleep(SENT_AT).await;
            pushes
                .get()?
                .push_high_priority(Bytes::from_static(b"push"))
                .await?;
            if matches!(arrival, Arrival::BeforeDeadline) {
                peer.client.write_all(&MALFORMED_FRAME).await?;
            }
            // The deadline passes with the write still blocked. The stall stays
            // inside the grace a blocked push write is allowed, so it is the
            // deadline, not an abandoned write, that this test observes.
            sleep(STALLED_FOR).await;
            if matches!(arrival, Arrival::AfterDeadline) {
                peer.client.write_all(&MALFORMED_FRAME).await?;
            }
            let resumed_at = peer.elapsed();
            let (_received, closed_at) = peer.read_until_closed().await?;

            Ok(check_equal(
                &closed_at,
                &(resumed_at + open_for),
                "closed at",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}
