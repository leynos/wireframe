//! Protocol and message assembly configuration for `WireframeApp`.

use std::sync::Arc;

use super::WireframeApp;
use crate::{
    app::Packet,
    codec::FrameCodec,
    hooks::{ErasedProtocol, ErasedProtocolError, ProtocolHooks, WireframeProtocol},
    message_assembler::MessageAssembler,
    serializer::Serializer,
};

impl<S, C, E, F> WireframeApp<S, C, E, F>
where
    S: Serializer + Send + Sync,
    C: Send + 'static,
    E: Packet,
    F: FrameCodec,
{
    /// Install a [`WireframeProtocol`] implementation.
    ///
    /// The protocol defines hooks for connection setup, frame modification, and
    /// command completion. It is wrapped in an [`Arc`] and stored for later use
    /// by the connection actor and the application response pipeline.
    ///
    /// A fresh [`ProtocolHooks`] value is built for each connection. The
    /// `before_send` hook runs for every `WireframeApp` handler response frame
    /// after serialization and codec wrapping, immediately before the frame is
    /// written to the transport. Because handler responses are driven through
    /// the per-connection [`crate::connection::ConnectionActor`], the
    /// `on_command_end`, stream-end terminator, and error hooks also run on the
    /// application path. Connection setup runs once per connection before the
    /// response actor starts, and the end-of-file hook runs when a connection's
    /// input ends mid-header or mid-frame. The direct response helpers on
    /// [`WireframeApp`] bypass `before_send` because they write to a
    /// caller-supplied stream.
    ///
    /// The protocol may declare any `'static` `ProtocolError` type. The
    /// builder is not generic over it: the protocol is stored behind an
    /// adapter that accepts an [`ErasedProtocolError`] and recovers the typed
    /// value before calling [`handle_error`](WireframeProtocol::handle_error).
    /// A [`route_fallible_response`](Self::route_fallible_response) handler
    /// raises the error from a streamed reply. The error must be
    /// `Debug + Send + Sync + 'static`. The hook runs when the erased value
    /// has the protocol's own `ProtocolError` type, whether the handler
    /// raised that type directly or raised an [`ErasedProtocolError`] that
    /// wraps it; a value of any other type is logged by type name and skips
    /// the hook. A protocol that declares [`ErasedProtocolError`] itself
    /// receives every error.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use wireframe::{
    ///     app::WireframeApp,
    ///     hooks::{ConnectionContext, WireframeProtocol},
    /// };
    ///
    /// #[derive(Debug)]
    /// struct QueryCancelled;
    ///
    /// struct QueryProtocol;
    ///
    /// impl WireframeProtocol for QueryProtocol {
    ///     type Frame = bytes::Bytes;
    ///     type ProtocolError = QueryCancelled;
    ///
    ///     fn handle_error(&self, error: QueryCancelled, _ctx: &mut ConnectionContext) {
    ///         tracing::warn!(?error, "streamed reply failed");
    ///     }
    /// }
    ///
    /// let app: WireframeApp = WireframeApp::new()
    ///     .expect("builder")
    ///     .with_protocol(QueryProtocol);
    /// let _ = app;
    /// ```
    #[must_use]
    pub fn with_protocol<P>(self, protocol: P) -> Self
    where
        P: WireframeProtocol<Frame = F::Frame>,
        P::ProtocolError: 'static,
    {
        Self {
            protocol: Some(Arc::new(ErasedProtocol::new(protocol))),
            ..self
        }
    }

    /// Install a [`MessageAssembler`] implementation.
    ///
    /// The assembler parses protocol-specific frame headers for multi-frame
    /// request assembly on the inbound pipeline. Wireframe applies the hook
    /// after any transport fragmentation reassembly and before handler
    /// dispatch, producing one buffered request per completed assembly. The
    /// runtime creates no streaming request body from an assembled message, so
    /// handlers never receive `RequestParts` plus a body stream from this
    /// hook.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use wireframe::{
    ///     app::WireframeApp,
    ///     message_assembler::{MessageAssembler, ParsedFrameHeader},
    /// };
    ///
    /// struct DemoAssembler;
    ///
    /// impl MessageAssembler for DemoAssembler {
    ///     fn parse_frame_header(&self, _payload: &[u8]) -> Result<ParsedFrameHeader, std::io::Error> {
    ///         Err(std::io::Error::new(
    ///             std::io::ErrorKind::InvalidData,
    ///             "unimplemented",
    ///         ))
    ///     }
    /// }
    ///
    /// let app: WireframeApp = WireframeApp::new()
    ///     .expect("builder")
    ///     .with_message_assembler(DemoAssembler);
    /// let _ = app;
    /// ```
    #[must_use]
    pub fn with_message_assembler(self, assembler: impl MessageAssembler + 'static) -> Self {
        Self {
            message_assembler: Some(Box::new(assembler)),
            ..self
        }
    }

    /// Get a clone of the configured protocol, if any.
    ///
    /// Returns `None` if no protocol was installed via [`with_protocol`](Self::with_protocol).
    /// The returned object is the builder's adapter around the installed
    /// protocol, so its `ProtocolError` is [`ErasedProtocolError`] whatever
    /// type the protocol declares.
    #[must_use]
    pub fn protocol(
        &self,
    ) -> Option<Arc<dyn WireframeProtocol<Frame = F::Frame, ProtocolError = ErasedProtocolError>>>
    {
        self.protocol.clone()
    }

    /// Return protocol hooks derived from the installed protocol.
    ///
    /// If no protocol is installed, returns default (no-op) hooks.
    #[must_use]
    pub fn protocol_hooks(&self) -> ProtocolHooks<F::Frame, ErasedProtocolError> {
        self.protocol
            .as_ref()
            .map_or_else(ProtocolHooks::default, ProtocolHooks::from_protocol)
    }

    /// Get the configured message assembler, if any.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use wireframe::{
    ///     app::WireframeApp,
    ///     message_assembler::{MessageAssembler, ParsedFrameHeader},
    /// };
    ///
    /// struct DemoAssembler;
    ///
    /// impl MessageAssembler for DemoAssembler {
    ///     fn parse_frame_header(&self, _payload: &[u8]) -> Result<ParsedFrameHeader, std::io::Error> {
    ///         Err(std::io::Error::new(
    ///             std::io::ErrorKind::InvalidData,
    ///             "unimplemented",
    ///         ))
    ///     }
    /// }
    ///
    /// let app: WireframeApp = WireframeApp::new()
    ///     .expect("builder")
    ///     .with_message_assembler(DemoAssembler);
    /// assert!(app.message_assembler().is_some());
    /// ```
    ///
    /// The accessor borrows the application-owned assembler. It deliberately
    /// does not hand out a cloneable handle: the assembler is immutable and
    /// only called through `&self`, so a caller that needs to invoke it can do
    /// so through the returned reference. This is the
    /// [#598](https://github.com/leynos/wireframe/issues/598) disposition and
    /// replaces the former `Option<&Arc<dyn MessageAssembler>>` return type in
    /// the 0.4.0 release.
    #[must_use]
    pub fn message_assembler(&self) -> Option<&dyn MessageAssembler> {
        self.message_assembler.as_deref()
    }
}
