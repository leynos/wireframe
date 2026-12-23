//! Delivering a reply that closes its connection.
//!
//! A handler ends its own connection by returning its reply wrapped with
//! [`Response::close_after`](crate::response::Response::close_after). The
//! reply is delivered exactly as it would be unwrapped, and a graceful close
//! is recorded before delivery, with the handler's own start instant, so the
//! deadline bounds the reply and the connection stops reading inbound input
//! while it is written. An immediate close is recorded once the reply has been
//! written, because it delivers that reply in full.
//!
//! A graceful close carries a deadline, and the handler stated it when it
//! returned. The deadline therefore runs from that moment and covers the
//! reply as well as the drain behind it: a streamed reply that stops yielding
//! must not keep the connection open past the limit its handler asked for.
//! The bound is kept even when a replacement delivers an immediate close:
//! that close is applied behind the reply, but only within the earlier
//! graceful deadline, so a replaced reply cannot outlive the first route
//! call's limit.
//!
//! This lives apart from [`super::response`] so that module stays within the
//! repository's module limit.

use std::io;

use futures::Sink;
use tokio::time::Instant;

use super::{
    Dispatch,
    ResponseContext,
    response::{DeliverySpan, ReplyPayload, deliver, dispatch_after},
};
use crate::{
    app::{Envelope, codec_driver::is_reply_deadline_passed},
    close::CloseMode,
    codec::FrameCodec,
    connection::ResponseOutcome,
    hooks::ErasedProtocolError,
    message::EncodeWith,
    response::Response,
    serializer::Serializer,
};

/// The close a delivered reply applies, and the bound it must finish by.
///
/// The applied mode and the bound are separate because a replacement can
/// deliver an immediate close while an earlier route call already asked for a
/// graceful one. The reply must still be delivered inside that first deadline,
/// and the immediate close then applies behind it.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReplyClose {
    /// Close to record once the reply has been delivered, if any.
    mode: Option<CloseMode>,
    /// The instant a graceful bound must finish by, if one applies.
    expires: Option<Instant>,
}

impl ReplyClose {
    /// A close whose graceful mode supplies its own deadline from `started`.
    ///
    /// Production builds select the mode and bound together in
    /// [`effective_reply_close`](super::response::effective_reply_close); the
    /// tests use this constructor for the single-close cases.
    #[cfg(test)]
    #[must_use]
    pub(super) fn new(mode: Option<CloseMode>, started: Instant) -> Self {
        Self {
            mode,
            expires: mode.and_then(|selected| graceful_expires(selected, started)),
        }
    }

    /// A close applied after delivery, bounded by an earlier graceful deadline.
    #[must_use]
    pub(super) const fn bounded(mode: Option<CloseMode>, expires: Option<Instant>) -> Self {
        Self { mode, expires }
    }

    /// The close the reply asks for, if any.
    #[cfg(test)]
    #[must_use]
    pub(super) const fn mode(&self) -> Option<CloseMode> { self.mode }

    /// The instant a graceful close must finish by, if one applies.
    #[must_use]
    pub(super) const fn expires_at(&self) -> Option<Instant> { self.expires }
}

/// The instant `mode` must finish by, when it is graceful.
pub(super) fn graceful_expires(mode: CloseMode, started: Instant) -> Option<Instant> {
    match mode {
        CloseMode::Graceful { deadline } => Some(crate::close::deadline_from(started, deadline)),
        CloseMode::Immediate => None,
    }
}

/// Deliver `response`, then apply the close its handler asked for, if any.
///
/// With no close this is plain delivery. An immediate close has no deadline
/// of its own, so the reply is delivered and the connection closes behind it;
/// the returned [`Dispatch::Stop`] keeps the loop from serving another request
/// after it. When an earlier route call already asked for a graceful close,
/// even a delivered immediate close is bounded by that first deadline, so a
/// replacement cannot outlive the limit the connection was given. A graceful
/// close bounds the delivery by its deadline:
///
/// - a reply delivered in time is followed by a graceful close that keeps only what remains of the
///   deadline, so the whole exchange honours one limit;
/// - a reply still being delivered when the deadline passes is abandoned, and the connection closes
///   immediately. The abandoned reply may have left a partial frame on the wire, so the returned
///   [`Dispatch::Stop`] tells the loop to write nothing after it.
///
/// # Errors
///
/// Returns the transport error raised while delivering the reply, or the
/// error from recording a close the reply asked for. Either ends the
/// connection by itself.
pub(super) async fn deliver_then_close<S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    reply: ReplyDelivery,
    close: ReplyClose,
    now: Instant,
) -> io::Result<Dispatch>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    match close.expires_at() {
        Some(_) => deliver_bounded(ctx, reply, close, now).await,
        None => deliver_plain(ctx, reply, close.mode, now).await,
    }
}

/// One reply and the identifiers its delivery span records.
///
/// Grouped because they travel together and only split again at the delivery
/// call, which keeps the close boundary's argument list within the repository's
/// limit.
pub(super) struct ReplyDelivery {
    /// Identifiers the delivery span records.
    pub(super) span: DeliverySpan,
    /// Reply to write.
    pub(super) response: Response<Envelope, ErasedProtocolError>,
    /// Frames written after the reply and its terminator.
    pub(super) follow_ups: Vec<Envelope>,
}

/// Deliver a reply with no deadline, applying `mode` once it is written.
async fn deliver_plain<S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    reply: ReplyDelivery,
    mode: Option<CloseMode>,
    now: Instant,
) -> io::Result<Dispatch>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    let ReplyDelivery {
        span,
        response,
        follow_ups,
    } = reply;
    let payload = ReplyPayload {
        response,
        follow_ups,
    };
    let outcome = deliver(ctx, span, payload, None).await?;
    ctx.actor
        .close_after_reply_at(mode, now)
        .map_err(io::Error::other)?;
    // An immediate close cancels the remaining work, so nothing may be
    // dispatched after the reply it delivers. Only a graceful close returns
    // to the loop and lets its drain run.
    if matches!(mode, Some(CloseMode::Immediate)) {
        return Ok(Dispatch::Stop);
    }
    Ok(dispatch_after(outcome))
}

/// Deliver a reply bounded by a graceful deadline, escalating on expiry.
///
/// `close.mode` is applied once the reply is delivered. It may be an
/// immediate close delivered by a replacement while an earlier route call
/// asked for a graceful one; the bound is the earlier deadline, so the reply
/// still finishes within it and the immediate close applies behind it.
async fn deliver_bounded<S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    reply: ReplyDelivery,
    close: ReplyClose,
    now: Instant,
) -> io::Result<Dispatch>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    let Some(expires) = close.expires_at() else {
        return deliver_plain(ctx, reply, close.mode, now).await;
    };
    let ReplyDelivery {
        span,
        response,
        follow_ups,
    } = reply;
    // Recorded before delivery, with the handler's own start instant, so the
    // close is visible from the reply's first poll: the peer watch stops
    // reading inbound input and the deadline bounds the delivery itself.
    let window = expires.saturating_duration_since(now);
    ctx.actor
        .close_after_reply_at(Some(CloseMode::graceful(window)), now)
        .map_err(io::Error::other)?;
    if expires <= now {
        // The deadline passed before delivery began: nothing more may be
        // written. Escalate so the loop preempts rather than draining.
        escalate_to_immediate(ctx, now)?;
        return Ok(Dispatch::Stop);
    }
    let delivered = tokio::time::timeout(
        expires.saturating_duration_since(now),
        deliver(
            ctx,
            span,
            ReplyPayload {
                response,
                follow_ups,
            },
            Some(expires),
        ),
    )
    .await;
    let Some(outcome) = bounded_delivery(delivered)? else {
        escalate_to_immediate(ctx, now)?;
        return Ok(Dispatch::Stop);
    };
    if matches!(close.mode, Some(CloseMode::Immediate)) {
        // The reply finished inside the earlier graceful bound; the delivered
        // immediate close now applies behind it.
        escalate_to_immediate(ctx, now)?;
        return Ok(Dispatch::Stop);
    }
    Ok(dispatch_after(outcome))
}

/// Classify a bounded delivery: an outcome, an abandonment, or a failure.
///
/// The synchronous `before_send` hook can run past the deadline before a
/// frame reaches the transport. `send_envelope` reports that as its private
/// marker, which is the same abandonment as a delivery that timed out: the
/// frame was not written, so the close takes its expiry path.
fn bounded_delivery(
    delivered: Result<io::Result<ResponseOutcome>, tokio::time::error::Elapsed>,
) -> io::Result<Option<ResponseOutcome>> {
    match delivered {
        Ok(Ok(outcome)) => Ok(Some(outcome)),
        Ok(Err(error)) if is_reply_deadline_passed(&error) => Ok(None),
        Ok(Err(error)) => Err(error),
        Err(_elapsed) => Ok(None),
    }
}

/// Record an immediate close for a reply that will not be delivered.
///
/// The error is returned rather than logged: the connection boundary must
/// report a close it could not record instead of hiding the failure here.
fn escalate_to_immediate<S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    now: Instant,
) -> io::Result<()>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    ctx.actor
        .close_after_reply_at(Some(CloseMode::Immediate), now)
        .map_err(io::Error::other)?;
    Ok(())
}
