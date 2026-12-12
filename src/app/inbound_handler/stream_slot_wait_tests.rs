//! Handler-wait outcomes and the graceful-close window.
//!
//! The slot's teardown wait reports whether the handler replied, stayed
//! silent, or outlived its bound. A recorded graceful close replaces that
//! bound with its own deadline, so an admitted handler may finish inside the
//! window its closer asked for.

use std::{future, sync::Arc, time::Duration};

use bytes::Bytes;
use rstest::rstest;

use super::short_wait;
use crate::{
    app::inbound_handler::{
        stream_active::HandlerFuture,
        stream_terminal::{HandlerWait, await_handler},
    },
    close::{CloseControl, CloseMode},
};

/// A handler that finishes normally reports its own outcome, not a deadline.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_handler_reply_is_reported_as_replied() {
    let mut handler: HandlerFuture = Box::pin(async { Some(Bytes::from_static(b"reply")) });
    let close = CloseControl::new();

    let outcome = await_handler(Duration::from_secs(1), &close, &mut handler).await;

    assert_eq!(
        outcome,
        HandlerWait::Replied(Some(Bytes::from_static(b"reply"))),
        "a completed handler must not be reported as a deadline"
    );
}

/// A deliberate silence is distinct from the handler outliving the wait.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_handler_without_a_reply_is_reported_as_replied() {
    let mut handler: HandlerFuture = Box::pin(async { None });
    let close = CloseControl::new();

    let outcome = await_handler(Duration::from_secs(1), &close, &mut handler).await;

    assert_eq!(
        outcome,
        HandlerWait::Replied(None),
        "choosing not to reply must not look like a deadline"
    );
}

/// A handler that never finishes must be reported as a deadline.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_handler_outliving_the_wait_is_reported_as_a_deadline(short_wait: Duration) {
    let mut handler: HandlerFuture = Box::pin(future::pending());
    let close = CloseControl::new();

    let outcome = await_handler(short_wait, &close, &mut handler).await;

    assert_eq!(
        outcome,
        HandlerWait::Deadline,
        "a hung handler must be observable as a deadline"
    );
}

/// A graceful close lets an admitted handler use the close window.
///
/// The handler was admitted before the close, so the close's deadline replaces
/// the read timeout the wait started with. Here the handler is ready after the
/// read timeout but well inside the close window, so the reply must survive.
#[tokio::test(start_paused = true)]
async fn a_graceful_close_extends_the_handler_wait_to_its_deadline() {
    let close = Arc::new(CloseControl::new());
    close.attach();
    let requestor = Arc::clone(&close);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        requestor
            .request(CloseMode::graceful(Duration::from_secs(5)))
            .expect("the attached control accepts a close");
    });
    let mut handler: HandlerFuture = Box::pin(async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        Some(Bytes::from_static(b"late"))
    });

    let outcome = await_handler(Duration::from_millis(100), &close, &mut handler).await;

    assert_eq!(
        outcome,
        HandlerWait::Replied(Some(Bytes::from_static(b"late"))),
        "the close window, not the read timeout, bounds an admitted handler"
    );
}
