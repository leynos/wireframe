//! Helpers for draining `Response::MultiPacket` values in tests.
//!
//! These utilities collect all frames from a [`Response::MultiPacket`] into a
//! `Vec`, enabling concise assertions in tests and Cucumber steps. A response
//! composed with [`Response::with_follow_ups`] yields the channel's frames
//! followed by its follow-ups, matching the order they are written.

use wireframe::response::Response;

/// Collect all frames from a [`Response::MultiPacket`].
///
/// Follow-ups attached to the response are appended after the channel's
/// frames, so the result is the order the connection writes.
///
/// # Examples
///
/// ```rust
/// use tokio::sync::mpsc;
/// use wireframe::response::Response;
/// use wireframe_testing::collect_multi_packet;
///
/// # async fn demo() {
/// let (tx, rx) = mpsc::channel(4);
/// tx.send(1u8).await.expect("send");
/// drop(tx);
/// let frames = collect_multi_packet(Response::<u8>::MultiPacket(rx)).await;
/// assert_eq!(frames, vec![1]);
/// # }
/// ```
///
/// # Panics
/// Panics if `resp` is not [`Response::MultiPacket`]; the panic message names
/// the received variant and is attributed to the caller.
#[must_use]
#[track_caller]
// FIXME: Remove when `track_caller` on async fns is stabilized.
// Tracking: https://github.com/rust-lang/rust/issues/110011
#[expect(
    ungated_async_fn_track_caller,
    reason = "track_caller on async fns is unstable"
)]
pub async fn collect_multi_packet<F, E>(resp: Response<F, E>) -> Vec<F> {
    let (reply, follow_ups) = split_follow_ups(resp);
    let mut frames = match reply {
        Response::MultiPacket(mut rx) => {
            let mut frames = Vec::new();
            while let Some(frame) = rx.recv().await {
                frames.push(frame);
            }
            frames
        }
        Response::Single(_) => panic!("collect_multi_packet received Response::Single"),
        Response::Vec(_) => panic!("collect_multi_packet received Response::Vec"),
        Response::Stream(_) => panic!("collect_multi_packet received Response::Stream"),
        Response::Empty => panic!("collect_multi_packet received Response::Empty"),
        // `split_follow_ups` removes every composition, so this cannot happen.
        Response::WithFollowUps { .. } => {
            panic!("collect_multi_packet received Response::WithFollowUps")
        }
    };
    frames.extend(follow_ups);
    frames
}

/// Split a response into its reply and the frames composed after it.
///
/// The crate-private equivalent on [`Response`] is not reachable from this
/// companion crate, so the same flattening rule is repeated here: an inner
/// reply's follow-ups precede those attached around it.
fn split_follow_ups<F, E>(response: Response<F, E>) -> (Response<F, E>, Vec<F>) {
    match response {
        Response::WithFollowUps { reply, follow_ups } => {
            let (flattened_reply, mut inner) = split_follow_ups(*reply);
            inner.extend(follow_ups);
            (flattened_reply, inner)
        }
        reply => (reply, Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    //! Composition order when collecting a multi-packet response.

    use tokio::sync::mpsc;
    use wireframe::response::Response;

    use super::collect_multi_packet;

    /// Follow-ups are collected after the channel's frames.
    #[tokio::test]
    async fn follow_ups_follow_the_channel_frames() {
        let (sender, receiver) = mpsc::channel(4);
        sender.send(1u8).await.expect("the channel accepts a frame");
        drop(sender);
        let response = Response::<u8, ()>::MultiPacket(receiver).with_follow_ups(vec![2, 3]);

        assert_eq!(
            collect_multi_packet(response).await,
            vec![1, 2, 3],
            "follow-ups must follow the channel's frames"
        );
    }

    /// Nested compositions flatten inner follow-ups first.
    #[tokio::test]
    async fn nested_compositions_flatten_in_order() {
        let (sender, receiver) = mpsc::channel(4);
        sender.send(1u8).await.expect("the channel accepts a frame");
        drop(sender);
        let inner = Response::MultiPacket(receiver).with_follow_ups(vec![2]);
        let outer = Response::<u8, ()>::WithFollowUps {
            reply: Box::new(inner),
            follow_ups: vec![3],
        };

        assert_eq!(
            collect_multi_packet(outer).await,
            vec![1, 2, 3],
            "inner follow-ups must precede the outer composition's"
        );
    }
}
