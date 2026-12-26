//! Storage-identity witness for the server serializer-to-sink hand-off.
//!
//! The production `send_envelope` path serializes an envelope, converts the
//! returned `Vec<u8>` to `Bytes`, wraps it with the codec, and hands the frame
//! to the sink. A hidden copy at any of those steps would keep the bytes equal
//! while moving the allocation. This witness records the address on both sides
//! for a named 48-byte payload and generated payload lengths from 0 to 512
//! bytes, so a copying bridge fails the assertion.

use std::{
    error::Error,
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use pretty_assertions::assert_eq;
use proptest::{prelude::*, test_runner::TestCaseError};

use super::*;
use crate::{
    codec::LengthDelimitedFrameCodec,
    message::{DecodeWith, EncodeWith},
    serializer::{MessageCompatibilitySerializer, Serializer},
};

/// Payload size the witness uses.
const PAYLOAD_BYTES: usize = 48;

/// Serializer that records the address of the vector it returns.
struct PointerSerializer {
    /// Cell holding the serialized vector's address.
    address: Arc<AtomicUsize>,
}

impl MessageCompatibilitySerializer for PointerSerializer {}

impl Serializer for PointerSerializer {
    fn serialize<M>(&self, value: &M) -> Result<Vec<u8>, Box<dyn Error + Send + Sync>>
    where
        M: EncodeWith<Self>,
    {
        let bytes = value.encode_with(self)?;
        self.address.store(bytes.as_ptr().addr(), Ordering::SeqCst);
        Ok(bytes)
    }

    fn deserialize<M>(&self, _bytes: &[u8]) -> Result<(M, usize), Box<dyn Error + Send + Sync>>
    where
        M: DecodeWith<Self>,
    {
        Err("the storage witness does not decode".into())
    }
}

/// Sink that records the address of the first frame's payload.
struct PointerSink {
    /// Cell holding the sink payload's address.
    address: Arc<AtomicUsize>,
}

impl futures::Sink<Bytes> for PointerSink {
    type Error = io::Error;

    fn poll_ready(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, item: Bytes) -> io::Result<()> {
        self.address.store(item.as_ptr().addr(), Ordering::SeqCst);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Send one envelope of `payload_len` bytes and return both recorded addresses.
async fn addresses_for_payload(payload_len: usize) -> io::Result<(usize, usize)> {
    let serializer_address = Arc::new(AtomicUsize::new(0));
    let sink_address = Arc::new(AtomicUsize::new(0));
    let serializer = PointerSerializer {
        address: Arc::clone(&serializer_address),
    };
    let codec = LengthDelimitedFrameCodec::default();
    let mut pipeline: FramePipeline<Bytes> = FramePipeline::new(None);
    let mut sink = PointerSink {
        address: Arc::clone(&sink_address),
    };
    let envelope = Envelope::new(7, Some(9), vec![0x5a; payload_len]);
    let mut transport = OutboundTransport {
        serializer: &serializer,
        codec: &codec,
        sink: &mut sink,
    };
    send_envelope(&mut transport, &envelope, &mut pipeline, None).await?;
    Ok((
        serializer_address.load(Ordering::SeqCst),
        sink_address.load(Ordering::SeqCst),
    ))
}

/// The serialized allocation reaches the sink without a copy.
#[tokio::test]
async fn server_serializer_output_reaches_the_sink_without_copying() {
    let (from_serializer, at_sink) = addresses_for_payload(PAYLOAD_BYTES)
        .await
        .expect("send_envelope should succeed over the pointing sink");
    assert_eq!(
        at_sink, from_serializer,
        "the serialized allocation must reach the sink without a copy"
    );
    assert_ne!(from_serializer, 0, "the serializer must record an address");
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        ..ProptestConfig::default()
    })]

    /// The serialized allocation reaches the sink for every generated length.
    #[test]
    fn server_serializer_output_reaches_the_sink_for_generated_lengths(
        payload_len in 0_usize..=512,
    ) {
        let (from_serializer, at_sink) = futures::executor::block_on(
            addresses_for_payload(payload_len),
        )
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
        prop_assert_ne!(from_serializer, 0, "the serializer must record an address");
        prop_assert_eq!(at_sink, from_serializer, "the allocation must not move");
    }
}
