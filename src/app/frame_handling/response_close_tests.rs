//! The close a delivered reply applies, and the bound it must finish by.
//!
//! These cases cover the close selection, an expired graceful deadline, and a
//! `before_send` hook that runs past the reply's deadline before a ready sink
//! could accept the frame. The replacement cases live in their own module so
//! each file stays inside the repository's size limit.

use bytes::Bytes;
use tokio::time::Instant;

use super::{
    Dispatch,
    response::{DeliverySpan, effective_reply_close},
    response_close::{ReplyClose, ReplyDelivery, deliver_then_close},
    response_close_support::{CloseHarness, close_harness},
};
use crate::{
    app::{Envelope, codec_driver::FramePipeline},
    close::CloseMode,
    hooks::{CustomProtocolHooks, ErasedProtocolError},
    response::Response,
};

/// The close a delivered reply asks for wins over the handler's.
#[test]
fn a_delivered_close_wins() {
    let started = Instant::now();
    let finished = started + std::time::Duration::from_secs(1);
    let handler = Some((
        CloseMode::Immediate,
        started + std::time::Duration::from_secs(9),
    ));
    let close = effective_reply_close(
        Some(CloseMode::graceful(std::time::Duration::from_secs(5))),
        handler,
        Some(started),
        finished,
    );
    assert_eq!(
        close.mode(),
        Some(CloseMode::graceful(std::time::Duration::from_secs(5)))
    );
    assert_eq!(
        close.expires_at(),
        Some(started + std::time::Duration::from_secs(5)),
        "the delivered graceful deadline runs from the handler's start"
    );
}

/// A replacement keeps the handler's close, whatever mode it asked for.
#[rstest::rstest]
#[case::immediate(CloseMode::Immediate)]
#[case::graceful(CloseMode::graceful(std::time::Duration::from_secs(5)))]
fn a_replacement_keeps_the_handlers_close(#[case] mode: CloseMode) {
    let started = Instant::now();
    let finished = started + std::time::Duration::from_secs(1);
    let close = effective_reply_close(None, Some((mode, started)), Some(started), finished);
    assert_eq!(close.mode(), Some(mode));
    match mode {
        CloseMode::Graceful { .. } => assert_eq!(
            close.expires_at(),
            Some(started + std::time::Duration::from_secs(5)),
            "a graceful replacement keeps the handler's deadline"
        ),
        CloseMode::Immediate => assert_eq!(
            close.expires_at(),
            None,
            "an immediate close carries no deadline"
        ),
    }
}

/// With no close anywhere, delivery is plain.
#[test]
fn no_close_has_no_mode_or_bound() {
    let close = effective_reply_close(None, None, None, Instant::now());
    assert_eq!(close.mode(), None);
    assert_eq!(close.expires_at(), None);
}

/// A delivered immediate close keeps the first route call's graceful bound.
///
/// Middleware can call one route that asks for a graceful close and return a
/// second response that asks for an immediate one. The first call's deadline
/// must still bound the delivered reply; otherwise a pending stream could
/// keep the connection open past it before the immediate close applies.
#[test]
fn a_delivered_immediate_close_keeps_the_handlers_graceful_bound() {
    let started = Instant::now();
    let finished = started + std::time::Duration::from_secs(1);
    let close = effective_reply_close(
        Some(CloseMode::Immediate),
        Some((CloseMode::graceful(std::time::Duration::ZERO), started)),
        Some(started),
        finished,
    );

    assert_eq!(
        close.mode(),
        Some(CloseMode::Immediate),
        "the delivered close is applied after the reply"
    );
    assert_eq!(
        close.expires_at(),
        Some(started),
        "the first call's expired graceful deadline must bound the delivery"
    );
}

/// A bound that passed before delivery writes nothing.
///
/// The decision instant is supplied explicitly, so the expired branch is
/// reached deterministically rather than by a real-time delay. This covers
/// both a graceful close whose deadline has passed and an immediate close
/// bounded by an earlier graceful deadline; both escalate to an immediate
/// close and tell the loop to stop rather than serve another frame.
#[rstest::rstest]
#[case::graceful(false)]
#[case::bounded_immediate(true)]
#[tokio::test(start_paused = true)]
async fn an_expired_deadline_is_abandoned_before_delivery(
    #[case] applied_immediate: bool,
    #[from(close_harness)] mut harness: CloseHarness,
) {
    let started = Instant::now();
    let close = if applied_immediate {
        ReplyClose::bounded(Some(CloseMode::Immediate), Some(started))
    } else {
        ReplyClose::new(
            Some(CloseMode::graceful(std::time::Duration::from_secs(5))),
            started,
        )
    };
    let now = started + std::time::Duration::from_secs(6);
    let delivery = DeliverySpan {
        request_id: 7,
        correlation_id: Some(3),
        is_streaming: false,
    };

    let reply = ReplyDelivery {
        span: delivery,
        response: Response::Single(Envelope::new(7, Some(3), vec![b'H'])),
        follow_ups: Vec::new(),
    };
    let dispatch = {
        let mut ctx = harness.context();
        deliver_then_close(&mut ctx, reply, close, now)
            .await
            .expect("the expiry is not a transport error")
    };

    assert_eq!(
        dispatch,
        Dispatch::Stop,
        "an expired deadline must stop dispatch"
    );
    assert!(
        harness.sink.frames.is_empty(),
        "nothing may be written once the deadline has passed"
    );
    assert!(
        harness.close_control.is_aborting(),
        "the expiry must escalate to an immediate close"
    );
}

/// A close composed with follow-ups survives a replacement, in either mode.
///
/// This is the mixed-wrapper case middleware creates. The handler returns
/// `reply.close_after(mode).with_follow_ups(..)` or
/// `reply.with_follow_ups(..).close_after(mode)`, so the close sits inside a
/// follow-up wrapper; middleware then replaces the body with a plain response.
/// The close the handler asked for must still be selected, and a graceful one
/// must still be bounded from the handler's start.
#[rstest::rstest]
#[case::graceful_inside(CloseMode::graceful(std::time::Duration::from_secs(5)), true)]
#[case::graceful_outside(CloseMode::graceful(std::time::Duration::from_secs(5)), false)]
#[case::immediate_inside(CloseMode::Immediate, true)]
#[case::immediate_outside(CloseMode::Immediate, false)]
fn a_composed_close_survives_replacement(#[case] mode: CloseMode, #[case] inside: bool) {
    let started = Instant::now();
    let finished = started + std::time::Duration::from_secs(1);
    let composed: Response<Envelope, ErasedProtocolError> = if inside {
        Response::Single(Envelope::new(7, Some(3), vec![b'H']))
            .close_after(mode)
            .with_follow_ups([Envelope::new(8, Some(9), vec![b'F'])])
    } else {
        Response::Single(Envelope::new(7, Some(3), vec![b'H']))
            .with_follow_ups([Envelope::new(8, Some(9), vec![b'F'])])
            .close_after(mode)
    };
    let handler = composed.close_mode().map(|requested| (requested, started));

    let close = effective_reply_close(None, handler, Some(started), finished);

    assert_eq!(
        close.mode(),
        Some(mode),
        "the composed close must survive a middleware replacement"
    );
    let expected = match mode {
        CloseMode::Graceful { .. } => Some(started + std::time::Duration::from_secs(5)),
        CloseMode::Immediate => None,
    };
    assert_eq!(
        close.expires_at(),
        expected,
        "a graceful composed close stays bounded from the handler's start"
    );
}

/// A close composed with follow-ups bounds delivery while middleware is pending.
///
/// Middleware can hold the handler's response while it awaits a slow step. The
/// delivered value is the composition itself, so the close travels with it and
/// the graceful deadline must still be measured from the handler's start; a
/// deadline that has already passed abandons the reply before any frame.
#[rstest::rstest]
#[case::graceful(false)]
#[case::immediate(true)]
#[tokio::test(start_paused = true)]
async fn a_composed_close_bounds_a_pending_reply(
    #[case] applied_immediate: bool,
    #[from(close_harness)] mut harness: CloseHarness,
) {
    let started = Instant::now();
    let composed: Response<Envelope, ErasedProtocolError> =
        Response::Single(Envelope::new(7, Some(3), vec![b'H']))
            .with_follow_ups([Envelope::new(8, Some(9), vec![b'F'])])
            .close_after(CloseMode::graceful(std::time::Duration::from_secs(5)));
    let close = if applied_immediate {
        ReplyClose::bounded(Some(CloseMode::Immediate), Some(started))
    } else {
        ReplyClose::new(composed.close_mode(), started)
    };
    let now = started + std::time::Duration::from_secs(6);
    let delivery = DeliverySpan {
        request_id: 7,
        correlation_id: Some(3),
        is_streaming: false,
    };
    let reply = ReplyDelivery {
        span: delivery,
        response: composed,
        follow_ups: Vec::new(),
    };

    let dispatch = {
        let mut ctx = harness.context();
        deliver_then_close(&mut ctx, reply, close, now)
            .await
            .expect("an expired deadline is not a transport error")
    };

    assert_eq!(
        dispatch,
        Dispatch::Stop,
        "a pending reply past its composed deadline must stop dispatch"
    );
    assert!(
        harness.sink.frames.is_empty(),
        "no reply or follow-up frame may be written after the deadline"
    );
}

/// A hook that overruns the reply deadline writes nothing.
///
/// The graceful deadline is recorded before delivery, and the synchronous
/// `before_send` hook runs past it. A ready sink would otherwise accept the
/// frame, because the timeout polls the delivery before its timer; the send
/// boundary checks the deadline after the hook, so the frame is discarded and
/// the close escalates to an immediate one.
#[tokio::test]
async fn a_slow_hook_past_the_reply_deadline_writes_nothing() {
    let hooks: CustomProtocolHooks<Bytes, ErasedProtocolError> = CustomProtocolHooks {
        before_send: Some(Box::new(|_frame, _ctx| {
            std::thread::sleep(std::time::Duration::from_millis(50));
        })),
        ..CustomProtocolHooks::default()
    };
    let mut harness = CloseHarness::new(FramePipeline::with_hooks(None, hooks.into()));
    let started = Instant::now();
    let close = ReplyClose::new(
        Some(CloseMode::graceful(std::time::Duration::from_millis(5))),
        started,
    );
    let now = Instant::now();
    let delivery = DeliverySpan {
        request_id: 7,
        correlation_id: Some(3),
        is_streaming: false,
    };
    let reply = ReplyDelivery {
        span: delivery,
        response: Response::Single(Envelope::new(7, Some(3), vec![b'H'])),
        follow_ups: Vec::new(),
    };

    let dispatch = {
        let mut ctx = harness.context();
        deliver_then_close(&mut ctx, reply, close, now)
            .await
            .expect("a hook overrun is not a transport error")
    };

    assert_eq!(
        dispatch,
        Dispatch::Stop,
        "an overrun reply must stop dispatch"
    );
    assert!(
        harness.sink.frames.is_empty(),
        "the frame must not reach the transport after its deadline"
    );
    assert!(
        harness.close_control.is_aborting(),
        "the overrun must escalate to an immediate close"
    );
}
