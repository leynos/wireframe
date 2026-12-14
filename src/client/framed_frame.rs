//! Shared framed read and decode step for the routed client stream.
//!
//! [`RoutedResponseStream`](super::RoutedResponseStream) reads one codec frame
//! at a time and decodes it into a packet before classifying it. The read,
//! hook, and decode work lives here so the stream itself stays focused on the
//! routing rules.

use std::{
    pin::Pin,
    task::{Context, Poll},
};

use futures::Stream;

use super::{ClientError, frame_origin::FrameOrigin, runtime::ClientStream};
use crate::{app::Packet, codec::FrameCodec, message::DecodeWith, serializer::Serializer};

/// One framed read that produced a decoded packet or a failure.
pub(super) struct DecodedFrame<P> {
    /// Encoded size of the frame, retained for the per-frame tracing event.
    pub(super) frame_bytes: usize,
    /// The decoded packet, or the failure that stopped decoding it.
    pub(super) result: Result<P, ClientError>,
}

/// Poll the client's framed transport for one frame and decode it.
///
/// The inbound hooks run with the in-flight correlation identifier and
/// [`FrameOrigin::StreamResponse`], matching the strict stream. A rejected hook
/// becomes [`ClientError::HookRejected`]. Returns `Poll::Ready(None)` when the
/// peer closed the connection without another frame.
pub(super) fn poll_decoded_frame<P, S, T, C, F>(
    client: &mut super::WireframeClient<S, T, C, F>,
    cx: &mut Context<'_>,
    correlation_id: u64,
) -> Poll<Option<DecodedFrame<P>>>
where
    P: Packet + DecodeWith<S>,
    S: Serializer + Send + Sync,
    T: ClientStream,
    F: FrameCodec,
{
    // Framed<T, Codec> is Unpin when T: Unpin, which ClientStream guarantees.
    match Pin::new(&mut client.framed).poll_next(cx) {
        Poll::Pending => Poll::Pending,
        Poll::Ready(None) => Poll::Ready(None),
        Poll::Ready(Some(Err(error))) => Poll::Ready(Some(DecodedFrame {
            frame_bytes: 0,
            result: Err(ClientError::from(error)),
        })),
        Poll::Ready(Some(Ok(frame))) => {
            let mut bytes = F::into_payload_buffer(frame);
            let frame_bytes = bytes.len();
            let result = match client.invoke_inbound_hooks(
                &mut bytes,
                FrameOrigin::StreamResponse,
                Some(correlation_id),
            ) {
                Err(source) => Err(ClientError::HookRejected {
                    origin: FrameOrigin::StreamResponse,
                    source,
                }),
                Ok(()) => client
                    .serializer
                    .deserialize::<P>(&bytes)
                    .map(|(packet, _consumed)| packet)
                    .map_err(ClientError::decode),
            };
            Poll::Ready(Some(DecodedFrame {
                frame_bytes,
                result,
            }))
        }
    }
}
