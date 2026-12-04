//! Internal protocol hooks invoked by the connection actor.
//!
//! [`ProtocolHooks`] is an explicit representation of where a connection's
//! callbacks come from. It either installs one [`WireframeProtocol`] as a
//! single shared owner, carries a set of independently registered callbacks
//! ([`CustomProtocolHooks`]), or runs no callbacks at all.
//!
//! A protocol-backed value owns exactly one strong reference to the installed
//! protocol, rather than one clone per hook. The protocol object may be shared
//! by independent connections, so a protocol implementation must not treat its
//! own fields as per-connection state. The crate-private `ConnectionProtocol`
//! pairs the hooks with the single [`ConnectionContext`] a connection reuses
//! for its whole lifetime; that context is the designated home for such state.

use std::{any::Any, net::SocketAddr};

mod connection;

mod custom;

mod dispatch;

mod erased;

mod origin;

mod protocol;

pub(crate) use connection::ConnectionProtocol;
pub use custom::CustomProtocolHooks;
pub use dispatch::ProtocolDispatch;
pub use erased::ErasedProtocolError;
pub(crate) use erased::{ErasedProtocol, erase_response_error};
pub(crate) use origin::{ConnectionOrigin, DecodedPreamble};
pub use protocol::ProtocolHooks;

use crate::{
    codec::EofError,
    inactivity::{InactivityDecision, InactivityExpiry, InactivityHandle},
    push::{FrameLike, PushHandle},
    session::ConnectionId,
};

/// Per-connection state passed to protocol callbacks.
///
/// The context is intentionally extensible. Future protocol features may
/// require storing connection-local data without breaking existing APIs, so the
/// struct is non-exhaustive and obtains the connection identifier from the
/// server rather than from a public constructor.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct ConnectionContext {
    /// Identifier assigned by the server, absent for standalone actors.
    connection_id: Option<ConnectionId>,
    /// Peer address of the accepted socket, absent when it is not reported.
    peer_addr: Option<SocketAddr>,
    /// Preamble the server decoded and accepted, absent without a handshake.
    preamble: Option<DecodedPreamble>,
    /// Handle to this connection's inactivity deadline, when one is configured.
    inactivity: Option<InactivityHandle>,
}

impl ConnectionContext {
    /// Attach the identifier the connection claimed when it published.
    ///
    /// The identifier is decided at publication, so a context built before the
    /// connection registers cannot carry one.
    pub(crate) const fn with_published_id(mut self, connection_id: ConnectionId) -> Self {
        self.connection_id = Some(connection_id);
        self
    }

    /// Build the context for a connection from what its accept side reported.
    ///
    /// Only a preamble the success callback accepted reaches an origin, so a
    /// rejected or failed handshake never leaves a value in a context.
    pub(crate) fn from_origin(origin: ConnectionOrigin) -> Self {
        Self {
            connection_id: None,
            peer_addr: origin.peer_addr,
            preamble: origin.preamble,
            inactivity: None,
        }
    }

    /// Attach the handle to this connection's inactivity deadline.
    ///
    /// The deadline is armed before setup runs, so the setup callback can
    /// already clone the handle or re-arm through it.
    pub(crate) fn with_inactivity(mut self, inactivity: Option<InactivityHandle>) -> Self {
        self.inactivity = inactivity;
        self
    }

    /// Return the identifier of the connection this context belongs to.
    ///
    /// The identifier is present for connections accepted by
    /// [`crate::server::WireframeServer`] and absent for a
    /// [`crate::connection::ConnectionActor`] driven directly by an
    /// application or test.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ConnectionContext;
    ///
    /// assert_eq!(ConnectionContext::default().connection_id(), None);
    /// ```
    #[must_use]
    pub const fn connection_id(&self) -> Option<ConnectionId> { self.connection_id }

    /// Return the peer address of the accepted socket, when it is known.
    ///
    /// The address is present for connections accepted by
    /// [`crate::server::WireframeServer`] and absent for standalone actors or
    /// transports without a peer, so it can label connection diagnostics.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ConnectionContext;
    ///
    /// assert_eq!(ConnectionContext::default().peer_addr(), None);
    /// ```
    #[must_use]
    pub const fn peer_addr(&self) -> Option<SocketAddr> { self.peer_addr }

    /// Return the preamble this connection's handshake decoded, as `P`.
    ///
    /// [`crate::server::WireframeServer`] decodes the preamble type chosen
    /// with [`with_preamble`](crate::server::WireframeServer::with_preamble),
    /// offers it to the success callback, and then keeps it for the
    /// connection that follows. A protocol whose opening exchange selects
    /// per-connection behaviour reads it here instead of passing it through
    /// global or task-local state. Wireframe does not interpret the value.
    ///
    /// The result is `None` when `P` is not the server's preamble type, and
    /// for a connection that was not accepted by a server: a standalone
    /// [`crate::connection::ConnectionActor`], or a stream handed directly to
    /// [`crate::app::PreparedApp::handle_connection_result`]. A connection
    /// whose preamble failed to decode, or whose success callback rejected
    /// it, never reaches the application, so no context observes its value.
    ///
    /// The preamble is dropped when the connection ends. A clone of the
    /// context shares it, so a hook that keeps a clone keeps the preamble
    /// alive until the last clone is dropped.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::{ConnectionContext, WireframeProtocol};
    ///
    /// #[derive(bincode::Decode)]
    /// struct Hello {
    ///     sub_version: u16,
    /// }
    ///
    /// struct VersionedProtocol;
    ///
    /// impl WireframeProtocol for VersionedProtocol {
    ///     type Frame = Vec<u8>;
    ///     type ProtocolError = ();
    ///
    ///     fn before_send(&self, frame: &mut Vec<u8>, ctx: &mut ConnectionContext) {
    ///         // Branch on what this connection's own handshake negotiated.
    ///         if ctx
    ///             .preamble::<Hello>()
    ///             .is_some_and(|hello| hello.sub_version >= 2)
    ///         {
    ///             frame.push(0xff);
    ///         }
    ///     }
    /// }
    ///
    /// // Outside a server connection there is no preamble to report.
    /// assert!(ConnectionContext::default().preamble::<Hello>().is_none());
    /// ```
    #[must_use]
    pub fn preamble<P: Any>(&self) -> Option<&P> {
        self.preamble
            .as_ref()
            .and_then(DecodedPreamble::downcast_ref)
    }
    /// Return the handle to this connection's inactivity deadline.
    ///
    /// The handle is present when the application configured a deadline with
    /// [`WireframeApp::inactivity`](crate::app::WireframeApp::inactivity) and
    /// absent otherwise, including for a
    /// [`crate::connection::ConnectionActor`] driven directly. Clone it to
    /// re-arm or disarm the deadline from another task.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::hooks::ConnectionContext;
    ///
    /// assert!(ConnectionContext::default().inactivity().is_none());
    /// ```
    #[must_use]
    pub const fn inactivity(&self) -> Option<&InactivityHandle> { self.inactivity.as_ref() }
}

/// Trait encapsulating protocol-specific logic and callbacks.
///
/// `WireframeProtocol` declares its own `ProtocolError` type, and
/// [`crate::app::WireframeApp::with_protocol`] accepts any such type that is
/// `'static`. A
/// [`route_fallible_response`](crate::app::WireframeApp::route_fallible_response)
/// handler raises the error from a streamed reply as
/// [`WireframeError::Protocol`](crate::WireframeError::Protocol), and
/// [`handle_error`](Self::handle_error) receives the typed value. An error
/// raised that way must be `Debug + Send + Sync + 'static`.
///
/// The application carries the error between the two as an
/// [`ErasedProtocolError`], and matches on the value inside it: the hook runs
/// when that underlying value has the protocol's `ProtocolError` type, and
/// otherwise the mismatch is logged and the hook is skipped. Two cases follow
/// from that rule:
///
/// - A protocol that declares `ErasedProtocolError` as its `ProtocolError` receives every error,
///   whatever its underlying type, and inspects the value itself.
/// - A handler that raises an `ErasedProtocolError` is matched on the value it wraps, because
///   erasing an erased value does not nest it.
pub trait WireframeProtocol: Send + Sync + 'static {
    /// Frame type written to the socket.
    type Frame: FrameLike;
    /// Custom error type for protocol operations.
    ///
    /// A protocol with no typed errors declares `()`. When the protocol is
    /// installed via [`crate::app::WireframeApp::with_protocol`], the type
    /// must be `'static`, and a `route_fallible_response` handler must raise
    /// this same type for [`handle_error`](Self::handle_error) to receive it.
    /// A handler may also raise an [`ErasedProtocolError`] that wraps a value
    /// of this type. Declare [`ErasedProtocolError`] here to receive errors
    /// of every type.
    type ProtocolError;

    /// Called once when a new connection is established. The provided
    /// [`PushHandle`] may be stored by the implementation to enable
    /// asynchronous server pushes.
    ///
    /// On a prepared server connection this runs once per accepted connection,
    /// after the handle is published to the application's
    /// [`SessionRegistry`][crate::session::SessionRegistry] and before the
    /// actor starts, so frames queued here are delivered. The context carries
    /// the server-allocated [`ConnectionId`].
    /// Code that drives a [`ConnectionActor`][crate::connection::ConnectionActor]
    /// directly invokes the callback itself.
    fn on_connection_setup(&self, _handle: PushHandle<Self::Frame>, _ctx: &mut ConnectionContext) {}

    /// Invoked before application-response and connection-actor frames are
    /// written to the socket.
    ///
    /// The frame representation depends on which producer emits it:
    ///
    /// - For [`crate::app::WireframeApp`] handler responses, the hook receives the serialized,
    ///   codec-wrapped frame before codec encoding: the payload is fragmented if configured, then
    ///   serialized and passed through [`FrameCodec::wrap_payload`] before the hook runs. A custom
    ///   encoder may still add its own header or trailer after the hook runs, so the hook sees the
    ///   frame payload rather than the exact bytes written to the socket.
    /// - For frames emitted by the connection actor, such as server pushes, multi-packet channel
    ///   frames, and `stream_end_frame` output, the hook receives the frame in its already-built
    ///   `Self::Frame` form. `ConnectionActor::push_frame` runs the hook on the frame and then
    ///   appends it to the output; it does not serialize or codec-wrap the frame itself.
    ///
    /// The direct response helpers on [`crate::app::WireframeApp`]
    /// (`send_response`, `send_response_framed`, and
    /// `send_response_framed_with_codec`) write to a caller-supplied stream or
    /// framed sink instead of the connection output, and do not invoke this
    /// hook.
    ///
    /// In both of the paths above the hook may enlarge the frame (for example,
    /// to stamp a trailer). There is no implicit allowance for that growth:
    /// implementations **must** leave the frame within the codec's
    /// [`FrameCodec::max_frame_length`]. The default
    /// [`LengthDelimitedFrameCodec`] rejects an oversized frame with
    /// [`FramingError::OversizedFrame`], which surfaces as a send failure and
    /// ends the connection. A custom codec defines its own behaviour: it may
    /// return a different error, or not enforce the limit at all. Fragmented
    /// output is sized below the frame budget, but the resulting slack belongs
    /// to fragmentation overhead rather than to hooks.
    ///
    /// [`FrameCodec::wrap_payload`]: crate::codec::FrameCodec::wrap_payload
    /// [`FrameCodec::max_frame_length`]: crate::codec::FrameCodec::max_frame_length
    /// [`LengthDelimitedFrameCodec`]: crate::codec::LengthDelimitedFrameCodec
    /// [`FramingError::OversizedFrame`]: crate::codec::FramingError::OversizedFrame
    fn before_send(&self, _frame: &mut Self::Frame, _ctx: &mut ConnectionContext) {}

    /// Invoked when a request/response cycle completes.
    fn on_command_end(&self, _ctx: &mut ConnectionContext) {}

    /// Called when a streamed reply yields a
    /// [`crate::WireframeError::Protocol`].
    ///
    /// The failed stream ends without a terminator, so this hook is the
    /// protocol's chance to record why. A prepared server connection then
    /// stops serving requests, whereas a directly driven
    /// [`ConnectionActor`][crate::connection::ConnectionActor] keeps running.
    /// On a server connection the value is the one a
    /// `route_fallible_response` handler raised, provided that value, or the
    /// value inside an [`ErasedProtocolError`] the handler raised, has this
    /// protocol's `ProtocolError` type. A protocol whose `ProtocolError` is
    /// [`ErasedProtocolError`] receives the error whatever its type.
    ///
    /// ```rust
    /// use wireframe::hooks::{ConnectionContext, WireframeProtocol};
    ///
    /// #[derive(Debug)]
    /// enum QueryError {
    ///     Cancelled,
    ///     RowTooLarge { bytes: usize },
    /// }
    ///
    /// struct MyProtocol;
    ///
    /// impl WireframeProtocol for MyProtocol {
    ///     type Frame = Vec<u8>;
    ///     type ProtocolError = QueryError;
    ///
    ///     fn handle_error(&self, error: Self::ProtocolError, _ctx: &mut ConnectionContext) {
    ///         match error {
    ///             QueryError::Cancelled => tracing::info!("query cancelled"),
    ///             QueryError::RowTooLarge { bytes } => {
    ///                 tracing::error!(bytes, "row exceeded the frame budget");
    ///             }
    ///         }
    ///     }
    /// }
    /// ```
    fn handle_error(&self, _error: Self::ProtocolError, _ctx: &mut ConnectionContext) {}

    /// Produce a frame signalling end-of-stream.
    ///
    /// Implementations should set any protocol-specific flag indicating that
    /// no further frames will follow. Returning `None` omits the terminator
    /// frame, and the stream ends silently. The `before_send` hook runs for
    /// this frame if registered.
    fn stream_end_frame(&self, _ctx: &mut ConnectionContext) -> Option<Self::Frame> { None }

    /// Called when a connection's input ends part-way through a frame.
    ///
    /// A prepared server connection calls this hook once when its decoder
    /// reports that the peer closed mid-header or mid-frame, passing the
    /// structured [`EofError`] and the bytes that had arrived for the frame
    /// that never completed. A close at a frame boundary is a clean close and
    /// does not invoke the hook, so a call is evidence that data was lost.
    /// Transport failures and decode errors end the connection through their
    /// own paths and do not reach this hook either.
    ///
    /// Code that drives a [`ConnectionActor`][crate::connection::ConnectionActor]
    /// directly invokes the callback itself, either on this trait method or
    /// through [`ProtocolHooks::on_eof`].
    ///
    /// The `partial_data` parameter contains every byte the framed reader
    /// still held for the abandoned frame, including its length prefix. A
    /// custom decoder that consumes bytes before reporting its end-of-file
    /// condition yields only the bytes it left behind.
    ///
    /// # Examples
    ///
    /// ```rust,ignore
    /// use wireframe::{
    ///     codec::EofError,
    ///     hooks::{ConnectionContext, WireframeProtocol},
    /// };
    ///
    /// struct MyProtocol;
    ///
    /// impl WireframeProtocol for MyProtocol {
    ///     type Frame = Vec<u8>;
    ///     type ProtocolError = ();
    ///
    ///     fn on_eof(&self, error: &EofError, partial_data: &[u8], _ctx: &mut ConnectionContext) {
    ///         match error {
    ///             // A clean close at a frame boundary does not call this hook;
    ///             // the arm exists only so the match stays exhaustive.
    ///             EofError::CleanClose => {}
    ///             EofError::MidFrame { .. } => {
    ///                 tracing::warn!(
    ///                     partial_bytes = partial_data.len(),
    ///                     "connection closed mid-frame"
    ///                 );
    ///             }
    ///             EofError::MidHeader { .. } => {
    ///                 tracing::warn!("connection closed mid-header");
    ///             }
    ///         }
    ///     }
    /// }
    /// ```
    fn on_eof(&self, _error: &EofError, _partial_data: &[u8], _ctx: &mut ConnectionContext) {}

    /// Called when the connection's inactivity deadline expires.
    ///
    /// A prepared server connection calls this hook on its own task when the
    /// deadline configured with
    /// [`WireframeApp::inactivity`](crate::app::WireframeApp::inactivity) passes
    /// without the activity that re-arms it. No frame is part-written when it
    /// runs. The returned decision is applied to the deadline as soon as the
    /// hook returns; frames queued on `expiry` are then written to this
    /// connection, in order and through `before_send`. A re-armed period
    /// therefore starts before the write, and a closing connection ends only
    /// after the frames it owes have been written.
    ///
    /// The default closes the connection, which is also what happens when no
    /// protocol is installed. Return [`InactivityDecision::Rearm`] to wait
    /// another period, or [`InactivityDecision::Disarm`] to leave the deadline
    /// silent until activity arms it again.
    ///
    /// A [`ConnectionActor`][crate::connection::ConnectionActor] driven
    /// directly has no inactivity deadline and never calls this hook.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use wireframe::{
    ///     hooks::{ConnectionContext, WireframeProtocol},
    ///     inactivity::{InactivityDecision, InactivityExpiry},
    /// };
    ///
    /// struct Probing;
    ///
    /// impl WireframeProtocol for Probing {
    ///     type Frame = Vec<u8>;
    ///     type ProtocolError = ();
    ///
    ///     fn on_inactivity_expired(
    ///         &self,
    ///         expiry: &mut InactivityExpiry<Self::Frame>,
    ///         _ctx: &mut ConnectionContext,
    ///     ) -> InactivityDecision {
    ///         // Ask the peer whether it is still there, then wait once more.
    ///         expiry.push_frame(b"PING".to_vec());
    ///         InactivityDecision::Rearm
    ///     }
    /// }
    ///
    /// let mut expiry = InactivityExpiry::new(std::time::Duration::from_secs(60));
    /// let decision = Probing.on_inactivity_expired(&mut expiry, &mut ConnectionContext::default());
    ///
    /// assert_eq!(decision, InactivityDecision::Rearm);
    /// assert_eq!(expiry.into_frames(), vec![b"PING".to_vec()]);
    /// ```
    fn on_inactivity_expired(
        &self,
        _expiry: &mut InactivityExpiry<Self::Frame>,
        _ctx: &mut ConnectionContext,
    ) -> InactivityDecision {
        InactivityDecision::Close
    }
}
