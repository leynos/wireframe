//! Streaming adapter for a reply followed by its follow-up frames.
//!
//! [`Response::into_stream`](crate::response::Response::into_stream) uses this
//! state machine so a reply error ends the converted stream: a failed reply
//! never yields the follow-ups composed after it.

use futures::StreamExt;

use crate::response::{FrameStream, WireframeError};

/// State machine for chaining a reply with the follow-ups it owes.
pub(crate) enum FollowUpStreamState<F, E> {
    /// The reply is still being polled.
    Reply {
        /// The reply stream.
        stream: FrameStream<F, E>,
        /// Follow-ups to yield after a clean reply.
        follow_ups: Vec<F>,
    },
    /// The reply completed and the follow-ups are being yielded.
    FollowUps(std::vec::IntoIter<F>),
    /// The reply failed or both parts are exhausted.
    Done,
}

/// Yield the next reply frame, or a follow-up once the reply ended cleanly.
///
/// An error ends the stream: a failed reply never yields its follow-ups.
pub(crate) async fn next_follow_up_frame<F, E>(
    mut state: FollowUpStreamState<F, E>,
) -> Option<(Result<F, WireframeError<E>>, FollowUpStreamState<F, E>)>
where
    F: Send + 'static,
    E: Send + 'static,
{
    loop {
        match state {
            FollowUpStreamState::Reply {
                mut stream,
                follow_ups,
            } => match stream.next().await {
                Some(Ok(frame)) => {
                    return Some((Ok(frame), FollowUpStreamState::Reply { stream, follow_ups }));
                }
                Some(Err(error)) => {
                    return Some((Err(error), FollowUpStreamState::Done));
                }
                None => state = FollowUpStreamState::FollowUps(follow_ups.into_iter()),
            },
            FollowUpStreamState::FollowUps(mut frames) => match frames.next() {
                Some(frame) => {
                    return Some((Ok(frame), FollowUpStreamState::FollowUps(frames)));
                }
                None => return None,
            },
            FollowUpStreamState::Done => return None,
        }
    }
}
