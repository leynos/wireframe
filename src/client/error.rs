//! Error types for wireframe client operations.

use std::io;

use super::{ClientHookError, FrameOrigin, unsolicited_sink::UnsolicitedSinkError};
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
    /// The server rejected the preamble with protocol-defined data.
    ///
    /// A reply handler reports this through
    /// [`PreambleExchangeError::rejected`](crate::client::PreambleExchangeError::rejected)
    /// instead of wrapping the refusal in an I/O error.
    #[error("preamble rejected: {0}")]
    PreambleRejected(#[source] Box<dyn std::error::Error + Send + Sync>),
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
    /// A multiplexed session refused a request at its pending limit.
    ///
    /// The limit counts retained keys, including requests whose waiter has
    /// gone away but whose reply may still arrive. A later call can succeed
    /// once a reply releases one of them.
    #[error("multiplex pending limit reached ({limit})")]
    PendingLimitReached {
        /// Maximum number of outstanding requests the session admits.
        limit: usize,
    },
    /// The correlation key is already outstanding on this session.
    ///
    /// The caller owns key allocation and reuse. A published key stays
    /// reserved until its reply arrives or the session closes. Dropping a
    /// waiter before its request is published releases the key at once.
    #[error("correlation key is already pending")]
    DuplicateCorrelationKey,
    /// The multiplexed session ended before the request was answered.
    #[error("multiplexed session closed (published: {published})")]
    SessionClosed {
        /// Whether the request may already have reached the peer.
        ///
        /// A published request can be retried only if the protocol tolerates a
        /// duplicate; an unpublished one was never written.
        published: bool,
    },
    /// An assembly layer was used on a client that never configured one.
    ///
    /// This guards an internal invariant: the builder installs the layer and
    /// its serializer-bound envelope operations together, so a caller that sees
    /// this variant has a client constructed outside the supported path.
    #[error("client assembly layer is not configured")]
    AssemblyDisabled,
    /// The client could not prepare a message for transport fragmentation.
    ///
    /// Nothing has been written when this is returned: the serialized message
    /// could not be decoded into an envelope, or the payload could not be
    /// split.
    #[error("failed to prepare message for fragmentation")]
    FragmentPrepare(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// An inbound frame could not be reassembled from its fragments.
    ///
    /// Boxed to keep `ClientError` small; a reassembly failure is rare and
    /// carries decoding detail that is only needed for diagnostics.
    #[error("failed to reassemble inbound fragments")]
    FragmentReassembly(#[source] Box<crate::fragment::FragmentAdapterError>),
    /// An inbound protocol-defined message could not be assembled.
    #[error("failed to assemble inbound message")]
    MessageAssembly(#[source] crate::message_assembler::MessageAssemblyError),
    /// A completed inbound message could not be re-encoded for deserialization.
    ///
    /// This is a receive-side failure: the peer may still send frames that
    /// belong to the retained assembly state, so the connection must not be
    /// reused. Outbound preparation failures use [`Self::FragmentPrepare`].
    #[error("failed to encode assembled inbound message")]
    AssemblyEncode(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The configured fragmentation bounds do not fit the connection codec.
    ///
    /// The encoded fragment, including its marker and header, must fit the
    /// codec's payload budget. This is detected before a socket is opened, so
    /// the connection was never established and need not be recycled.
    #[error(
        "fragment encoding needs {encoded_fragment} bytes, but the codec payload limit is {limit}"
    )]
    IncompatibleFragmentation {
        /// Encoded fragment size: payload cap plus fragment overhead.
        encoded_fragment: usize,
        /// Codec's largest accepted payload.
        limit: usize,
    },
    /// An incomplete inbound assembly was abandoned at its deadline.
    ///
    /// The counts name how many partial fragment series and partial protocol
    /// messages the expiry sweep discarded. The connection is no longer usable
    /// because bytes that belonged to those assemblies may still arrive.
    #[error(
        "client assembly timed out: {fragments} fragment series and {messages} message assemblies \
         were abandoned"
    )]
    AssemblyTimeout {
        /// Incomplete transport-fragment series discarded by the sweep.
        fragments: usize,
        /// Incomplete protocol message assemblies discarded by the sweep.
        messages: usize,
    },
    /// A fragmented request stopped after some of its frames were written.
    ///
    /// The peer may have received a prefix of the request, so the exchange
    /// cannot be retried and the connection must not be reused.
    #[error("fragmented request aborted after {frames_sent} frame(s)")]
    PartialWrite {
        /// Number of complete fragmented frames written before the failure.
        frames_sent: u64,
        /// The failure that stopped the send.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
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

    /// Build the error returned when a multiplexed session is full.
    pub(crate) const fn pending_limit_reached(limit: usize) -> Self {
        Self::PendingLimitReached { limit }
    }

    /// Build the error returned when a correlation key is already outstanding.
    pub(crate) const fn duplicate_correlation_key() -> Self { Self::DuplicateCorrelationKey }

    /// Build the error returned when a multiplexed session ends.
    pub(crate) const fn session_closed(published: bool) -> Self {
        Self::SessionClosed { published }
    }

    /// Build the error returned when assembly was never configured.
    pub(crate) const fn assembly_disabled() -> Self { Self::AssemblyDisabled }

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
            | Self::PreambleRejected(_)
            | Self::PreambleTimeout
            | Self::CorrelationMismatch { .. }
            | Self::StreamCorrelationMismatch { .. }
            | Self::HookRejected { .. }
            | Self::SessionClosed { .. }
            | Self::FragmentReassembly(_)
            | Self::MessageAssembly(_)
            | Self::AssemblyEncode(_)
            | Self::AssemblyTimeout { .. }
            | Self::PartialWrite { .. } => true,
            Self::UnsolicitedSink(error) => error.should_recycle_connection(),
            Self::Serialize(_)
            | Self::PreambleEncode(_)
            | Self::PoolSaturated { .. }
            | Self::PoolClosed
            | Self::SchedulerFailed
            | Self::PendingLimitReached { .. }
            | Self::DuplicateCorrelationKey
            | Self::AssemblyDisabled
            | Self::FragmentPrepare(_)
            | Self::IncompatibleFragmentation { .. } => false,
        }
    }
}

impl From<io::Error> for ClientError {
    fn from(value: io::Error) -> Self { Self::Wireframe(ClientWireframeError::from_io(value)) }
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
