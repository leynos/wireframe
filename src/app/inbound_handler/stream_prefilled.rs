//! Delivery of a pre-filled request body to its parked streaming handler.
//!
//! A message that finished while the streaming slot was busy keeps its whole
//! assembled body. Handing it to the handler still needs the shared byte
//! account and the close-aware wait, so the offer, the bounded admission and
//! the terminal failure it produces live together here.

use std::io;

use bytes::Bytes;

use super::{
    stream_diagnostics,
    stream_handles::ChunkBudget,
    stream_terminal::{Delivery, WaitWindow, wait_until},
};
use crate::{metrics::StreamingBodyOutcome, request::AccountedBodySender};

/// One assembled body waiting to reach a parked streaming handler.
pub(super) struct PrefilledOffer {
    /// The whole assembled request body.
    pub(super) body: Bytes,
    /// Route identifier of the message, carried into diagnostics.
    pub(super) message_id: u32,
}

/// Queue a fully assembled body as the only chunk of its stream.
///
/// The sender is owned rather than borrowed: finishing this future drops it,
/// which is what closes the body, so a handler polled alongside the delivery
/// observes the end of its stream and can reply.
///
/// The queue starts empty, so the empty-queue exception admits the whole body
/// even when it exceeds the remaining aggregate budget; assembly already
/// enforced the per-message cap. The wait is still bounded, because the shared
/// byte account can hold bytes an earlier body never released, and those bytes
/// cannot be reclaimed while this call blocks the loop that would answer the
/// messages behind this one. A body that cannot be admitted becomes a terminal
/// error, so the handler learns the upload was incomplete instead of waiting
/// for a chunk that will never arrive.
pub(super) async fn deliver_prefilled(
    sender: AccountedBodySender,
    offer: PrefilledOffer,
    budget: ChunkBudget,
    window: WaitWindow<'_>,
) -> Delivery {
    let PrefilledOffer { body, message_id } = offer;
    // The admission is bounded by the same window as the handler race: once a
    // graceful close is requested its deadline governs, so an admitted body
    // is not abandoned early by the read timeout.
    tokio::select! {
        biased;
        sent = sender.clone().send_chunk(body, budget.other_retained, budget.limit) => {
            match sent {
                Ok(()) => {
                    StreamingBodyOutcome::Delivered.record();
                    Delivery::Accepted
                }
                Err(error) => {
                    stream_diagnostics::prefilled_not_delivered(message_id, error);
                    StreamingBodyOutcome::Abandoned.record();
                    Delivery::ReceiverGone
                }
            }
        }
        () = wait_until(window) => {
            refuse_prefilled(&sender, message_id).await;
            Delivery::TimedOut
        }
    }
}

/// Report a body the connection could not retain, and fail it terminally.
///
/// Without the terminal error the handler would wait for a chunk that will
/// never arrive, because the whole body was refused rather than split.
pub(super) async fn refuse_prefilled(sender: &AccountedBodySender, message_id: u32) {
    stream_diagnostics::prefilled_not_admitted(message_id);
    StreamingBodyOutcome::AdmissionTimeout.record();
    let error = io::Error::other("request body could not be retained within the connection budget");
    if let Err(closed) = sender.clone().send_terminal(error).await {
        stream_diagnostics::prefilled_failure_not_delivered(message_id, closed);
        StreamingBodyOutcome::Abandoned.record();
    }
}
