//! Codec configuration methods for `WireframeClientBuilder`.

use super::WireframeClientBuilder;
use crate::{
    client::ClientCodecConfig,
    codec::FrameCodec,
    frame::LengthFormat,
    serializer::Serializer,
};

impl<S, P, C, F, T> WireframeClientBuilder<S, P, C, F, T>
where
    S: Serializer + Send + Sync,
{
    /// Replace the frame codec used for framing I/O.
    ///
    /// Pass the same [`FrameCodec`] that the server installs with
    /// [`WireframeApp::with_codec`](crate::app::WireframeApp::with_codec) so
    /// both ends of the connection share one framing definition. Every other
    /// builder setting is kept.
    ///
    /// The length-prefix settings ([`codec_config`](Self::codec_config),
    /// [`max_frame_length`](Self::max_frame_length), and
    /// [`length_format`](Self::length_format)) describe
    /// [`ClientCodecConfig`] only, so they are unavailable once a codec of
    /// another type is selected; configure that codec before passing it in.
    ///
    /// A fragmentation configuration installed before this call is retained.
    /// Connection setup validates it against the installed codec's payload
    /// budget and returns [`crate::client::ClientError::IncompatibleFragmentation`]
    /// when the encoded fragment would not fit, so a smaller codec cannot emit
    /// oversized fragments.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{client::WireframeClientBuilder, codec::examples::MysqlFrameCodec};
    ///
    /// let builder = WireframeClientBuilder::new().with_codec(MysqlFrameCodec::new(4096));
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn with_codec<F2: FrameCodec>(self, codec: F2) -> WireframeClientBuilder<S, P, C, F2, T> {
        WireframeClientBuilder {
            serializer: self.serializer,
            codec,
            socket_options: self.socket_options,
            preamble_config: self.preamble_config,
            preamble_timeout: self.preamble_timeout,
            lifecycle_hooks: self.lifecycle_hooks,
            request_hooks: self.request_hooks,
            tracing_config: self.tracing_config,
            fragmentation: self.fragmentation,
            message_assembler: self.message_assembler,
            envelope_ops: self.envelope_ops,
        }
    }
}

impl<S, P, C, T> WireframeClientBuilder<S, P, C, ClientCodecConfig, T>
where
    S: Serializer + Send + Sync,
{
    /// Configure codec settings for the connection.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::{ClientCodecConfig, WireframeClientBuilder};
    ///
    /// let codec = ClientCodecConfig::default().max_frame_length(2048);
    /// let builder = WireframeClientBuilder::new().codec_config(codec);
    /// let _ = builder;
    /// ```
    #[must_use]
    pub const fn codec_config(mut self, codec_config: ClientCodecConfig) -> Self {
        self.codec = codec_config;
        self
    }

    /// Configure the maximum frame length for the connection.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::client::WireframeClientBuilder;
    ///
    /// let builder = WireframeClientBuilder::new().max_frame_length(2048);
    /// let _ = builder;
    /// ```
    #[must_use]
    pub fn max_frame_length(mut self, max_frame_length: usize) -> Self {
        self.codec = self.codec.max_frame_length(max_frame_length);
        self
    }

    /// Configure the length prefix format for the connection.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::{client::WireframeClientBuilder, frame::LengthFormat};
    ///
    /// let builder = WireframeClientBuilder::new().length_format(LengthFormat::u16_be());
    /// let _ = builder;
    /// ```
    #[must_use]
    pub const fn length_format(mut self, length_format: LengthFormat) -> Self {
        self.codec = self.codec.length_format(length_format);
        self
    }
}
