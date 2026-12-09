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
//!
//! This lives apart from [`super::response`] so that module stays within the
//! repository's module limit.

use std::io;

use futures::Sink;
use log::warn;
use tokio::time::Instant;

use super::{
    Dispatch,
    ResponseContext,
    response::{DeliverySpan, deliver, dispatch_after},
};
use crate::{
    app::Envelope,
    close::CloseMode,
    codec::FrameCodec,
    hooks::ErasedProtocolError,
    message::EncodeWith,
    response::Response,
    serializer::Serializer,
};

/// The close a delivered reply asks for, and when its deadline started.
///
/// Grouped because the two travel together: the instant is the handler's
/// return, and it means nothing without the mode that started a deadline.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReplyClose {
    /// Close the handler asked for, if any.
    mode: Option<CloseMode>,
    /// When the handler returned; a graceful deadline runs from here.
    started: Instant,
}

impl ReplyClose {
    /// Pair a requested close with the instant the handler returned.
    #[must_use]
    pub(super) const fn new(mode: Option<CloseMode>, started: Instant) -> Self {
        Self { mode, started }
    }

    /// The close the reply asks for, if any.
    #[cfg(test)]
    #[must_use]
    pub(super) const fn mode(&self) -> Option<CloseMode> { self.mode }

    /// The instant any graceful deadline runs from.
    #[cfg(test)]
    #[must_use]
    pub(super) const fn started(&self) -> Instant { self.started }
}

/// Deliver `response`, then apply the close its handler asked for, if any.
///
/// With no close this is plain delivery. An immediate close has no deadline,
/// so the reply is delivered in full and the connection closes behind it. A
/// graceful close bounds the delivery by its deadline:
///
/// - a reply delivered in time is followed by a graceful close that keeps only what remains of the
///   deadline, so the whole exchange honours one limit;
/// - a reply still being delivered when the deadline passes is abandoned, and the connection closes
///   immediately. The abandoned reply may have left a partial frame on the wire, so the returned
///   [`Dispatch::Stop`] tells the loop to write nothing after it.
///
/// # Errors
///
/// Returns the transport error raised while delivering the reply. No close is
/// recorded then: the error ends the connection by itself.
pub(super) async fn deliver_then_close<S, K, F>(
    ctx: &mut ResponseContext<'_, S, K, F>,
    delivery: DeliverySpan,
    response: Response<Envelope, ErasedProtocolError>,
    close: ReplyClose,
) -> io::Result<Dispatch>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin + Send,
    F: FrameCodec,
    Envelope: EncodeWith<S>,
{
    let ReplyClose { mode, started } = close;
    let Some(CloseMode::Graceful { deadline }) = mode else {
        let outcome = deliver(ctx, delivery, response).await?;
        if let Err(error) = ctx.actor.close_after_reply(mode) {
            warn!("the delivered reply's close could not be recorded: {error}");
            return Ok(Dispatch::Stop);
        }
        return Ok(dispatch_after(outcome));
    };
    let expires = crate::close::deadline_from(started, deadline);
    // Recorded before delivery, with the handler's own start instant, so the
    // close is visible from the reply's first poll: the peer watch stops
    // reading inbound input and the deadline bounds the delivery itself.
    let window = deadline.saturating_sub(started.elapsed());
    if let Err(error) = ctx
        .actor
        .close_after_reply(Some(CloseMode::graceful(window)))
    {
        warn!("the reply's close could not be recorded: {error}");
        return Ok(Dispatch::Stop);
    }
    let now = Instant::now();
    if expires <= now {
        // The deadline passed before delivery began: nothing more may be
        // written. Escalate so the loop preempts rather than draining.
        if let Err(error) = ctx.actor.close_after_reply(Some(CloseMode::Immediate)) {
            warn!("the expired reply's close could not be recorded: {error}");
        }
        return Ok(Dispatch::Stop);
    }
    let delivered = tokio::time::timeout(
        expires.saturating_duration_since(now),
        deliver(ctx, delivery, response),
    )
    .await;
    let Ok(outcome) = delivered else {
        if let Err(error) = ctx.actor.close_after_reply(Some(CloseMode::Immediate)) {
            warn!("the abandoned reply's close could not be recorded: {error}");
        }
        return Ok(Dispatch::Stop);
    };
    Ok(dispatch_after(outcome?))
}
