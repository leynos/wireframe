//! Verifies public client and routed-client APIs remain callable in const
//! contexts.
//!
//! Beyond the client configuration builders, the fixture pins const use of
//! `UnsolicitedRouter` construction and accessors, `RoutedResponseStream`
//! state accessors, and `UnsolicitedSinkError::should_recycle_connection()`.
//! `main` monomorphizes each item so the compiler const-evaluates the calls.

use std::time::Duration;

use tokio::net::TcpStream;
use tracing::Level;
use wireframe::{
    app::Envelope,
    client::{
        ClientCodecConfig,
        MultiplexConfig,

        CorrelationClassifier,
        RoutedResponseStream,
        SendStreamingConfig,
        SendStreamingOutcome,
        SocketOptions,
        TracingConfig,
        UnsolicitedRouter,
        UnsolicitedSinkError,
        WireframeClientBuilder,
    },
    frame::LengthFormat,
    serializer::BincodeSerializer,
};

const STREAMING_OUTCOME: SendStreamingOutcome = SendStreamingOutcome::new(3);
const STREAMING_FRAMES_SENT: u64 = STREAMING_OUTCOME.frames_sent();
const SINK_FULL_RECYCLES: bool = UnsolicitedSinkError::Full.should_recycle_connection();
const SINK_PENDING_KEEPS_CONNECTION: bool =
    UnsolicitedSinkError::RejectedPending.should_recycle_connection();

// Both public receiver types must compile the same const socket setters.
macro_rules! configure_socket_settings {
    ($target:expr, $keepalive:expr) => {{
        let configured = $target
            .nodelay(true)
            .keepalive(Some($keepalive))
            .send_buffer_size(2048)
            .recv_buffer_size(4096)
            .reuseaddr(true);

        #[cfg(all(
            unix,
            not(target_os = "solaris"),
            not(target_os = "illumos"),
            not(target_os = "cygwin"),
        ))]
        let configured = configured.reuseport(true);

        configured
    }};
}

const fn configure_socket_options(options: SocketOptions, keepalive: Duration) -> SocketOptions {
    configure_socket_settings!(options, keepalive)
}

const fn configure_codec(
    config: ClientCodecConfig,
    length_format: LengthFormat,
) -> (ClientCodecConfig, usize, LengthFormat) {
    let configured = config.length_format(length_format);
    (
        configured,
        configured.max_frame_length_value(),
        configured.length_format_value(),
    )
}

const fn configure_tracing(config: TracingConfig, level: Level) -> TracingConfig {
    config
        .with_connect_level(level)
        .with_connect_timing(true)
        .with_send_level(level)
        .with_send_timing(true)
        .with_receive_level(level)
        .with_receive_timing(true)
        .with_call_level(level)
        .with_call_timing(true)
        .with_streaming_level(level)
        .with_streaming_timing(true)
        .with_close_level(level)
        .with_close_timing(true)
        .with_all_levels(level)
        .with_all_timing(true)
}

const fn configure_multiplex(config: MultiplexConfig) -> (MultiplexConfig, usize) {
    let configured = config.max_pending(16);
    (configured, configured.max_pending_value())
}

const fn configure_streaming(
    config: SendStreamingConfig,
    timeout: Duration,
) -> (SendStreamingConfig, Option<usize>, Option<Duration>) {
    let configured = config.with_chunk_size(1024).with_timeout(timeout);
    (configured, configured.chunk_size(), configured.timeout())
}

const fn configure_builder_socket(
    builder: WireframeClientBuilder,
    socket_options: SocketOptions,
    keepalive: Duration,
) -> WireframeClientBuilder {
    configure_socket_settings!(builder.socket_options(socket_options), keepalive)
}

const fn configure_builder_codec_and_tracing(
    builder: WireframeClientBuilder,
    codec_config: ClientCodecConfig,
    tracing_config: TracingConfig,
    length_format: LengthFormat,
) -> WireframeClientBuilder {
    builder
        .codec_config(codec_config)
        .length_format(length_format)
        .tracing_config(tracing_config)
}

const fn build_unsolicited_router<P, K>(
    classifier: K,
    sender: tokio::sync::mpsc::Sender<P>,
) -> UnsolicitedRouter<P, K> {
    UnsolicitedRouter::new(classifier, sender)
}

const fn default_router<P>(sender: tokio::sync::mpsc::Sender<P>) -> UnsolicitedRouter<P> {
    build_unsolicited_router(CorrelationClassifier, sender)
}

const fn router_classifier<'a, P, K>(router: &'a UnsolicitedRouter<P, K>) -> &'a K {
    router.classifier()
}

const fn router_has_rejected<P, K>(router: &UnsolicitedRouter<P, K>) -> bool {
    router.has_rejected()
}

const fn router_take_rejected<P, K>(router: &mut UnsolicitedRouter<P, K>) -> Option<P> {
    router.take_rejected()
}

const fn routed_stream_state<'a>(
    stream: &RoutedResponseStream<'a, Envelope, BincodeSerializer, TcpStream, (), ClientCodecConfig>,
) -> (u64, bool, usize) {
    (
        stream.correlation_id(),
        stream.is_terminated(),
        stream.frame_count(),
    )
}

fn main() {
    let _ = (
        STREAMING_FRAMES_SENT,
        SINK_FULL_RECYCLES,
        SINK_PENDING_KEEPS_CONNECTION,
        build_unsolicited_router::<Envelope, CorrelationClassifier>,
        default_router::<Envelope>,
        router_classifier::<Envelope, CorrelationClassifier>,
        router_has_rejected::<Envelope, CorrelationClassifier>,
        router_take_rejected::<Envelope, CorrelationClassifier>,
        routed_stream_state,
        configure_socket_options,
        configure_codec,
        configure_multiplex,
        configure_tracing,
        configure_streaming,
        configure_builder_socket,
        configure_builder_codec_and_tracing,
    );
}
