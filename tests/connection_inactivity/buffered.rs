//! Requests buffered while a connection is busy, judged by when they arrived.
//!
//! A connection reads at most one frame ahead while it fails a body, runs a
//! parked handler, or writes an expiry's frame. Each of those can outlast the
//! deadline. These tests show that the buffered request is dispatched first
//! when the peer sent it before the deadline, and that the expiry is delivered
//! first when it did not, so a late request can never re-arm a deadline that
//! had already passed.

use std::{sync::Arc, time::Duration};

use rstest::rstest;
use tokio::{io::AsyncWriteExt, time::sleep};
use wireframe::{
    app::{Envelope, Handler, StreamingHandler},
    inactivity::{ActivityRule, InactivityConfig, InactivityDecision, InactivityHandle},
    message_assembler::{FrameSequence, MessageKey},
    request::{RequestBodyStream, RequestParts},
    serializer::{BincodeSerializer, Serializer},
    test_helpers::{TestAssembler, continuation_frame_payload},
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
        wire_frame,
    },
    streaming_support::{
        HANDLER_DELAY,
        STREAMING_ROUTE,
        app,
        assembly_frame,
        early_replier,
        long_lived_assemblies,
    },
};

/// Chunks the body channel holds before the next one stalls.
pub(super) const CHANNEL_CAPACITY: u32 = 16;

/// Streaming handler that holds its body without reading it or answering.
///
/// Its body channel fills, so a later chunk cannot be admitted and the body
/// stalls until the connection gives up on it.
pub(super) fn stalled_handler() -> StreamingHandler {
    Arc::new(|_parts: RequestParts, body: RequestBodyStream, _| {
        Box::pin(async move {
            let _unread = body;
            std::future::pending::<()>().await;
            None
        })
    })
}

/// Encode a non-final continuation frame for the streaming route.
pub(super) fn continuation_frame(key: u64, sequence: u32) -> TestResult<Vec<u8>> {
    let payload = continuation_frame_payload(
        MessageKey(key),
        FrameSequence::from(sequence),
        b"more",
        false,
    )?;
    let envelope = Envelope::new(STREAMING_ROUTE, Some(7), payload);
    wire_frame(&BincodeSerializer.serialize(&envelope)?)
}

/// A whole request arrives while the connection is failing a stalled body.
///
/// The body stalls once its channel is full, and failing it waits on a handler
/// that never answers. That wait starts before the deadline and ends after it,
/// so the step that began it holds a clock reading the deadline has since
/// passed. The request buffered during the wait is judged by when it arrived:
/// sent before the deadline it re-arms the deadline when it is dispatched, and
/// sent after it the expiry is delivered first.
#[rstest]
#[case::sent_before_the_deadline_it_restarts_the_period(Duration::from_secs(50), true)]
#[case::sent_after_the_deadline_the_expiry_is_delivered(Duration::from_secs(65), false)]
#[tokio::test(start_paused = true)]
async fn a_request_buffered_while_a_stalled_body_is_failed_is_judged_by_its_arrival(
    #[case] request_at: Duration,
    #[case] restarts_the_period: bool,
) -> TestResult {
    // The wait for a failed body's handler is the read timeout, set long
    // enough here for that wait to span the deadline.
    let app = app(stalled_handler())?.read_timeout_ms(40_000);
    let connection = Connection::start(app).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            // The first frame and fifteen continuations fill the channel; the
            // sixteenth continuation cannot be admitted, and nothing else is
            // sent, so the connection buffers no frame of this body.
            peer.client
                .write_all(&assembly_frame(STREAMING_ROUTE, 1, false)?)
                .await?;
            for sequence in 1..=CHANNEL_CAPACITY {
                peer.client
                    .write_all(&continuation_frame(1, sequence)?)
                    .await?;
            }
            sleep(request_at).await;
            peer.client
                .write_all(&assembly_frame(ROUTE, 2, true)?)
                .await?;
            let (_received, closed_at) = peer.read_until_closed().await?;

            // The stalled body is failed thirty seconds after it stalls, and
            // its handler is waited on for forty more, so the step ends after
            // the deadline and well before a restarted period would.
            check_equal(
                &(closed_at >= PERIOD * 2),
                &restarts_the_period,
                "whether the buffered request restarted the period",
            )?;
            Ok(check(
                closed_at > PERIOD,
                "the body's failure spans the deadline",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

/// Route whose handler re-arms the connection's deadline when it runs.
const TOUCHING_ROUTE: u32 = 3;

/// Handler that keeps the connection busy for `busy` before returning.
fn slow_handler(busy: Duration) -> Handler<Envelope> {
    Arc::new(move |_env: &Envelope, _| Box::pin(sleep(busy)))
}

/// Handler that re-arms the deadline it was given, as an application would.
fn touching_handler(deadline: Captured<InactivityHandle>) -> Handler<Envelope> {
    Arc::new(move |_env: &Envelope, _| {
        let captured = deadline.clone();
        Box::pin(async move {
            if let Ok(handle) = captured.get() {
                handle.touch();
            }
        })
    })
}

/// A request arrives while a parked request's handler runs across the deadline.
///
/// Only the application re-arms this deadline, and the request that arrives
/// would do so if it were dispatched. It is buffered while the parked handler
/// runs. Sent before the deadline it is dispatched and re-arms the deadline;
/// sent after it, the expiry is delivered first and the request never runs.
#[rstest]
#[case::sent_before_the_deadline_it_is_dispatched(Duration::from_secs(45), true)]
#[case::sent_after_the_deadline_the_expiry_comes_first(Duration::from_secs(65), false)]
#[tokio::test(start_paused = true)]
async fn a_request_buffered_while_a_parked_handler_runs_is_judged_by_its_arrival(
    #[case] touching_request_after: Duration,
    #[case] is_dispatched: bool,
) -> TestResult {
    let parked_for = Duration::from_secs(50);
    let deadline = Captured::<InactivityHandle>::default();
    let captured = deadline.clone();
    let protocol = ScriptedProtocol::new(&[InactivityDecision::Close], None)
        .with_setup(move |_pushes, ctx| captured.set(ctx.inactivity().cloned()));
    let log = protocol.log();
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(PERIOD).rearm_on(ActivityRule::Manual))
        .with_message_assembler(TestAssembler)
        .message_assembly(long_lived_assemblies())
        .streaming_route(STREAMING_ROUTE, early_replier(HANDLER_DELAY))?
        .route(ROUTE, slow_handler(parked_for))?
        .route(TOUCHING_ROUTE, touching_handler(deadline))?
        .with_protocol(protocol);
    let connection = Connection::start(app).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            // An unfinished streaming request takes the slot, and a whole
            // request is parked behind it.
            peer.client
                .write_all(&assembly_frame(STREAMING_ROUTE, 1, false)?)
                .await?;
            peer.client
                .write_all(&assembly_frame(ROUTE, 2, true)?)
                .await?;
            // The streaming handler answers after `HANDLER_DELAY`; the parked
            // request then runs for `parked_for`, across the deadline at
            // `PERIOD`.
            let drained_at = HANDLER_DELAY + parked_for;
            sleep(touching_request_after).await;
            peer.client
                .write_all(&assembly_frame(TOUCHING_ROUTE, 3, true)?)
                .await?;
            let (_received, closed_at) = peer.read_until_closed().await?;

            let expected = if is_dispatched {
                drained_at + PERIOD
            } else {
                drained_at
            };
            check_equal(&closed_at, &expected, "closed at")?;
            Ok(check_equal(
                &log.expiries().len(),
                &1,
                "expiries the protocol observed",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

/// Streaming handler that ends after `delay` without reading or answering.
fn silent_early_finisher(delay: Duration) -> StreamingHandler {
    Arc::new(move |_parts: RequestParts, _body: RequestBodyStream, _| {
        Box::pin(async move {
            sleep(delay).await;
            None
        })
    })
}

/// A request arrives while a re-arming expiry's frame is being written.
///
/// A parked handler runs across the first deadline, so the expiry is delivered
/// when it returns. The protocol re-arms and queues a frame too large for the
/// stream's buffer, and the peer is not reading, so the write outlasts the
/// period it has just re-armed. The request buffered during the write would
/// re-arm the deadline if dispatched. Sent before the re-armed deadline it is
/// dispatched; sent after it, the second expiry is delivered first and the
/// request never runs.
///
/// The period is shorter than the thirty seconds a blocked push write is
/// allowed, which is what lets one write span a whole period.
#[rstest]
#[case::sent_before_the_rearmed_deadline_it_is_dispatched(
    Duration::from_secs(22),
    Duration::from_secs(6),
    true
)]
#[case::sent_after_the_rearmed_deadline_the_expiry_comes_first(
    Duration::from_secs(26),
    Duration::from_secs(2),
    false
)]
#[tokio::test(start_paused = true)]
async fn a_request_buffered_while_an_expiry_frame_is_written_is_judged_by_its_arrival(
    #[case] touching_request_at: Duration,
    #[case] reads_after: Duration,
    #[case] is_dispatched: bool,
) -> TestResult {
    // Larger than the stream's buffer, so writing it needs the peer to read.
    static NOTICE: [u8; 900] = [0x5a; 900];
    let period = Duration::from_secs(10);
    let stream_ends_at = Duration::from_secs(2);
    let parked_for = Duration::from_secs(12);
    // Both cases start reading at the same instant, after the re-armed
    // deadline.
    let reads_at = touching_request_at + reads_after;
    let deadline = Captured::<InactivityHandle>::default();
    let captured = deadline.clone();
    let protocol = ScriptedProtocol::new(
        &[InactivityDecision::Rearm, InactivityDecision::Close],
        Some(&NOTICE),
    )
    .with_setup(move |_pushes, ctx| captured.set(ctx.inactivity().cloned()));
    let log = protocol.log();
    let app = InactivityApp::new()?
        .inactivity(InactivityConfig::new(period).rearm_on(ActivityRule::Manual))
        .with_message_assembler(TestAssembler)
        .message_assembly(long_lived_assemblies())
        .streaming_route(STREAMING_ROUTE, silent_early_finisher(stream_ends_at))?
        .route(ROUTE, slow_handler(parked_for))?
        .route(TOUCHING_ROUTE, touching_handler(deadline))?
        .with_protocol(protocol);
    // The buffer holds a handler's reply but not the notice.
    let connection = Connection::start_with_buffer(app, 256).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            peer.client
                .write_all(&assembly_frame(STREAMING_ROUTE, 1, false)?)
                .await?;
            peer.client
                .write_all(&assembly_frame(ROUTE, 2, true)?)
                .await?;
            // The parked request runs from `stream_ends_at` for `parked_for`,
            // across the first deadline. The first expiry is delivered when it
            // returns and re-arms the deadline for one more period from then.
            let rearmed_deadline = stream_ends_at + parked_for + period;
            sleep(touching_request_at).await;
            peer.client
                .write_all(&assembly_frame(TOUCHING_ROUTE, 3, true)?)
                .await?;
            // The peer starts reading only after the re-armed deadline has
            // passed.
            sleep(reads_after).await;
            let (_received, closed_at) = peer.read_until_closed().await?;

            check(
                rearmed_deadline < reads_at,
                "the write outlasts the re-armed period",
            )?;
            let expected = if is_dispatched {
                reads_at + period
            } else {
                reads_at
            };
            check_equal(&closed_at, &expected, "closed at")?;
            check_equal(
                &log.expiries().first().copied(),
                &Some(stream_ends_at + parked_for),
                "idle time the first expiry reported",
            )?;
            Ok(check_equal(
                &log.expiries().len(),
                &2,
                "expiries the protocol observed",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}
