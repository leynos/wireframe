//! Client failure-classification evidence for fragmented sends.
//!
//! Preparation failures, per-fragment hook rejections and transport write
//! failures must each produce a single error notification, stop sending and
//! never retry or emit a later fragment.

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, DuplexStream, ReadBuf};

use super::send_streaming_infra::spawn_receiving_server;
use crate::{
    app::Envelope,
    byte_order::read_network_u32,
    client::{ClientError, ClientHookError, FrameOrigin, WireframeClient},
    fragment::decode_fragment_payload,
    serializer::{BincodeSerializer, Serializer},
};

/// Result alias for fallible fragment failure tests.
type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Decode one received frame into its envelope.
fn decode_envelope(frame: &[u8]) -> TestResult<Envelope> {
    let (envelope, _consumed) = BincodeSerializer.deserialize(frame)?;
    Ok(envelope)
}

/// Split length-delimited frames without using the client codec.
fn split_frames(wire: &[u8]) -> TestResult<Vec<&[u8]>> {
    let mut frames = Vec::new();
    let mut position = 0usize;
    while position < wire.len() {
        let prefix = wire
            .get(position..position + 4)
            .ok_or("truncated frame length prefix")?;
        let prefix_bytes: [u8; 4] = prefix.try_into()?;
        let length = usize::try_from(read_network_u32(prefix_bytes))?;
        let start = position + 4;
        let end = start.checked_add(length).ok_or("frame length overflow")?;
        let frame = wire.get(start..end).ok_or("truncated frame payload")?;
        frames.push(frame);
        position = end;
    }
    Ok(frames)
}

/// Client stream wrapper whose second frame write fails with a broken pipe.
struct FailingWriteStream {
    /// Wrapped duplex stream.
    inner: DuplexStream,
    /// Number of complete writes accepted before every later attempt fails.
    accepted_before_failure: usize,
    /// Complete writes observed, accepted and failed alike.
    attempts: Arc<AtomicUsize>,
}

impl FailingWriteStream {
    /// Wrap `inner` so the write after `accepted_before_failure` accepted
    /// writes fails.
    const fn new(
        inner: DuplexStream,
        accepted_before_failure: usize,
        attempts: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            inner,
            accepted_before_failure,
            attempts,
        }
    }
}

impl AsyncRead for FailingWriteStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for FailingWriteStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.attempts.load(Ordering::SeqCst) >= this.accepted_before_failure {
            this.attempts.fetch_add(1, Ordering::SeqCst);
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "test transport fails its second write",
            )));
        }
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Ready(Ok(written)) => {
                if written == buf.len() {
                    this.attempts.fetch_add(1, Ordering::SeqCst);
                }
                Poll::Ready(Ok(written))
            }
            Poll::Ready(Err(error)) => {
                this.attempts.fetch_add(1, Ordering::SeqCst);
                Poll::Ready(Err(error))
            }
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Check the sole frame observed after a second-fragment hook rejection.
fn verify_first_fragment_was_sent(frames: &[Vec<u8>]) -> TestResult {
    if frames.len() != 1 {
        return Err(format!("expected one sent fragment, got {} frames", frames.len()).into());
    }
    let envelope = decode_envelope(frames.first().ok_or("missing first fragment")?)?;
    let (header, suffix) = decode_fragment_payload(envelope.payload_bytes())?
        .ok_or("the sent frame must carry a fragment header")?;
    if header.fragment_index().get() != 0 {
        return Err("the first fragment must carry index zero".into());
    }
    if header.is_last_fragment() {
        return Err("the first fragment must not claim to be last".into());
    }
    if suffix.is_empty() {
        return Err("the first fragment must carry payload bytes".into());
    }
    Ok(())
}

/// A hook rejection on the second fragment stops the send after the first.
#[tokio::test]
async fn shared_packet_client_hook_rejection_stops_after_first_fragment() -> TestResult {
    let server = spawn_receiving_server().await?;
    let ((error, observed_hook_calls, observed_notifications), frames) =
        server.run_guarded(send_hook_rejected_request).await?;
    match error {
        ClientError::HookRejected { origin, .. } => {
            if origin != FrameOrigin::Request {
                return Err("hook rejection must name the request direction".into());
            }
        }
        other => return Err(format!("expected HookRejected, got {other:?}").into()),
    }
    if observed_hook_calls != 2 {
        return Err(format!("expected two hook calls, got {observed_hook_calls}").into());
    }
    if observed_notifications != 1 {
        return Err(format!(
            "the error hook must notify exactly once, got {observed_notifications}"
        )
        .into());
    }
    verify_first_fragment_was_sent(&frames)
}

/// Connect a fragmenting client whose hook rejects the second fragment.
async fn send_hook_rejected_request(
    addr: std::net::SocketAddr,
) -> crate::testkit::TestResult<(ClientError, usize, usize)> {
    let notifications = Arc::new(AtomicUsize::new(0));
    let hook_calls = Arc::new(AtomicUsize::new(0));
    let error_counter = Arc::clone(&notifications);
    let hook_counter = Arc::clone(&hook_calls);
    let mut client = WireframeClient::builder()
        .enable_fragmentation()
        .try_before_send(move |_ctx| {
            let call = hook_counter.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                Ok(())
            } else {
                Err(ClientHookError::new("second fragment rejected"))
            }
        })
        .on_error(move |_error| {
            let counter = error_counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        })
        .connect(addr)
        .await?;
    let payload = vec![0xa5_u8; 2048];
    let error = client
        .send(&Envelope::new(7, Some(3), payload))
        .await
        .expect_err("the second fragment hook must reject");
    let observed_hook_calls = hook_calls.load(Ordering::SeqCst);
    let observed_notifications = notifications.load(Ordering::SeqCst);
    // Drop the client so the server observes EOF and can be joined.
    drop(client);
    Ok((error, observed_hook_calls, observed_notifications))
}

/// Check the wire bytes observed after a second-fragment transport failure.
fn verify_partial_write_wire(wire: &[u8], payload: &[u8], cap: usize) -> TestResult {
    let frames = split_frames(wire)?;
    if frames.len() != 1 {
        return Err(format!("expected one received fragment, got {}", frames.len()).into());
    }
    let envelope = decode_envelope(frames.first().ok_or("missing first fragment")?)?;
    let (header, suffix) = decode_fragment_payload(envelope.payload_bytes())?
        .ok_or("the sent frame must carry a fragment header")?;
    if header.fragment_index().get() != 0 {
        return Err("the first fragment must carry index zero".into());
    }
    if header.is_last_fragment() {
        return Err("the first fragment must not claim to be last".into());
    }
    if suffix.len() != cap {
        return Err(format!(
            "the first fragment must carry {cap} payload bytes, got {}",
            suffix.len()
        )
        .into());
    }
    if suffix != payload.get(..cap).ok_or("payload shorter than the cap")? {
        return Err("the first fragment must carry the leading payload bytes".into());
    }
    Ok(())
}

/// A transport failure on the second fragment is a partial write that stops.
#[tokio::test]
async fn shared_packet_client_partial_write_stops_after_first_fragment() -> TestResult {
    let default_config =
        crate::app::default_fragmentation(1024).ok_or("default fragmentation disabled")?;
    let cap = default_config.fragment_payload_cap.get();
    let payload = vec![0xa5_u8; cap.saturating_mul(2).saturating_add(1)];
    let (client_stream, mut server_stream) = tokio::io::duplex(1024 * 1024);
    let attempts = Arc::new(AtomicUsize::new(0));
    let stream = FailingWriteStream::new(client_stream, 1, Arc::clone(&attempts));
    let notifications = Arc::new(AtomicUsize::new(0));
    let error_counter = Arc::clone(&notifications);
    let mut client = WireframeClient::builder()
        .enable_fragmentation()
        .for_stream::<FailingWriteStream>()
        .on_error(move |_error| {
            let counter = error_counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        })
        .connect_with(stream)
        .await?;
    let error = client
        .send(&Envelope::new(7, Some(3), payload.clone()))
        .await
        .expect_err("the second fragment write must fail");
    match error {
        ClientError::PartialWrite { frames_sent, .. } => {
            if frames_sent != 1 {
                return Err(format!(
                    "partial write must report one complete frame, got {frames_sent}"
                )
                .into());
            }
        }
        other => return Err(format!("expected PartialWrite, got {other:?}").into()),
    }
    let observed_attempts = attempts.load(Ordering::SeqCst);
    if observed_attempts != 2 {
        return Err(format!(
            "the client must stop after the second write failure, got {observed_attempts} attempts"
        )
        .into());
    }
    let observed_notifications = notifications.load(Ordering::SeqCst);
    if observed_notifications != 1 {
        return Err(format!(
            "the error hook must notify exactly once, got {observed_notifications}"
        )
        .into());
    }
    drop(client);
    let mut wire = Vec::new();
    server_stream.read_to_end(&mut wire).await?;
    verify_partial_write_wire(&wire, &payload, cap)
}
