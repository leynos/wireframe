//! Helpers for draining `Response::MultiPacket` values in tests.
//!
//! These utilities collect all frames from a [`Response::MultiPacket`] into a
//! `Vec`, enabling concise assertions in tests and Cucumber steps. A response
//! composed with [`Response::with_follow_ups`] is not a bare multi-packet
//! reply, so it is rejected like every other non-`MultiPacket` variant. Drain
//! such a composition with [`Response::into_stream`] instead.

use wireframe::response::Response;

/// Collect all frames from a [`Response::MultiPacket`].
///
/// Only a bare [`Response::MultiPacket`] is accepted. In particular, a
/// composition created with [`Response::with_follow_ups`] is rejected: its
/// collected frames would omit the protocol terminator the connection writes
/// between the reply and the follow-ups.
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
/// Panics if `resp` is not a bare [`Response::MultiPacket`], including when it
/// is a [`Response::WithFollowUps`] composition; the panic message names the
/// received variant and is attributed to the caller.
#[must_use]
#[track_caller]
// FIXME: Remove when `track_caller` on async fns is stabilized.
// Tracking: https://github.com/rust-lang/rust/issues/110011
#[expect(
    ungated_async_fn_track_caller,
    reason = "track_caller on async fns is unstable"
)]
pub async fn collect_multi_packet<F, E>(resp: Response<F, E>) -> Vec<F> {
    let mut rx = match resp {
        Response::MultiPacket(rx) => rx,
        Response::Single(_) => panic!("collect_multi_packet received Response::Single"),
        Response::Vec(_) => panic!("collect_multi_packet received Response::Vec"),
        Response::Stream(_) => panic!("collect_multi_packet received Response::Stream"),
        Response::Empty => panic!("collect_multi_packet received Response::Empty"),
        Response::WithFollowUps { .. } => {
            panic!("collect_multi_packet received Response::WithFollowUps")
        }
        Response::CloseAfter { .. } => {
            panic!("collect_multi_packet received Response::CloseAfter")
        }
    };
    let mut frames = Vec::new();
    while let Some(frame) = rx.recv().await {
        frames.push(frame);
    }
    frames
}

#[cfg(test)]
mod tests {
    //! A composed response is rejected rather than silently flattened.

    use tokio::sync::mpsc;
    use wireframe::response::Response;

    use super::collect_multi_packet;

    /// A composition is rejected like every other non-`MultiPacket` variant.
    #[tokio::test]
    #[should_panic(expected = "collect_multi_packet received Response::WithFollowUps")]
    async fn composed_responses_are_rejected() {
        let (sender, receiver) = mpsc::channel(4);
        drop(sender);
        let response = Response::<u8, ()>::MultiPacket(receiver).with_follow_ups([1, 2]);

        let _frames = collect_multi_packet(response).await;
    }
}
