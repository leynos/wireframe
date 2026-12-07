//! Error types for wireframe client operations.

use std::io;

use super::{ClientHookError, FrameOrigin};
use crate::WireframeError;

/// Protocol-level failures surfaced by client request/response operations.
///
/// These errors are wrapped in [`WireframeError::Protocol`] when the client
/// pipeline can read a frame but cannot decode it into the requested type.
#[derive(Debug, thiserror::Error)]
pub enum ClientProtocolError {
    /// Failed to deserialize an inbound message payload.
    #[error("failed to deserialize message")]
    Deserialize(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Wireframe error type used by client request/response operations.
///
/// Transport failures are mapped to [`WireframeError::Io`]. Decode failures
/// are mapped to [`WireframeError::Protocol`], carrying
/// [`ClientProtocolError`].
pub type ClientWireframeError = WireframeError<ClientProtocolError>;

/// Failures delivering an unsolicited inbound frame to the caller's sink.
///
/// Routed operations classify every inbound frame before rejecting it for a
/// correlation mismatch. A frame classified as unsolicited is delivered with
/// `try_send`; when the bounded sink cannot accept it, the packet is retained
/// by [`UnsolicitedRouter`](crate::client::UnsolicitedRouter) rather than
/// dropped. Recover it with
/// [`take_rejected`](crate::client::UnsolicitedRouter::take_rejected) and
/// replace the connection before starting another routed operation: recovery
/// does not restore request/reply synchronization, because the failed
/// operation's reply may still be unread.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum UnsolicitedSinkError {
    /// The bounded sink is full; the rejected frame is retained.
    ///
    /// The connection is unsafe for pooled reuse because the frame was
    /// consumed from the wire without reaching the application.
    #[error(
        "unsolicited frame sink is full; the frame was retained, call take_rejected() to recover \
         it and recycle the connection"
    )]
    Full,
    /// The sink's receiver was dropped; the rejected frame is retained.
    ///
    /// The connection is unsafe for pooled reuse because the frame was
    /// consumed from the wire without reaching the application.
    #[error(
        "unsolicited frame sink is closed; the frame was retained, call take_rejected() to \
         recover it and recycle the connection"
    )]
    Closed,
    /// An earlier failed delivery left a packet that must be recovered first.
    ///
    /// The variant records the caller's ordering obligation. Whether the
    /// underlying connection is reusable depends on the failure that retained
    /// the packet: `Full` and `Closed` require a replacement connection even
    /// after recovery.
    #[error(
        "an unsolicited frame is retained after an earlier sink failure; call take_rejected() \
         before starting another routed operation"
    )]
    RejectedPending,
}

impl UnsolicitedSinkError {
    /// Return `true` when the failure lost a frame and the connection must not
    /// be reused.
    ///
    /// A retained packet that the caller has not yet recovered is a caller
    /// ordering issue, not damaged transport state.
    #[must_use]
    pub const fn should_recycle_connection(&self) -> bool {
        matches!(self, Self::Full | Self::Closed)
    }
}

/// Errors emitted by [`crate::client::WireframeClient`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClientError {
    /// Request/response transport or protocol failure.
    #[error(transparent)]
    Wireframe(#[from] ClientWireframeError),
    /// Failed to serialize an outbound message.
    #[error("failed to serialize message")]
    Serialize(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// Failed to encode the connection preamble.
    #[error("failed to encode preamble")]
    PreambleEncode(#[source] bincode::error::EncodeError),
    /// I/O error writing the connection preamble.
    #[error("failed to write preamble: {0}")]
    PreambleWrite(#[source] io::Error),
    /// I/O error reading the server's preamble response.
    #[error("failed to read preamble response: {0}")]
    PreambleRead(#[source] io::Error),
    /// Preamble exchange timed out.
    #[error("preamble exchange timed out")]
    PreambleTimeout,
    /// Response correlation ID does not match the request.
    ///
    /// This error is returned by
    /// [`crate::client::WireframeClient::call_correlated`]
    /// when the response envelope's correlation ID differs from the request's.
    #[error("correlation ID mismatch: expected {expected:?}, received {received:?}")]
    CorrelationMismatch {
        /// The correlation ID sent with the request.
        expected: Option<u64>,
        /// The correlation ID received in the response.
        received: Option<u64>,
    },
    /// A data frame or terminator within a streaming response carried a
    /// correlation ID that does not match the request.
    ///
    /// This error is returned by
    /// [`ResponseStream`](crate::client::ResponseStream) when a data frame
    /// arrives with an unexpected correlation identifier, or when a
    /// terminator is stamped for a different request. A terminator without a
    /// correlation identifier ends the stream cleanly.
    #[rustfmt::skip]
    #[error("correlation ID mismatch in streaming response: expected {expected:?}, received {received:?}")]
    StreamCorrelationMismatch {
        /// The correlation ID sent with the request.
        expected: Option<u64>,
        /// The correlation ID received in the response frame.
        received: Option<u64>,
    },
    /// An unsolicited inbound frame could not be delivered to the caller's
    /// sink.
    ///
    /// Returned by the routed client operations when the bounded unsolicited
    /// sink is full or closed, or when a previously retained packet has not
    /// been recovered. See [`UnsolicitedSinkError`] for the recovery rules.
    #[error(transparent)]
    UnsolicitedSink(#[from] UnsolicitedSinkError),
    /// The pool already has the configured number of queued acquisitions.
    #[error("client pool waiter limit exceeded ({limit})")]
    PoolSaturated {
        /// Maximum number of acquisitions admitted to the waiter queues.
        limit: usize,
    },
    /// The pool has been closed and will not grant further leases.
    ///
    /// Queued acquisitions are resolved with this error when the pool closes,
    /// so a caller waiting for capacity learns promptly that the pool is gone.
    #[error("client pool is closed")]
    PoolClosed,
    /// The pool's scheduler task terminated abnormally.
    ///
    /// This indicates an internal fault rather than an orderly shutdown. The
    /// pool is not restarted; callers should discard it and reconnect.
    #[error("client pool scheduler failed")]
    SchedulerFailed,
    /// A client request hook rejected a frame.
    ///
    /// The origin names which hook chain rejected the frame. The connection
    /// must not be reused: an earlier hook may have changed connection state
    /// or state captured in its closure, and the client cannot prove the peer
    /// observed the same state. Only a fresh connection, which reruns
    /// `on_connection_setup`, resets the state the client owns. A pooled
    /// client recycles the socket; a direct client's caller must close and
    /// reconnect before sending again.
    #[error("client hook rejected {origin}")]
    HookRejected {
        /// The kind of frame the hook rejected.
        origin: FrameOrigin,
        /// The hook's own failure.
        #[source]
        source: ClientHookError,
    },
}

impl ClientError {
    /// Build a protocol decode error for the request/response pipeline.
    pub(crate) fn decode(source: Box<dyn std::error::Error + Send + Sync>) -> Self {
        Self::Wireframe(ClientWireframeError::Protocol(
            ClientProtocolError::Deserialize(source),
        ))
    }

    /// Build a transport error for the request/response pipeline.
    pub(crate) fn disconnected() -> Self {
        Self::from(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "connection closed by peer",
        ))
    }

    /// Build the typed error returned when the pool has no waiter capacity.
    #[cfg(feature = "pool")]
    pub(crate) const fn pool_saturated(limit: usize) -> Self { Self::PoolSaturated { limit } }

    /// Build the typed error returned once the pool has closed.
    #[cfg(feature = "pool")]
    pub(crate) const fn pool_closed() -> Self { Self::PoolClosed }

    /// Build the typed error returned when the pool scheduler failed.
    #[cfg(feature = "pool")]
    pub(crate) const fn scheduler_failed() -> Self { Self::SchedulerFailed }

    /// Build the typed error returned when an unsolicited sink refuses a
    /// frame.
    pub(crate) const fn unsolicited_sink(error: UnsolicitedSinkError) -> Self {
        Self::UnsolicitedSink(error)
    }

    /// Return `true` when this error leaves the underlying connection unsafe
    /// to reuse in the pool.
    ///
    /// Pool lifecycle errors describe the pool, not the connection: a lease
    /// refused because the pool closed says nothing about any socket's
    /// protocol state, so none of them require recycling.
    ///
    /// A hook rejection always reports that the connection must be discarded.
    /// An earlier hook in the chain may have mutated the connection state, or
    /// state captured in its closure, and the client cannot prove that the
    /// peer observed the same state. The pool acts on this classification; a
    /// direct client is not closed automatically, so its caller must close and
    /// reconnect after a rejection.
    #[must_use]
    pub const fn should_recycle_connection(&self) -> bool {
        match self {
            Self::Wireframe(_)
            | Self::PreambleWrite(_)
            | Self::PreambleRead(_)
            | Self::PreambleTimeout
            | Self::CorrelationMismatch { .. }
            | Self::StreamCorrelationMismatch { .. }
            | Self::HookRejected { .. } => true,
            Self::UnsolicitedSink(error) => error.should_recycle_connection(),
            Self::Serialize(_)
            | Self::PreambleEncode(_)
            | Self::PoolSaturated { .. }
            | Self::PoolClosed
            | Self::SchedulerFailed => false,
        }
    }
}

impl From<io::Error> for ClientError {
    fn from(value: io::Error) -> Self { Self::Wireframe(ClientWireframeError::from_io(value)) }
}

#[cfg(test)]
mod tests {
    //! Coverage for client-side error mapping and connection reuse rules.

    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case(io::ErrorKind::BrokenPipe)]
    #[case(io::ErrorKind::UnexpectedEof)]
    fn io_errors_map_to_wireframe_transport_variant(#[case] kind: io::ErrorKind) {
        let err = ClientError::from(io::Error::new(kind, "transport failure"));

        assert!(
            matches!(err, ClientError::Wireframe(ClientWireframeError::Io(_))),
            "I/O errors should map to ClientError::Wireframe(WireframeError::Io(_))"
        );
    }

    #[test]
    fn decode_helper_maps_to_wireframe_protocol_variant() {
        let err = ClientError::decode(Box::new(io::Error::new(
            io::ErrorKind::InvalidData,
            "decode failure",
        )));

        assert!(
            matches!(
                err,
                ClientError::Wireframe(ClientWireframeError::Protocol(
                    ClientProtocolError::Deserialize(_)
                ))
            ),
            "decode errors should map to ClientError::Wireframe(WireframeError::Protocol(_))"
        );
    }

    #[test]
    fn should_recycle_connection_returns_true_for_transport_and_protocol_failures() {
        let io_error = ClientError::from(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "transport failure",
        ));
        let decode_error = ClientError::decode(Box::new(io::Error::new(
            io::ErrorKind::InvalidData,
            "decode failure",
        )));
        let correlation_error = ClientError::CorrelationMismatch {
            expected: Some(1),
            received: Some(2),
        };

        assert!(
            io_error.should_recycle_connection(),
            "assertion failed: io_error.should_recycle_connection()"
        );
        assert!(
            decode_error.should_recycle_connection(),
            "assertion failed: decode_error.should_recycle_connection()"
        );
        assert!(
            correlation_error.should_recycle_connection(),
            "assertion failed: correlation_error.should_recycle_connection()"
        );
    }

    #[test]
    fn should_recycle_connection_returns_false_for_serialize_failures() {
        let error = ClientError::Serialize(Box::new(io::Error::other("serialize failure")));

        assert!(
            !error.should_recycle_connection(),
            "assertion failed: !error.should_recycle_connection()"
        );
    }

    #[rstest]
    #[case(1)]
    #[case(16)]
    fn pool_saturation_does_not_recycle_a_connection(#[case] limit: usize) {
        let error = ClientError::PoolSaturated { limit };

        assert!(
            matches!(error, ClientError::PoolSaturated { limit: actual } if actual == limit),
            "assertion failed: matches!(error, ClientError::PoolSaturated {{ limit: actual }} if \
             actual == limit)"
        );
        assert!(
            !error.should_recycle_connection(),
            "assertion failed: !error.should_recycle_connection()"
        );
    }

    #[rstest]
    #[case(UnsolicitedSinkError::Full, true)]
    #[case(UnsolicitedSinkError::Closed, true)]
    #[case(UnsolicitedSinkError::RejectedPending, false)]
    fn unsolicited_sink_recycling_follows_the_overflow_policy(
        #[case] sink_error: UnsolicitedSinkError,
        #[case] expected: bool,
    ) {
        let error = ClientError::unsolicited_sink(sink_error);

        assert_eq!(
            error.should_recycle_connection(),
            expected,
            "sink recycling must match the documented overflow policy"
        );
    }

    #[rstest]
    #[case(ClientError::PoolClosed, "client pool is closed")]
    #[case(ClientError::SchedulerFailed, "client pool scheduler failed")]
    fn pool_lifecycle_errors_do_not_recycle_a_connection(
        #[case] error: ClientError,
        #[case] expected_message: &str,
    ) {
        assert_eq!(
            error.to_string(),
            expected_message,
            "error.to_string() should equal expected_message"
        );
        assert!(
            !error.should_recycle_connection(),
            "a pool lifecycle error must not discard a healthy socket"
        );
    }

    #[rstest]
    #[case::request(FrameOrigin::Request)]
    #[case::stream_chunk(FrameOrigin::StreamChunk { index: 3 })]
    #[case::response(FrameOrigin::Response)]
    #[case::stream_response(FrameOrigin::StreamResponse)]
    fn hook_rejection_always_recycles(#[case] origin: FrameOrigin) {
        let error = ClientError::HookRejected {
            origin,
            source: ClientHookError::new("rejected"),
        };

        assert!(
            error.should_recycle_connection(),
            "a hook rejection must never leave its connection in the pool"
        );
    }

    #[test]
    fn hook_rejection_display_names_direction_and_origin() {
        let error = ClientError::HookRejected {
            origin: FrameOrigin::StreamChunk { index: 4 },
            source: ClientHookError::new("checksum mismatch"),
        };

        assert_eq!(
            error.to_string(),
            "client hook rejected outbound stream chunk 4 frame",
            "the display message must name the direction and origin"
        );
        assert_eq!(
            std::error::Error::source(&error)
                .map(ToString::to_string)
                .as_deref(),
            Some("checksum mismatch"),
            "the hook's own error must be the source"
        );
    }
}
