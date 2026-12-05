//! Scripted-server runners for the client streaming behavioural modes.
//!
//! Each runner writes one mode's frames into an already-framed connection and
//! reports whether every write succeeded. Splitting them from the world keeps
//! the mode dispatch small enough for the cognitive-complexity gate.

use futures::SinkExt;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use super::{
    modes::{
        SHARED_RATE_LIMIT_CONTENTION_MARKER,
        SHARED_RATE_LIMIT_NO_CONTENTION_MARKER,
        StreamingServerMode,
    },
    server::{
        build_interleaved_priority_frames,
        build_rate_limited_priority_frames,
        send_data_and_terminator,
        send_data_frames,
        send_mismatch_frame,
    },
    types::{CorrelationId, MessageId, Payload, StreamTestEnvelope},
};

/// Serialize and send one frame.
async fn send_stream_frame<T>(
    framed_transport: &mut Framed<T, LengthDelimitedCodec>,
    frame: StreamTestEnvelope,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Ok(encoded_frame) = frame.serialize_to_bytes() else {
        return false;
    };
    framed_transport.send(encoded_frame).await.is_ok()
}

/// Serialize and send every frame, stopping at the first failure.
async fn send_stream_frames<T>(
    framed_transport: &mut Framed<T, LengthDelimitedCodec>,
    frames: Vec<StreamTestEnvelope>,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    for frame in frames {
        if !send_stream_frame(framed_transport, frame).await {
            return false;
        }
    }
    true
}

/// Emit the shared-rate-limit marker and the frames the limiter produced.
async fn send_shared_rate_limit_frames<T>(
    framed_transport: &mut Framed<T, LengthDelimitedCodec>,
    cid: CorrelationId,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Ok((generated_frames, was_blocked)) = build_rate_limited_priority_frames(cid).await else {
        return false;
    };

    let marker_value = if was_blocked {
        SHARED_RATE_LIMIT_CONTENTION_MARKER
    } else {
        SHARED_RATE_LIMIT_NO_CONTENTION_MARKER
    };
    let marker_frame =
        StreamTestEnvelope::data(MessageId::new(250), cid, Payload::new(vec![marker_value]));
    if !send_stream_frame(framed_transport, marker_frame).await {
        return false;
    }

    send_stream_frames(framed_transport, generated_frames).await
}

/// Run the scripted frames for `mode` on `framed_transport`.
pub(super) async fn run_streaming_mode<T>(
    framed_transport: &mut Framed<T, LengthDelimitedCodec>,
    mode: StreamingServerMode,
    cid: CorrelationId,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    match mode {
        StreamingServerMode::Normal { .. }
        | StreamingServerMode::UnstampedTerminator { .. }
        | StreamingServerMode::ForeignTerminator { .. } => {
            run_terminated_stream(framed_transport, mode, cid).await
        }
        StreamingServerMode::ControlInterleaved => {
            run_control_interleaved(framed_transport, cid).await
        }
        StreamingServerMode::InterleavedPriorities => {
            run_interleaved_priorities(framed_transport, cid).await
        }
        StreamingServerMode::Mismatch
        | StreamingServerMode::Disconnect { .. }
        | StreamingServerMode::SharedRateLimit => run_other_mode(framed_transport, mode, cid).await,
    }
}

/// Send data frames followed by the terminator the mode selects.
async fn run_terminated_stream<T>(
    framed_transport: &mut Framed<T, LengthDelimitedCodec>,
    mode: StreamingServerMode,
    cid: CorrelationId,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (data_count, terminator) = match mode {
        StreamingServerMode::Normal { data_count } => {
            (data_count, StreamTestEnvelope::terminator(cid))
        }
        StreamingServerMode::UnstampedTerminator { data_count } => (
            data_count,
            StreamTestEnvelope::terminator_without_correlation(),
        ),
        StreamingServerMode::ForeignTerminator { data_count } => {
            let foreign = CorrelationId::new(cid.get() + 999);
            (data_count, StreamTestEnvelope::terminator(foreign))
        }
        _ => return false,
    };
    send_data_and_terminator(framed_transport, cid, data_count, &terminator).await;
    true
}

/// Send the scripted control-interleaved sequence.
async fn run_control_interleaved<T>(
    framed_transport: &mut Framed<T, LengthDelimitedCodec>,
    cid: CorrelationId,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let frames = vec![
        StreamTestEnvelope::data(MessageId::new(1), cid, Payload::new(vec![1])),
        StreamTestEnvelope::data(MessageId::new(200), cid, Payload::new(vec![200])),
        StreamTestEnvelope::data(MessageId::new(2), cid, Payload::new(vec![2])),
        StreamTestEnvelope::data(MessageId::new(201), cid, Payload::new(vec![201])),
        StreamTestEnvelope::terminator(cid),
    ];
    send_stream_frames(framed_transport, frames).await
}

/// Emit frames generated by interleaving high- and low-priority queues.
async fn run_interleaved_priorities<T>(
    framed_transport: &mut Framed<T, LengthDelimitedCodec>,
    cid: CorrelationId,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Ok(generated_frames) = build_interleaved_priority_frames(cid).await else {
        return false;
    };
    send_stream_frames(framed_transport, generated_frames).await
}

/// Run the modes that neither script a terminator nor generate priority
/// traffic.
async fn run_other_mode<T>(
    framed_transport: &mut Framed<T, LengthDelimitedCodec>,
    mode: StreamingServerMode,
    cid: CorrelationId,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    match mode {
        StreamingServerMode::Mismatch => {
            send_mismatch_frame(framed_transport, cid).await;
            true
        }
        StreamingServerMode::Disconnect { data_count } => {
            send_data_frames(framed_transport, cid, data_count).await;
            true
        }
        StreamingServerMode::SharedRateLimit => {
            send_shared_rate_limit_frames(framed_transport, cid).await
        }
        _ => false,
    }
}
