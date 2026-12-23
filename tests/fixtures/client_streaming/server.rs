//! Test server helper functions for client streaming BDD tests.

use std::time::Duration;

use futures::{FutureExt, SinkExt};
use tokio::{sync::mpsc, time};
use tokio_util::{
    codec::{Framed, LengthDelimitedCodec},
    sync::CancellationToken,
};
use wireframe::{
    connection::{ConnectionActor, ConnectionChannels, FairnessConfig},
    hooks::{ConnectionContext, CustomProtocolHooks, ProtocolHooks},
    push::{PushHandle, PushQueues},
};

use super::{
    TestResult,
    types::{CorrelationId, MessageId, Payload, StreamTestEnvelope},
};

/// Send a single frame with a mismatched correlation ID.
///
/// Returns `false` when the frame cannot be serialized or written.
pub(crate) async fn send_mismatch_frame<T>(
    framed: &mut Framed<T, LengthDelimitedCodec>,
    cid: CorrelationId,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let bad = StreamTestEnvelope::data(
        MessageId::new(1),
        CorrelationId::new(cid.get() + 999),
        Payload::new(vec![99]),
    );
    let Ok(encoded) = bad.serialize_to_bytes() else {
        return false;
    };
    framed.send(encoded).await.is_ok()
}

/// Send `count` data frames with payload `[1], [2], ..., [count]`.
///
/// Returns `false` when a frame cannot be built, serialized, or written.
pub(crate) async fn send_data_frames<T>(
    framed: &mut Framed<T, LengthDelimitedCodec>,
    cid: CorrelationId,
    count: usize,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    for i in 1..=count {
        let Ok(id) = u32::try_from(i) else {
            return false;
        };
        let Ok(payload_byte) = u8::try_from(i) else {
            return false;
        };
        let frame =
            StreamTestEnvelope::data(MessageId::new(id), cid, Payload::new(vec![payload_byte]));
        let Ok(encoded) = frame.serialize_to_bytes() else {
            return false;
        };
        if framed.send(encoded).await.is_err() {
            return false;
        }
    }
    true
}

/// Send one terminator frame.
///
/// Returns `false` when the frame cannot be serialized or written.
async fn send_terminator<T>(
    framed: &mut Framed<T, LengthDelimitedCodec>,
    terminator: &StreamTestEnvelope,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Ok(encoded) = terminator.serialize_to_bytes() else {
        return false;
    };
    framed.send(encoded).await.is_ok()
}

/// Send `count` data frames followed by `terminator`.
///
/// Returns `false` when any frame fails to build, serialize, or write.
pub(crate) async fn send_data_and_terminator<T>(
    framed: &mut Framed<T, LengthDelimitedCodec>,
    cid: CorrelationId,
    count: usize,
    terminator: &StreamTestEnvelope,
) -> bool
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if !send_data_frames(framed, cid, count).await {
        return false;
    }
    send_terminator(framed, terminator).await
}

fn stream_terminator() -> StreamTestEnvelope {
    StreamTestEnvelope::terminator_without_correlation()
}

fn hooks_with_stream_end() -> ProtocolHooks<StreamTestEnvelope, ()> {
    CustomProtocolHooks {
        stream_end: Some(Box::new(|_ctx: &mut ConnectionContext| {
            Some(stream_terminator())
        })),
        ..CustomProtocolHooks::default()
    }
    .into()
}

struct PausedTimeGuard;

impl PausedTimeGuard {
    fn pause() -> Self {
        time::pause();
        Self
    }
}

impl Drop for PausedTimeGuard {
    fn drop(&mut self) { time::resume(); }
}

async fn push_interleaved_test_messages(
    push_handle: &PushHandle<StreamTestEnvelope>,
    cid: CorrelationId,
) -> TestResult {
    push_handle
        .push_high_priority(StreamTestEnvelope::data(
            MessageId::new(1),
            cid,
            Payload::new(vec![1]),
        ))
        .await?;
    push_handle
        .push_high_priority(StreamTestEnvelope::data(
            MessageId::new(3),
            cid,
            Payload::new(vec![3]),
        ))
        .await?;
    push_handle
        .push_low_priority(StreamTestEnvelope::data(
            MessageId::new(2),
            cid,
            Payload::new(vec![2]),
        ))
        .await?;
    push_handle
        .push_low_priority(StreamTestEnvelope::data(
            MessageId::new(4),
            cid,
            Payload::new(vec![4]),
        ))
        .await?;
    Ok(())
}

async fn setup_multi_packet_test_channel(
    cid: CorrelationId,
) -> TestResult<mpsc::Receiver<StreamTestEnvelope>> {
    let (tx, rx) = mpsc::channel(4);
    tx.send(StreamTestEnvelope::data(
        MessageId::new(10),
        cid,
        Payload::new(vec![10]),
    ))
    .await?;
    tx.send(StreamTestEnvelope::data(
        MessageId::new(11),
        cid,
        Payload::new(vec![11]),
    ))
    .await?;
    drop(tx);
    Ok(rx)
}

/// Build frames using the connection actor with fairness enabled so
/// low-priority traffic interleaves with high-priority bursts.
pub(crate) async fn build_interleaved_priority_frames(
    cid: CorrelationId,
) -> TestResult<Vec<StreamTestEnvelope>> {
    let (queues, handle) = PushQueues::<StreamTestEnvelope>::builder()
        .high_capacity(8)
        .low_capacity(8)
        .unlimited()
        .build()?;
    let push_handle = handle.clone();

    let mut actor = ConnectionActor::with_hooks(
        ConnectionChannels::new(queues, handle),
        None,
        CancellationToken::new(),
        hooks_with_stream_end(),
    );
    actor.set_fairness(FairnessConfig {
        max_high_before_low: 1,
        time_slice: None,
    });

    push_interleaved_test_messages(&push_handle, cid).await?;
    let rx = setup_multi_packet_test_channel(cid).await?;

    actor
        .set_multi_packet_with_correlation(Some(rx), Some(cid.get()))
        .map_err(|e| format!("set_multi_packet_with_correlation failed: {e}"))?;
    drop(push_handle);

    let mut out = Vec::new();
    actor
        .run(&mut out)
        .await
        .map_err(|e| format!("connection actor run failed: {e:?}"))?;
    Ok(out)
}

/// Build frames with a shared one-token-per-second rate limiter.
///
/// Returns the produced frames and whether the low-priority push was observed
/// as blocked until the refill window.
pub(crate) async fn build_rate_limited_priority_frames(
    cid: CorrelationId,
) -> TestResult<(Vec<StreamTestEnvelope>, bool)> {
    let _paused_time = PausedTimeGuard::pause();

    let (queues, handle) = PushQueues::<StreamTestEnvelope>::builder()
        .high_capacity(4)
        .low_capacity(4)
        .rate(Some(1))
        .build()?;
    let push_handle = handle.clone();

    let mut actor = ConnectionActor::with_hooks(
        ConnectionChannels::new(queues, handle),
        None,
        CancellationToken::new(),
        hooks_with_stream_end(),
    );

    push_handle
        .push_high_priority(StreamTestEnvelope::data(
            MessageId::new(1),
            cid,
            Payload::new(vec![1]),
        ))
        .await?;

    let mut blocked_low = Some(
        push_handle
            .push_low_priority(StreamTestEnvelope::data(
                MessageId::new(2),
                cid,
                Payload::new(vec![2]),
            ))
            .boxed(),
    );
    tokio::task::yield_now().await;
    let Some(blocked_low_future) = blocked_low.as_mut() else {
        return Err("missing low-priority push future".into());
    };
    let was_blocked = match blocked_low_future.as_mut().now_or_never() {
        Some(Ok(())) => false,
        Some(Err(e)) => return Err(e.into()),
        None => true,
    };
    if was_blocked {
        time::advance(Duration::from_secs(1)).await;
        let Some(fut) = blocked_low.take() else {
            return Err("missing low-priority push future while blocked".into());
        };
        fut.await?;
    }
    let _ = blocked_low.take();
    drop(blocked_low);

    let (tx, rx) = mpsc::channel(1);
    drop(tx);
    actor
        .set_multi_packet_with_correlation(Some(rx), Some(cid.get()))
        .map_err(|e| format!("set_multi_packet_with_correlation failed: {e}"))?;
    drop(push_handle);

    let mut out = Vec::new();
    actor
        .run(&mut out)
        .await
        .map_err(|e| format!("connection actor run failed: {e:?}"))?;

    Ok((out, was_blocked))
}
