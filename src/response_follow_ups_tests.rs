//! Coverage for composed responses and the frames they write afterwards.
//!
//! The builder appends rather than nesting, the split helper flattens nested
//! compositions in delivery order, `Debug` names both parts, and `into_stream`
//! yields the follow-ups after the reply.

use futures::{StreamExt, TryStreamExt, stream};
use rstest::rstest;

use super::{CloseMode, FrameStream, Response, WireframeError};

#[rstest]
fn with_follow_ups_appends_instead_of_nesting() {
    let response = Response::<u8, ()>::Single(1)
        .with_follow_ups(vec![2])
        .with_follow_ups(vec![3]);

    assert!(
        matches!(&response, Response::WithFollowUps { reply, .. }
            if matches!(reply.as_ref(), Response::Single(1))),
        "the builder must append to the existing composition"
    );
    let (reply, follow_ups, close) = response.split_delivery();
    assert!(
        matches!(reply, Response::Single(1)),
        "the reply must survive the split"
    );
    assert!(close.is_none(), "the composition asks for no close");
    assert_eq!(follow_ups, vec![2, 3], "follow-ups keep call order");
}

#[rstest]
fn nested_compositions_flatten_inner_follow_ups_first() {
    let inner = Response::<u8, ()>::Single(1).with_follow_ups(vec![2]);
    let outer = Response::WithFollowUps {
        reply: Box::new(inner),
        follow_ups: vec![3],
    };

    let (reply, follow_ups, close) = outer.split_delivery();

    assert!(
        matches!(reply, Response::Single(1)),
        "the innermost reply is the one delivered"
    );
    assert!(close.is_none(), "the composition asks for no close");
    assert_eq!(
        follow_ups,
        vec![2, 3],
        "an inner reply's follow-ups precede the outer composition's"
    );
}

#[rstest]
#[case::close_inside(true)]
#[case::close_outside(false)]
fn close_mode_is_visible_through_the_follow_up_wrapper(#[case] inside: bool) {
    let mode = CloseMode::Immediate;
    let response = if inside {
        Response::<u8, ()>::Single(1)
            .close_after(mode)
            .with_follow_ups(vec![2])
    } else {
        Response::<u8, ()>::Single(1)
            .with_follow_ups(vec![2])
            .close_after(mode)
    };

    assert_eq!(
        response.close_mode(),
        Some(mode),
        "a close is visible whichever wrapper is outermost"
    );
    let (reply, follow_ups, close) = response.split_delivery();
    assert!(matches!(reply, Response::Single(1)), "the reply survives");
    assert_eq!(follow_ups, vec![2], "the follow-up survives");
    assert_eq!(close, Some(mode), "the splitter finds the same close");
}

/// When both wrappers name a close, the one applied last wins.
///
/// `split_delivery` flattens a close inside a composition and a close wrapped
/// around it, and must keep the outermost. An implementation that let the
/// inner mode win would pass every other close test, so the two modes are
/// deliberately different here.
#[rstest]
#[case::immediate_over_graceful(
    CloseMode::graceful(std::time::Duration::from_secs(5)),
    CloseMode::Immediate
)]
#[case::graceful_over_immediate(
    CloseMode::Immediate,
    CloseMode::graceful(std::time::Duration::from_secs(5))
)]
fn the_outermost_close_wins_over_an_inner_one(#[case] inner: CloseMode, #[case] outer: CloseMode) {
    let response = Response::<u8, ()>::Single(1)
        .with_follow_ups(vec![2])
        .close_after(inner)
        .with_follow_ups(vec![3])
        .close_after(outer);

    assert_eq!(
        response.close_mode(),
        Some(outer),
        "the non-consuming twin keeps the outermost close"
    );
    let (reply, follow_ups, close) = response.split_delivery();
    assert!(matches!(reply, Response::Single(1)), "the reply survives");
    assert_eq!(
        follow_ups,
        vec![2, 3],
        "an inner reply's follow-ups precede the outer composition's, as elsewhere"
    );
    assert_eq!(
        close,
        Some(outer),
        "the splitter keeps the outermost close, not the inner one"
    );
}

#[rstest]
fn debug_reports_the_reply_and_its_follow_ups() {
    let response = Response::<u8, ()>::Single(1).with_follow_ups(vec![2, 3]);

    let rendered = format!("{response:?}");

    assert!(
        rendered.starts_with("WithFollowUps"),
        "the composition is named in the output: {rendered}"
    );
    assert!(
        rendered.contains("Single") && rendered.contains('1'),
        "the reply is rendered: {rendered}"
    );
    assert!(
        rendered.contains('2') && rendered.contains('3'),
        "every follow-up is rendered: {rendered}"
    );
}

#[rstest]
#[tokio::test]
async fn into_stream_chains_follow_ups_after_the_reply() {
    let response: Response<u8, ()> = Response::Single(1).with_follow_ups(vec![2, 3]);

    let frames: Vec<u8> = response
        .into_stream()
        .try_collect()
        .await
        .expect("the response stream should complete");

    assert_eq!(frames, vec![1, 2, 3], "follow-ups follow the reply");
}

#[rstest]
#[tokio::test]
async fn into_stream_chains_follow_ups_after_a_streamed_reply() {
    let reply_stream: FrameStream<u8, ()> = Box::pin(stream::iter(vec![Ok(1), Ok(2)]));
    let response: Response<u8, ()> = Response::Stream(reply_stream).with_follow_ups(vec![3]);

    let frames: Vec<u8> = response
        .into_stream()
        .try_collect()
        .await
        .expect("the response stream should complete");

    assert_eq!(frames, vec![1, 2, 3], "follow-ups follow the stream");
}

#[rstest]
#[tokio::test]
async fn into_stream_stops_after_a_reply_error() {
    let reply: FrameStream<u8, ()> =
        Box::pin(stream::iter(vec![Ok(1), Err(WireframeError::Protocol(()))]));
    let response: Response<u8, ()> = Response::Stream(reply).with_follow_ups(vec![2]);
    let mut frames = response.into_stream();

    assert!(
        matches!(frames.next().await, Some(Ok(1))),
        "the reply frame is yielded first"
    );
    assert!(
        matches!(frames.next().await, Some(Err(WireframeError::Protocol(())))),
        "the reply error is yielded"
    );
    assert!(
        frames.next().await.is_none(),
        "a failed reply must not yield follow-ups"
    );
}
