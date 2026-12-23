//! Core frame handling context types.

use std::io;

use futures::Sink;
use log::warn;

use crate::{
    app::{ConnectionView, Envelope, codec_driver::FramePipeline},
    codec::FrameCodec,
    connection::ConnectionActor,
    hooks::ErasedProtocolError,
    serializer::Serializer,
};

/// Tracks deserialization failures and enforces a maximum error threshold.
pub(crate) struct DeserFailureTracker<'a> {
    /// Counter shared with the connection loop so failures accumulate per peer.
    count: &'a mut u32,
    /// Threshold at which malformed input terminates the connection.
    limit: u32,
}

impl<'a> DeserFailureTracker<'a> {
    /// Borrow the loop counter and configure the malformed-input threshold.
    pub(crate) const fn new(count: &'a mut u32, limit: u32) -> Self { Self { count, limit } }

    /// Record one malformed frame and close the connection at the threshold.
    pub(super) fn record(
        &mut self,
        correlation_id: Option<u64>,
        context: &str,
        err: impl std::fmt::Debug,
    ) -> io::Result<()> {
        *self.count = (*self.count).saturating_add(1);
        warn!("{context}: correlation_id={correlation_id:?}, error={err:?}");
        crate::metrics::inc_deser_errors();
        if *self.count >= self.limit {
            warn!(
                "closing connection after {} deserialization failures: {context}",
                self.count
            );
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many deserialization failures",
            ));
        }
        Ok(())
    }
}

/// Bundles shared dependencies for response forwarding.
pub(crate) struct ResponseContext<'a, S, K, F>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin,
    F: FrameCodec,
{
    /// Serializer used to encode the handler response.
    pub(crate) serializer: &'a S,
    /// Sink receiving encoded response frames.
    pub(crate) sink: &'a mut K,
    /// Outbound pipeline that applies fragmentation, `before_send`, and
    /// metrics.
    pub(crate) pipeline: &'a mut FramePipeline<F::Frame>,
    /// Codec that wraps serialized payloads into wire frames.
    pub(crate) codec: &'a F,
    /// Connection actor that schedules and delivers the response.
    ///
    /// Pushes are already encoded for the wire, so the actor's push frame type
    /// is the codec frame rather than the application [`Envelope`].
    pub(crate) actor: &'a mut ConnectionActor<Envelope, ErasedProtocolError, F::Frame>,
    /// View of the connection lent to the route's middleware and handler.
    pub(crate) connection: &'a ConnectionView<'a>,
}

impl<S, K, F> ResponseContext<'_, S, K, F>
where
    S: Serializer + Send + Sync,
    K: Sink<F::Frame, Error = io::Error> + Unpin,
    F: FrameCodec,
{
    /// Report the protocol error that failed the latest response.
    ///
    /// The actor deliberately holds no protocol reference of its own, so it
    /// cannot run the error hook. It keeps the typed error instead, and this
    /// hands that error to the pipeline, which owns the connection's hooks
    /// and context.
    pub(crate) fn report_protocol_error(&mut self) {
        if let Some(error) = self.actor.take_unreported_protocol_error() {
            self.pipeline.handle_error(error);
        }
    }
}
