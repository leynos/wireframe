//! Correlation inheritance for streamed replies.
//!
//! A buffered reply is stamped with its request's correlation identifier when
//! it is built. A streamed reply produces its frames later, one poll at a
//! time, so the identifier is applied lazily as each frame is yielded.
//!
//! These helpers live apart from [`super::response`] so that module stays
//! within the repository's module limit.

use futures::StreamExt;

use crate::{
    app::{Envelope, Packet},
    hooks::ErasedProtocolError,
    response::{FrameStream, Response},
};

/// Stamp the request correlation identifier onto lazily polled stream items.
pub(super) fn inherit_stream_correlation(
    response: Response<Envelope, ErasedProtocolError>,
    correlation_id: Option<u64>,
) -> Response<Envelope, ErasedProtocolError> {
    match response {
        Response::Stream(stream) => Response::Stream(inherit_on_stream(stream, correlation_id)),
        other => other,
    }
}

/// Map a frame stream so each item inherits the request correlation.
fn inherit_on_stream<E>(
    stream: FrameStream<Envelope, E>,
    correlation_id: Option<u64>,
) -> FrameStream<Envelope, E>
where
    E: Send + 'static,
{
    stream
        .map(move |item| {
            item.map(|envelope| {
                let parts = envelope.into_parts().inherit_correlation(correlation_id);
                Envelope::from_parts(parts)
            })
        })
        .boxed()
}
