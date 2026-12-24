//! Storage-identity witness for the client hook-to-encoder hand-off.
//!
//! The client serializes a message into a `Vec<u8>`, runs outbound hooks on
//! that vector, converts it to `Bytes`, wraps it with the codec, and writes the
//! frame. A copy between stages would leave bytes equal while moving the
//! allocation. This witness records the address at the hook and at the
//! encoder, so a copying hand-off fails the assertion.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bytes::{Bytes, BytesMut};
use pretty_assertions::assert_eq;
use tokio::io::DuplexStream;
use tokio_util::codec::{Decoder, Encoder};

use crate::{
    app::Envelope,
    client::{
        ClientCodecConfig,
        WireframeClient,
        codec_config::{ClientLengthDelimitedDecoder, ClientLengthDelimitedEncoder},
    },
    codec::FrameCodec,
};

/// Payload size the witness uses.
const PAYLOAD_BYTES: usize = 48;

/// Wrapped frame carrying the payload handle unchanged.
struct RecordingFrame {
    /// Wrapped payload handle.
    payload: Bytes,
}

/// Decoder that never yields a frame; only the write path is exercised.
struct RecordingDecoder;

impl Decoder for RecordingDecoder {
    type Item = RecordingFrame;
    type Error = io::Error;

    fn decode(&mut self, _src: &mut BytesMut) -> io::Result<Option<RecordingFrame>> { Ok(None) }
}

/// Encoder that records the frame's payload address before writing.
struct RecordingEncoder {
    /// Cell holding the encoded payload's address.
    address: Arc<AtomicUsize>,
}

impl Encoder<RecordingFrame> for RecordingEncoder {
    type Error = io::Error;

    #[expect(
        clippy::big_endian_bytes,
        reason = "the length-delimited frame encoder writes a network-order prefix"
    )]
    fn encode(&mut self, item: RecordingFrame, dst: &mut BytesMut) -> io::Result<()> {
        self.address
            .store(item.payload.as_ptr().addr(), Ordering::SeqCst);
        let len =
            u32::try_from(item.payload.len()).map_err(|_| io::Error::other("payload too long"))?;
        dst.extend_from_slice(&len.to_be_bytes());
        dst.extend_from_slice(&item.payload);
        Ok(())
    }
}

/// Codec that records the payload address at wrap and at encode.
#[derive(Clone)]
struct RecordingCodec {
    /// Cell holding the address at `wrap_payload`.
    wrap_address: Arc<AtomicUsize>,
    /// Cell holding the address at the encoder.
    frame_address: Arc<AtomicUsize>,
}

impl FrameCodec for RecordingCodec {
    type Decoder = RecordingDecoder;
    type Encoder = RecordingEncoder;
    type Frame = RecordingFrame;

    fn decoder(&self) -> Self::Decoder { RecordingDecoder }

    fn encoder(&self) -> Self::Encoder {
        RecordingEncoder {
            address: Arc::clone(&self.frame_address),
        }
    }

    fn frame_payload(frame: &Self::Frame) -> &[u8] { &frame.payload }

    fn frame_payload_bytes(frame: &Self::Frame) -> Bytes { frame.payload.clone() }

    fn wrap_payload(&self, payload: Bytes) -> Self::Frame {
        self.wrap_address
            .store(payload.as_ptr().addr(), Ordering::SeqCst);
        RecordingFrame { payload }
    }

    fn max_frame_length(&self) -> usize { 1024 }
}

/// Default client codec wrapper that records addresses at wrap and encode.
#[derive(Clone)]
struct DefaultObservingCodec {
    /// Inner default client codec.
    inner: ClientCodecConfig,
    /// Cell holding the address after the default conversion.
    wrap_address: Arc<AtomicUsize>,
    /// Cell holding the address at the encoder.
    frame_address: Arc<AtomicUsize>,
}

/// Default codec encoder that records the frame payload address.
struct DefaultObservingEncoder {
    /// Inner default codec encoder.
    inner: ClientLengthDelimitedEncoder,
    /// Cell holding the address at the encoder.
    address: Arc<AtomicUsize>,
}

impl Encoder<BytesMut> for DefaultObservingEncoder {
    type Error = io::Error;

    fn encode(&mut self, item: BytesMut, dst: &mut BytesMut) -> io::Result<()> {
        self.address.store(item.as_ptr().addr(), Ordering::SeqCst);
        self.inner.encode(item, dst)
    }
}

impl FrameCodec for DefaultObservingCodec {
    type Frame = BytesMut;
    type Decoder = ClientLengthDelimitedDecoder;
    type Encoder = DefaultObservingEncoder;

    fn decoder(&self) -> Self::Decoder { self.inner.decoder() }

    fn encoder(&self) -> Self::Encoder {
        DefaultObservingEncoder {
            inner: self.inner.encoder(),
            address: Arc::clone(&self.frame_address),
        }
    }

    fn frame_payload(frame: &Self::Frame) -> &[u8] { ClientCodecConfig::frame_payload(frame) }

    fn frame_payload_bytes(frame: &Self::Frame) -> Bytes {
        ClientCodecConfig::frame_payload_bytes(frame)
    }

    fn into_payload_buffer(frame: Self::Frame) -> BytesMut {
        ClientCodecConfig::into_payload_buffer(frame)
    }

    fn wrap_payload(&self, payload: Bytes) -> Self::Frame {
        let frame = self.inner.wrap_payload(payload);
        self.wrap_address
            .store(frame.as_ptr().addr(), Ordering::SeqCst);
        frame
    }

    fn max_frame_length(&self) -> usize {
        <ClientCodecConfig as FrameCodec>::max_frame_length(&self.inner)
    }

    fn max_payload_length(&self) -> usize {
        <ClientCodecConfig as FrameCodec>::max_payload_length(&self.inner)
    }
}

/// Drive one client send and return the hook, wrap, and encoder addresses.
async fn client_handoff_addresses<F: FrameCodec>(
    codec: F,
    wrap_address: &Arc<AtomicUsize>,
    frame_address: &Arc<AtomicUsize>,
) -> (usize, usize, usize) {
    let hook_address = Arc::new(AtomicUsize::new(0));
    let hook_slot = Arc::clone(&hook_address);
    let (client_stream, _peer) = tokio::io::duplex(4096);
    let mut client = WireframeClient::builder()
        .for_stream::<DuplexStream>()
        .with_codec(codec)
        .before_send(move |bytes: &mut Vec<u8>| {
            hook_slot.store(bytes.as_ptr().addr(), Ordering::SeqCst);
        })
        .connect_with(client_stream)
        .await
        .expect("the client should connect over the duplex stream");
    let payload = vec![0x5a; PAYLOAD_BYTES];
    client
        .send(&Envelope::new(7, Some(9), payload))
        .await
        .expect("the client send should succeed");
    drop(client);
    (
        hook_address.load(Ordering::SeqCst),
        wrap_address.load(Ordering::SeqCst),
        frame_address.load(Ordering::SeqCst),
    )
}

/// The hook allocation reaches the encoder without a copy.
#[tokio::test]
async fn client_hook_output_reaches_the_encoder_without_copying() {
    let wrap_address = Arc::new(AtomicUsize::new(0));
    let frame_address = Arc::new(AtomicUsize::new(0));
    let codec = RecordingCodec {
        wrap_address: Arc::clone(&wrap_address),
        frame_address: Arc::clone(&frame_address),
    };
    let (hook, wrapped, encoded) =
        client_handoff_addresses(codec, &wrap_address, &frame_address).await;
    assert_ne!(hook, 0, "the hook must record the vector address");
    assert_eq!(
        wrapped, hook,
        "the hook's vector must become the wrapped Bytes without a copy"
    );
    assert_eq!(
        encoded, hook,
        "the encoded frame must carry the hook's allocation"
    );
}

/// The default codec's wrap conversion reaches its encoder without copying.
#[tokio::test]
async fn default_codec_hand_off_reaches_the_encoder_without_copying() {
    let wrap_address = Arc::new(AtomicUsize::new(0));
    let frame_address = Arc::new(AtomicUsize::new(0));
    let codec = DefaultObservingCodec {
        inner: ClientCodecConfig::default(),
        wrap_address: Arc::clone(&wrap_address),
        frame_address: Arc::clone(&frame_address),
    };
    let (hook, wrapped, encoded) =
        client_handoff_addresses(codec, &wrap_address, &frame_address).await;
    assert_ne!(hook, 0, "the hook must record the vector address");
    assert_eq!(
        wrapped, hook,
        "the default codec must reuse the hook allocation when wrapping"
    );
    assert_eq!(
        encoded, hook,
        "the default codec encoder must receive the hook's allocation"
    );
}
