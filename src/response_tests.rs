//! Coverage for bounded response channels, stream conversions, and replies
//! that close their connection.

use rstest::{fixture, rstest};
use tokio::sync::mpsc::{self, error::TrySendError};

use super::*;

// The body stays on its own line because the single-line form makes the
// `#[fixture]` expansion trip `unused_braces`; `rustfmt` would otherwise
// collapse it.
#[fixture]
#[rustfmt::skip]
fn single_capacity_channel() -> (mpsc::Sender<u8>, Response<u8, ()>) {
    Response::with_channel(1)
}

#[rstest]
#[tokio::test]
async fn with_channel_streams_frames_and_respects_capacity(
    single_capacity_channel: (mpsc::Sender<u8>, Response<u8, ()>),
) {
    let (sender, response) = single_capacity_channel;
    let Response::MultiPacket(mut rx) = response else {
        panic!("with_channel did not return a MultiPacket response");
    };

    sender.send(1).await.expect("send first frame");
    assert!(
        matches!(sender.try_send(2), Err(TrySendError::Full(2))),
        "assertion failed: matches!(sender.try_send(2), Err(TrySendError::Full(2)))"
    );

    assert_eq!(
        rx.recv().await,
        Some(1),
        "rx.recv().await should equal Some(1)"
    );

    sender
        .send(3)
        .await
        .expect("send follow-up frame after draining");
    drop(sender);

    assert_eq!(
        rx.recv().await,
        Some(3),
        "rx.recv().await should equal Some(3)"
    );
    assert_eq!(rx.recv().await, None, "rx.recv().await should equal None");
}

#[rstest]
#[tokio::test]
async fn with_channel_sender_errors_when_receiver_dropped(
    single_capacity_channel: (mpsc::Sender<u8>, Response<u8, ()>),
) {
    let (sender, response) = single_capacity_channel;
    drop(response);

    assert!(
        matches!(sender.try_send(7), Err(TrySendError::Closed(7))),
        "assertion failed: matches!(sender.try_send(7), Err(TrySendError::Closed(7)))"
    );
}

#[test]
fn close_after_wraps_the_reply_with_the_requested_mode() {
    let response: Response<u8, ()> = Response::Single(7).close_after(CloseMode::Immediate);

    let (reply, close) = response.split_close();

    assert!(
        matches!(reply, Response::Single(7)),
        "the reply survives the split unchanged"
    );
    assert_eq!(
        close,
        Some(CloseMode::Immediate),
        "the split reports the requested mode"
    );
}

#[test]
fn a_plain_response_asks_for_no_close() {
    let response: Response<u8, ()> = Response::Vec(vec![1, 2]);

    let (reply, close) = response.split_close();

    assert!(
        matches!(reply, Response::Vec(frames) if frames == [1, 2]),
        "a plain response is returned as it was"
    );
    assert_eq!(close, None, "a plain response closes nothing");
}

#[test]
fn nested_close_requests_collapse_to_the_outermost_mode() {
    let graceful = CloseMode::graceful(std::time::Duration::from_secs(1));
    let response: Response<u8, ()> = Response::Empty
        .close_after(CloseMode::Immediate)
        .close_after(graceful);

    let (reply, close) = response.split_close();

    assert!(
        matches!(reply, Response::Empty),
        "every wrapper is removed from the reply"
    );
    assert_eq!(
        close,
        Some(graceful),
        "the mode applied last is the one that wins"
    );
}

#[tokio::test]
async fn into_stream_yields_the_reply_of_a_closing_response() {
    use futures::TryStreamExt;

    let response: Response<u8, ()> = Response::Vec(vec![1, 2]).close_after(CloseMode::Immediate);

    let frames: Vec<u8> = response
        .into_stream()
        .try_collect()
        .await
        .expect("a vector response cannot fail");

    assert_eq!(frames, vec![1, 2], "only the reply's frames are streamed");
}

#[rstest]
#[tokio::test]
async fn with_channel_receiver_detects_sender_drop(
    single_capacity_channel: (mpsc::Sender<u8>, Response<u8, ()>),
) {
    let (sender, response) = single_capacity_channel;
    let Response::MultiPacket(mut rx) = response else {
        panic!("with_channel did not return a MultiPacket response");
    };

    drop(sender);

    assert_eq!(rx.recv().await, None, "rx.recv().await should equal None");
}
