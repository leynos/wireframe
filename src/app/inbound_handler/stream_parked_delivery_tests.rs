//! Pre-filled body delivery against the parked queue.
//!
//! A completed message reaches its streaming handler as a one-chunk body. The
//! delivery and the handler share one wait, the shared byte account bounds the
//! admission, and a close may extend the wait to its own deadline.

use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt;
use tokio::time::Instant;
use tracing_test::traced_test;

use super::{
    super::{PrefilledOffer, deliver_prefilled, parked_reply},
    PARKED_MESSAGE_ID,
};
use crate::{
    app::inbound_handler::{
        stream_active::HandlerFuture,
        stream_handles::ChunkBudget,
        stream_terminal::{HandlerWait, UnsettledDelivery, WaitWindow, race_delivery},
    },
    close::{CloseControl, CloseMode},
    metrics::StreamingBodyOutcome,
    request::{QueuedBytes, accounted_body_channel},
};

/// Bytes an earlier body never released must not block a pre-filled body.
///
/// The warning is asserted as well as the failure the handler observes: the
/// handler sees only that its body was cut short, while the event names the
/// connection budget as the cause.
#[traced_test]
#[tokio::test(start_paused = true)]
async fn an_unaffordable_prefilled_body_becomes_a_terminal_error() {
    let queued = QueuedBytes::new();
    let (holder, _held_body) = accounted_body_channel(1, queued.clone());
    holder
        .send_chunk(Bytes::from_static(b"held"), 0, usize::MAX)
        .await
        .expect("an empty queue admits one chunk");
    let (sender, mut body) = accounted_body_channel(1, queued);

    let offer = PrefilledOffer {
        body: Bytes::from_static(b"abcd"),
        message_id: PARKED_MESSAGE_ID,
    };
    let close = CloseControl::new();
    let window = WaitWindow {
        deadline: deadline(),
        close: &close,
    };
    deliver_prefilled(sender, offer, tight_budget(), window).await;

    let item = body
        .next()
        .await
        .expect("the handler must observe the abandoned body");
    assert!(
        item.is_err(),
        "a body that cannot be admitted must fail, not queue silently"
    );
    logs_assert(|lines: &[&str]| {
        lines
            .iter()
            .any(|line| {
                line.contains("pre-filled request body was not admitted")
                    && line.contains("admission_timeout")
            })
            .then_some(())
            .ok_or_else(|| "the refused pre-filled body is not reported".to_owned())
    });
}

#[tokio::test(start_paused = true)]
async fn an_affordable_prefilled_body_arrives_whole() {
    let (sender, mut body) = accounted_body_channel(1, QueuedBytes::new());

    let offer = PrefilledOffer {
        body: Bytes::from_static(b"abcd"),
        message_id: PARKED_MESSAGE_ID,
    };
    let close = CloseControl::new();
    let window = WaitWindow {
        deadline: deadline(),
        close: &close,
    };
    deliver_prefilled(sender, offer, tight_budget(), window).await;

    let item = body
        .next()
        .await
        .expect("the assembled body should arrive as one chunk");
    assert_eq!(
        item.expect("the chunk is not an error").as_ref(),
        b"abcd",
        "the whole body should be delivered in one chunk"
    );
}

/// A parked handler that never completes must not hold the connection open.
///
/// The reply is awaited while parked messages drain, which happens during
/// end-of-connection teardown. Without a bound, one unresponsive handler kept
/// the connection from closing and its resources allocated.
#[traced_test]
#[tokio::test(start_paused = true)]
async fn an_unresponsive_prefilled_handler_is_bounded_by_the_wait() {
    let payload = parked_reply(HandlerWait::Deadline, 7);

    assert_eq!(
        payload, None,
        "an elapsed reply wait must be treated as no reply"
    );
    logs_assert(|lines: &[&str]| {
        lines
            .iter()
            .any(|line| line.contains("streaming handler exceeded the connection wait"))
            .then_some(())
            .ok_or_else(|| "abandoned handler was not reported".to_owned())
    });
}

#[tokio::test(start_paused = true)]
async fn a_completed_prefilled_handler_reply_is_returned() {
    let reply = HandlerWait::Replied(Some(Bytes::from_static(b"reply")));

    assert_eq!(
        parked_reply(reply, 7).as_deref(),
        Some(b"reply".as_slice()),
        "a reply produced within the wait must still be forwarded"
    );
}

/// A parked handler is polled while its body waits for admission.
///
/// The handler can be the only thing that frees the account the delivery waits
/// on: here it drops a stream an earlier body retained, and the pre-filled body
/// is then admitted instead of timing out. Awaiting the delivery on its own
/// would deadlock on capacity only the handler can release.
#[tokio::test(start_paused = true)]
async fn a_parked_handler_frees_the_capacity_its_body_waits_for() {
    let queued = QueuedBytes::new();
    let (holder, mut held) = accounted_body_channel(1, queued.clone());
    holder
        .send_chunk(Bytes::from_static(b"held"), 0, usize::MAX)
        .await
        .expect("an empty queue admits one chunk");
    let (sender, mut body) = accounted_body_channel(1, queued);

    let mut response: HandlerFuture = Box::pin(async move {
        // Reading the held chunk releases the bytes the delivery waits for.
        let _released = held.next().await;
        let mut received = Vec::new();
        while let Some(chunk) = body.next().await {
            received.extend_from_slice(&chunk.ok()?);
        }
        Some(Bytes::from(received))
    });

    let offer = PrefilledOffer {
        body: Bytes::from_static(b"abcd"),
        message_id: PARKED_MESSAGE_ID,
    };
    let deadline = deadline();
    let close = CloseControl::new();
    let window = WaitWindow {
        deadline,
        close: &close,
    };
    let settled = race_delivery(
        window,
        deliver_prefilled(sender, offer, tight_budget(), window),
        &mut response,
        UnsettledDelivery::counted(StreamingBodyOutcome::Abandoned),
    )
    .await;

    assert_eq!(
        settled,
        HandlerWait::Replied(Some(Bytes::from_static(b"abcd"))),
        "the handler freed room, so the whole body should reach it"
    );
}

/// A recorded graceful close replaces the read timeout for a parked handler.
///
/// The pre-filled handler was admitted before the close, so it may use what
/// remains of the close window even though the ordinary read wait is shorter.
/// The reply arrives after that ordinary wait and must still be forwarded.
#[tokio::test(start_paused = true)]
async fn a_graceful_close_extends_a_prefilled_handler_wait() {
    let queued = QueuedBytes::new();
    let (sender, mut body) = accounted_body_channel(1, queued);
    let mut response: HandlerFuture = Box::pin(async move {
        while let Some(_chunk) = body.next().await {}
        tokio::time::sleep(Duration::from_millis(200)).await;
        Some(Bytes::from_static(b"late"))
    });
    let close = CloseControl::new();
    close.attach();
    close
        .request(CloseMode::graceful(Duration::from_secs(5)))
        .expect("the attached control accepts a close");
    let offer = PrefilledOffer {
        body: Bytes::from_static(b"body"),
        message_id: PARKED_MESSAGE_ID,
    };
    let deadline = Instant::now() + Duration::from_millis(100);
    let budget = ChunkBudget {
        other_retained: 0,
        limit: usize::MAX,
    };
    let window = WaitWindow {
        deadline,
        close: &close,
    };
    let settled = race_delivery(
        window,
        deliver_prefilled(sender, offer, budget, window),
        &mut response,
        UnsettledDelivery::counted(StreamingBodyOutcome::Abandoned),
    )
    .await;

    assert_eq!(
        settled,
        HandlerWait::Replied(Some(Bytes::from_static(b"late"))),
        "the close window, not the read timeout, bounds an admitted handler"
    );
}

/// A recorded graceful close extends a blocked admission past the read wait.
///
/// The shared byte account is held by an earlier body until the handler frees
/// it after the ordinary read wait. Without the close-aware window the
/// delivery times out first and the body is abandoned.
#[tokio::test(start_paused = true)]
async fn a_close_window_extends_a_blocked_admission() {
    let queued = QueuedBytes::new();
    let (holder, mut held) = accounted_body_channel(1, queued.clone());
    holder
        .send_chunk(Bytes::from_static(b"held"), 0, usize::MAX)
        .await
        .expect("an empty queue admits one chunk");
    let (sender, mut body) = accounted_body_channel(1, queued);

    let mut response: HandlerFuture = Box::pin(async move {
        // Free the account after the ordinary read wait has passed.
        tokio::time::sleep(Duration::from_millis(150)).await;
        let released = held.next().await;
        drop(released);
        let mut received = Vec::new();
        while let Some(chunk) = body.next().await {
            received.extend_from_slice(&chunk.ok()?);
        }
        Some(Bytes::from(received))
    });

    let close = CloseControl::new();
    close.attach();
    close
        .request(CloseMode::graceful(Duration::from_secs(5)))
        .expect("the attached control accepts a close");
    let window = WaitWindow {
        deadline: Instant::now() + Duration::from_millis(50),
        close: &close,
    };
    let offer = PrefilledOffer {
        body: Bytes::from_static(b"abcd"),
        message_id: PARKED_MESSAGE_ID,
    };
    let budget = ChunkBudget {
        other_retained: 0,
        limit: 6,
    };
    let settled = race_delivery(
        window,
        deliver_prefilled(sender, offer, budget, window),
        &mut response,
        UnsettledDelivery::counted(StreamingBodyOutcome::Abandoned),
    )
    .await;

    assert_eq!(
        settled,
        HandlerWait::Replied(Some(Bytes::from_static(b"abcd"))),
        "the close window must let a blocked admission finish"
    );
}

/// A recorded graceful close still expires a blocked admission at its deadline.
///
/// The shared account is never released, so the admission cannot finish. The
/// ordinary read wait is shorter than the close; the exchange must last until
/// the close deadline and then abandon the body there rather than at the read
/// timeout.
#[tokio::test(start_paused = true)]
async fn a_close_deadline_expires_a_blocked_admission() {
    let queued = QueuedBytes::new();
    let (holder, _held) = accounted_body_channel(1, queued.clone());
    holder
        .send_chunk(Bytes::from_static(b"held"), 0, usize::MAX)
        .await
        .expect("an empty queue admits one chunk");
    let (sender, _body) = accounted_body_channel(1, queued);

    let mut response: HandlerFuture = Box::pin(std::future::pending());
    let close = CloseControl::new();
    close.attach();
    close
        .request(CloseMode::graceful(Duration::from_millis(100)))
        .expect("the attached control accepts a close");
    let expires = close
        .drain_deadline()
        .expect("the close records its deadline");
    let window = WaitWindow {
        deadline: Instant::now() + wait(),
        close: &close,
    };
    let offer = PrefilledOffer {
        body: Bytes::from_static(b"abcd"),
        message_id: PARKED_MESSAGE_ID,
    };
    let settled = race_delivery(
        window,
        deliver_prefilled(sender, offer, tight_budget(), window),
        &mut response,
        UnsettledDelivery::counted(StreamingBodyOutcome::Abandoned),
    )
    .await;

    assert_eq!(
        settled,
        HandlerWait::Deadline,
        "the close deadline must end the blocked admission"
    );
    assert!(
        Instant::now() >= expires,
        "the close deadline, not the shorter read wait, must bound the admission"
    );
}

/// The deadline one delivery and its handler share.
fn deadline() -> Instant { Instant::now() + wait() }

/// Allow less room than four body bytes plus the held ones need.
fn tight_budget() -> ChunkBudget {
    ChunkBudget {
        other_retained: 0,
        limit: 6,
    }
}

/// Bound used by the pre-filled delivery tests.
fn wait() -> Duration { Duration::from_millis(50) }
