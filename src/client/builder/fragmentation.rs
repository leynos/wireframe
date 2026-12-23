//! Client fragmentation and message-assembly configuration.
//!
//! The setters mirror the server's application builder. They are opt-in and
//! require a serializer that can carry the server-compatible
//! [`Envelope`](crate::app::Envelope) wire form, because both layers operate on
//! envelopes rather than on arbitrary serialized values.

use std::sync::Arc;

use super::WireframeClientBuilder;
use crate::{
    app::Envelope,
    client::assembly::EnvelopeOps,
    codec::FrameCodec,
    fragment::FragmentationConfig,
    frame::FrameMetadata,
    message::{DecodeWith, EncodeWith},
    message_assembler::MessageAssembler,
    serializer::Serializer,
};

impl<S, P, C, F> WireframeClientBuilder<S, P, C, F>
where
    S: Serializer + Send + Sync + FrameMetadata<Frame = Envelope>,
    Envelope: EncodeWith<S> + DecodeWith<S>,
    F: FrameCodec,
{
    /// Override the transport fragmentation configuration.
    ///
    /// `None` disables outbound fragmentation and inbound transport
    /// reassembly. An installed message assembler is retained and still runs
    /// after the (now trivial) fragment stage.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::num::NonZeroUsize;
    ///
    /// use wireframe::{client::WireframeClient, fragment::FragmentationConfig};
    ///
    /// let config = FragmentationConfig::for_frame_budget(
    ///     1024,
    ///     NonZeroUsize::new(16 * 1024).expect("non-zero"),
    ///     std::time::Duration::from_secs(30),
    /// )
    /// .expect("the frame budget has room for fragments");
    /// let builder = WireframeClient::builder().fragmentation(Some(config));
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn fragmentation(self, config: Option<FragmentationConfig>) -> Self {
        let mut builder = Self {
            fragmentation: config,
            ..self
        };
        builder.sync_envelope_ops();
        builder
    }

    /// Enable transport fragmentation using codec-derived defaults.
    ///
    /// The derived limits match the server's: fragment payloads fit the codec
    /// budget, at most 64 partial messages are retained, and abandoned partials
    /// expire after the shared default timeout. When the budget is too small to
    /// carry the fragment overhead, fragmentation stays disabled.
    ///
    /// Call this after configuring the codec so the defaults use its final
    /// frame length. Connection setup rechecks the encoded fragment against
    /// the codec actually installed there and rejects a configuration that no
    /// longer fits.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::WireframeClient;
    ///
    /// let builder = WireframeClient::builder().enable_fragmentation();
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn enable_fragmentation(self) -> Self {
        let config = crate::app::default_fragmentation(self.codec.max_frame_length());
        self.fragmentation(config)
    }

    /// Install a protocol [`MessageAssembler`] for inbound multi-frame
    /// messages.
    ///
    /// The assembler parses a per-frame header and Wireframe assembles the
    /// logical message under the same size and time bounds as the server. It
    /// applies to every inbound frame once installed, including stream
    /// terminators, so a protocol's assembler must accept each frame shape it
    /// can receive.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{
    ///     client::WireframeClient,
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
    /// let builder = WireframeClient::builder().with_message_assembler(DemoAssembler);
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn with_message_assembler(self, assembler: impl MessageAssembler + 'static) -> Self {
        let mut builder = Self {
            message_assembler: Some(Arc::new(assembler)),
            ..self
        };
        builder.sync_envelope_ops();
        builder
    }

    /// Rebuild the serializer-bound envelope operations for the configured
    /// layers.
    fn sync_envelope_ops(&mut self) {
        self.envelope_ops = if self.fragmentation.is_some() || self.message_assembler.is_some() {
            Some(EnvelopeOps::new())
        } else {
            None
        };
    }
}
