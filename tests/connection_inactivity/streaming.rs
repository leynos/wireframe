//! Replies to streaming requests, and what they do to the deadline.
//!
//! A streaming handler may answer before its request body has finished
//! arriving. That reply is not activity: the peer has completed nothing. Once
//! the body has arrived in full, the reply's end is activity like any other.
//! These tests drive real connections to show the reply is attributed to its
//! own request, neither borrowing another message's completion nor costing a
//! later reply its own.

use std::time::Duration;

use tokio::{io::AsyncWriteExt, time::sleep};
use wireframe_testing::TestResult;

use crate::{
    fallible_check::check,
    fallible_check_equal::check_equal,
    inactivity_support::{Connection, PERIOD, ROUTE},
    streaming_support::{
        HANDLER_DELAY,
        STREAMING_ROUTE,
        UNREGISTERED_ROUTE,
        WHOLE_MESSAGE_AT,
        app,
        assembly_frame,
        early_replier,
    },
};

#[tokio::test(start_paused = true)]
async fn an_early_streaming_reply_cannot_borrow_an_unhandled_messages_completion() -> TestResult {
    let connection = Connection::start(app(early_replier(Duration::ZERO))?).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            // A whole message for a route with no handler completes, and
            // produces no reply cycle of its own.
            sleep(WHOLE_MESSAGE_AT).await;
            let whole = assembly_frame(UNREGISTERED_ROUTE, 1, true)?;
            peer.client.write_all(&whole).await?;
            // A streaming request starts and is answered while its body is
            // unfinished.
            sleep(HANDLER_DELAY).await;
            let unfinished = assembly_frame(STREAMING_ROUTE, 2, false)?;
            peer.client.write_all(&unfinished).await?;
            let (received, closed_at) = peer.read_until_closed().await?;

            check(!received.is_empty(), "the early reply reaches the peer")?;
            // Only the whole message was activity, so the period runs from it.
            Ok(check_equal(
                &closed_at,
                &(WHOLE_MESSAGE_AT + PERIOD),
                "closed at",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_request_parked_behind_an_early_reply_still_restarts_the_period() -> TestResult {
    let started_at = Duration::from_secs(5);
    let parked_after = Duration::from_secs(5);
    let connection = Connection::start(app(early_replier(HANDLER_DELAY))?).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            // The streaming request takes the dispatch slot and is never
            // finished.
            sleep(started_at).await;
            let unfinished = assembly_frame(STREAMING_ROUTE, 1, false)?;
            peer.client.write_all(&unfinished).await?;
            // A whole request arrives while the slot is busy, so it is parked.
            sleep(parked_after).await;
            let whole = assembly_frame(ROUTE, 2, true)?;
            peer.client.write_all(&whole).await?;
            let (_received, closed_at) = peer.read_until_closed().await?;

            // The early reply ends at `started_at + HANDLER_DELAY` and is not
            // activity. The parked request is dispatched then, and the end of
            // its own reply cycle is: the period restarts from that instant,
            // not from when the request arrived.
            Ok(check_equal(
                &closed_at,
                &(started_at + HANDLER_DELAY + PERIOD),
                "closed at",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_completed_streaming_request_makes_its_reply_activity() -> TestResult {
    let started_at = Duration::from_secs(5);
    let connection = Connection::start(app(early_replier(HANDLER_DELAY))?).await?;

    let ((), teardowns) = connection
        .run(async |peer| {
            // The streaming request arrives in full: its last frame completes
            // it.
            sleep(started_at).await;
            let complete = assembly_frame(STREAMING_ROUTE, 1, true)?;
            peer.client.write_all(&complete).await?;
            let (_received, closed_at) = peer.read_until_closed().await?;

            // The reply answers a completed message, so its end restarts the
            // period. Without that activity the period would run from the
            // request's completion at `started_at`; with it, from the reply's
            // end.
            Ok(check_equal(
                &closed_at,
                &(started_at + HANDLER_DELAY + PERIOD),
                "closed at",
            )?)
        })
        .await?;
    check_equal(&teardowns, &1, "teardown count")?;
    Ok(())
}
