//! Acceptance tests for running the client over a caller-supplied stream.
//!
//! The peer is an in-memory duplex stream, so no TCP socket is involved. The
//! tests cover a normal request/reply, recovering the transport with preamble
//! leftovers, and recovering bytes the frame reader had already buffered.
#![cfg(not(loom))]
#![forbid(unsafe_code)]

use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use futures::{FutureExt, SinkExt, StreamExt};
use rstest::rstest;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf, duplex},
    time::timeout,
};
use tokio_util::codec::{Framed, LengthDelimitedCodec};
use wireframe::client::{ClientError, WireframeClient};
use wireframe_testing::TestResult;

/// Preamble sent by the client before framing starts.
#[derive(Debug, Clone, PartialEq, Eq, bincode::Encode, bincode::BorrowDecode)]
struct TestPreamble {
    /// Always `TEST`.
    magic: [u8; 4],
    /// Arbitrary version number.
    version: u16,
}

impl TestPreamble {
    const MAGIC: [u8; 4] = *b"TEST";

    fn new(version: u16) -> Self {
        Self {
            magic: Self::MAGIC,
            version,
        }
    }
}

/// Fixed-size server acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, bincode::Encode, bincode::BorrowDecode)]
struct ServerAck(u32);

/// Ping/pong payload used by the duplex echo peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, bincode::Encode, bincode::BorrowDecode)]
struct Ping(u64);

/// Upper bound for every step so a regression fails instead of hanging.
const STEP_TIMEOUT: Duration = Duration::from_secs(2);

/// Bytes the peer writes immediately after its acknowledgement.
const RAW_TAIL: &[u8] = b"HTXF";
/// Additional bytes the peer writes after the transport is recovered.
const RAW_AFTER_HANDOVER: &[u8] = b"-TAIL";

/// Echo every length-delimited frame back to the client.
async fn echo_frames(mut stream: DuplexStream) -> io::Result<()> {
    let mut framed = Framed::new(&mut stream, LengthDelimitedCodec::new());
    while let Some(frame) = framed.next().await {
        framed.send(frame?.freeze()).await?;
    }
    Ok(())
}

/// A duplex stream whose flush can be made to fail on demand.
struct FailingFlushStream {
    /// The stream used for ordinary I/O.
    inner: DuplexStream,
    /// When set, `poll_flush` reports an injected failure.
    fail_flush: Arc<AtomicBool>,
}

impl AsyncRead for FailingFlushStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for FailingFlushStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.fail_flush.load(Ordering::SeqCst) {
            return Poll::Ready(Err(io::Error::other("injected flush failure")));
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A request and its reply complete over a duplex stream with no TCP socket.
#[rstest]
#[tokio::test]
async fn client_runs_a_request_and_reply_over_a_duplex_stream() -> TestResult {
    let (client_stream, peer) = duplex(4096);
    let peer_task = tokio::spawn(echo_frames(peer));

    let builder = WireframeClient::builder().for_stream::<DuplexStream>();
    let mut client = timeout(STEP_TIMEOUT, builder.connect_with(client_stream)).await??;
    let reply: Ping = timeout(STEP_TIMEOUT, client.call(&Ping(7))).await??;
    assert_eq!(reply, Ping(7), "the duplex peer must echo the request");

    client.close().await;
    timeout(STEP_TIMEOUT, peer_task).await???;
    Ok(())
}

/// The transport returns with preamble leftovers, delivered in wire order.
#[rstest]
#[tokio::test]
async fn client_recovers_the_transport_with_preamble_leftovers() -> TestResult {
    let (client_stream, mut peer) = duplex(4096);
    let teardown_runs = Arc::new(AtomicUsize::new(0));
    let teardown_counter = Arc::clone(&teardown_runs);

    // Preload the acknowledgement and the coalesced raw bytes: the preamble
    // callback reads them before `connect_with` returns.
    let mut acknowledgement = Vec::new();
    bincode::encode_into_std_write(
        ServerAck(1),
        &mut acknowledgement,
        bincode::config::standard()
            .with_big_endian()
            .with_fixed_int_encoding(),
    )?;
    let mut first_write = acknowledgement;
    first_write.extend_from_slice(RAW_TAIL);
    peer.write_all(&first_write).await?;

    let builder = WireframeClient::builder()
        .for_stream::<DuplexStream>()
        .with_preamble(TestPreamble::new(3))
        .on_preamble_success(|_preamble, stream: &mut DuplexStream| {
            async move {
                // Read the acknowledgement and the raw bytes coalesced with it
                // in one read, returning the raw bytes for replay.
                let mut combined = [0_u8; 8];
                stream.read_exact(&mut combined).await?;
                Ok(combined.get(4..).unwrap_or_default().to_vec())
            }
            .boxed()
        })
        .on_connection_setup(|| async {})
        .on_connection_teardown(move |()| {
            let counter = Arc::clone(&teardown_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
    let client = timeout(STEP_TIMEOUT, builder.connect_with(client_stream)).await??;

    let (mut stream, unread) = timeout(STEP_TIMEOUT, client.into_transport()).await??;
    assert_eq!(
        unread, RAW_TAIL,
        "unread bytes must be replayed exactly once"
    );
    assert_eq!(
        teardown_runs.load(Ordering::SeqCst),
        1,
        "recovering the transport must run teardown once"
    );

    peer.write_all(RAW_AFTER_HANDOVER).await?;
    let mut tail = vec![0_u8; RAW_AFTER_HANDOVER.len()];
    timeout(STEP_TIMEOUT, stream.read_exact(&mut tail)).await??;
    assert_eq!(
        tail, RAW_AFTER_HANDOVER,
        "the recovered stream must continue where the framed client stopped"
    );
    Ok(())
}

/// Bytes the frame reader buffered but did not consume come back exactly once.
#[rstest]
#[tokio::test]
async fn client_recovers_bytes_buffered_by_the_frame_reader() -> TestResult {
    let (client_stream, mut peer) = duplex(4096);
    let builder = WireframeClient::builder().for_stream::<DuplexStream>();
    let mut client = timeout(STEP_TIMEOUT, builder.connect_with(client_stream)).await??;

    // A frame header that declares more payload than the peer sends keeps the
    // reader waiting with the received prefix in its buffer.
    let mut partial_frame = wireframe::byte_order::write_network_u32(64).to_vec();
    partial_frame.extend_from_slice(b"part");
    peer.write_all(&partial_frame).await?;

    // Poll the reader once so the prefix moves into the framing buffer, then
    // abandon the read. The call still owns the client's mutable borrow only
    // until the timeout drops the future.
    let timed_out = timeout(Duration::from_millis(50), client.receive::<Ping>()).await;
    assert!(
        timed_out.is_err(),
        "an incomplete frame must not produce a reply"
    );

    let (_stream, unread) = timeout(STEP_TIMEOUT, client.into_transport()).await??;
    assert_eq!(
        unread, partial_frame,
        "the framing buffer must surrender every buffered byte once"
    );
    Ok(())
}

/// Framing-buffer bytes precede the preamble leftover in the hand-over.
#[rstest]
#[tokio::test]
async fn into_transport_returns_buffered_bytes_before_preamble_leftovers() -> TestResult {
    // The framed reader starts with an 8 KiB buffer and reserves at most the
    // configured frame limit. A leftover holding one complete frame followed
    // by a much larger suffix therefore leaves both a non-empty framing
    // buffer and a non-empty rewind suffix after the frame is received.
    const MAX_FRAME: usize = 512 * 1024;
    const SUFFIX_LEN: usize = 300_000;
    let payload = bincode::encode_to_vec(Ping(7), bincode::config::standard())?;
    let mut leftover = wireframe::byte_order::write_network_u32(
        u32::try_from(payload.len()).expect("the payload length fits u32"),
    )
    .to_vec();
    leftover.extend_from_slice(&payload);
    let frame_len = leftover.len();

    // A repeating pattern makes a reordered hand-over observable.
    let pattern = b"wireframe-handover-order";
    leftover.extend(pattern.iter().copied().cycle().take(SUFFIX_LEN));
    let suffix = leftover.get(frame_len..).unwrap_or_default().to_vec();
    let leftover_len = leftover.len();

    let (client_stream, mut peer) = duplex(MAX_FRAME);
    let mut acknowledgement = Vec::new();
    bincode::encode_into_std_write(
        ServerAck(1),
        &mut acknowledgement,
        bincode::config::standard()
            .with_big_endian()
            .with_fixed_int_encoding(),
    )?;
    let mut first_write = acknowledgement;
    first_write.extend_from_slice(&leftover);
    peer.write_all(&first_write).await?;

    let builder = WireframeClient::builder()
        .for_stream::<DuplexStream>()
        .max_frame_length(MAX_FRAME)
        .with_preamble(TestPreamble::new(3))
        .on_preamble_success(move |_preamble, stream: &mut DuplexStream| {
            async move {
                let mut combined = vec![0_u8; 4 + leftover_len];
                stream.read_exact(&mut combined).await?;
                Ok(combined.split_off(4))
            }
            .boxed()
        });
    let mut client = timeout(STEP_TIMEOUT, builder.connect_with(client_stream)).await??;

    // The complete frame at the front is received; the rest of the leftover
    // stays split between the framing buffer and the rewind suffix.
    let reply: Ping = timeout(STEP_TIMEOUT, client.receive()).await??;
    assert_eq!(reply, Ping(7), "the complete frame must be received first");

    let (_stream, unread) = timeout(STEP_TIMEOUT, client.into_transport()).await??;
    assert_eq!(
        unread, suffix,
        "framing-buffer bytes must precede the unreplayed preamble suffix"
    );
    Ok(())
}

/// A preamble failure callback can observe a supplied stream too.
#[rstest]
#[tokio::test]
async fn preamble_failure_handler_receives_the_supplied_stream() -> TestResult {
    let (client_stream, mut peer) = duplex(4096);
    let failure_observed = Arc::new(AtomicUsize::new(0));
    let failure_counter = Arc::clone(&failure_observed);

    let builder = WireframeClient::builder()
        .for_stream::<DuplexStream>()
        .with_preamble(TestPreamble::new(9))
        .preamble_timeout(Duration::from_millis(50))
        .on_preamble_success(|_preamble, stream: &mut DuplexStream| {
            async move {
                // Wait for a response the peer never sends so the configured
                // deadline expires and the failure callback runs.
                let mut byte = [0_u8; 1];
                stream.read_exact(&mut byte).await?;
                Ok(Vec::new())
            }
            .boxed()
        })
        .on_preamble_failure(move |_error, stream| {
            let counter = Arc::clone(&failure_counter);
            async move {
                stream.write_all(b"!").await?;
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            .boxed()
        });
    let result = timeout(STEP_TIMEOUT, builder.connect_with(client_stream)).await?;

    assert!(
        matches!(
            result,
            Err(ClientError::PreambleTimeout | ClientError::PreambleRead(_))
        ),
        "a peer that never answers must fail the preamble exchange"
    );
    assert_eq!(
        failure_observed.load(Ordering::SeqCst),
        1,
        "the failure callback must run with the supplied stream"
    );

    // The client writes its preamble before the callbacks run, so the peer
    // must drain it before the failure signal can be observed.
    let mut preamble_bytes = Vec::new();
    bincode::encode_into_std_write(
        TestPreamble::new(9),
        &mut preamble_bytes,
        bincode::config::standard()
            .with_big_endian()
            .with_fixed_int_encoding(),
    )?;
    let mut sent_preamble = vec![0_u8; preamble_bytes.len()];
    timeout(STEP_TIMEOUT, peer.read_exact(&mut sent_preamble)).await??;
    assert_eq!(
        sent_preamble, preamble_bytes,
        "the client must send its preamble before the failure signal"
    );

    let mut signal = [0_u8; 1];
    timeout(STEP_TIMEOUT, peer.read_exact(&mut signal)).await??;
    assert_eq!(
        signal, *b"!",
        "the failure callback must write through the supplied stream"
    );
    Ok(())
}

/// A flush failure returns an error, runs teardown once, and withholds the stream.
#[rstest]
#[tokio::test]
async fn into_transport_flush_failure_runs_teardown_once() -> TestResult {
    let (client_stream, _peer) = duplex(4096);
    let fail_flush = Arc::new(AtomicBool::new(false));
    let teardown_runs = Arc::new(AtomicUsize::new(0));
    let teardown_counter = Arc::clone(&teardown_runs);
    let stream = FailingFlushStream {
        inner: client_stream,
        fail_flush: Arc::clone(&fail_flush),
    };

    let builder = WireframeClient::builder()
        .for_stream::<FailingFlushStream>()
        .on_connection_setup(|| async {})
        .on_connection_teardown(move |()| {
            let counter = Arc::clone(&teardown_counter);
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        });
    let client = timeout(STEP_TIMEOUT, builder.connect_with(stream)).await??;

    fail_flush.store(true, Ordering::SeqCst);
    let result = timeout(STEP_TIMEOUT, client.into_transport()).await?;
    assert!(
        result.is_err(),
        "a flush failure must not hand over the stream"
    );
    assert_eq!(
        teardown_runs.load(Ordering::SeqCst),
        1,
        "a failed hand-over must run teardown exactly once"
    );
    Ok(())
}
