//! Measure allocations in a single thread to isolate each production codec hand-off.

mod count;
mod paths;

use std::{
    alloc::System,
    io,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bytes::{Bytes, BytesMut};
use layouts::{EncodeFailure, encode_pattern};
use protocol::{
    benchmark_counters as counters,
    client::ClientCodecConfig,
    codec::{FrameCodec, LengthDelimitedFrameCodec, examples::FixedHeaderFrameCodec},
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use tokio_util::codec::Encoder;

#[global_allocator]
static ALLOC: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

struct Backing {
    data: Vec<u8>,
    held: Arc<AtomicUsize>,
}

impl AsRef<[u8]> for Backing {
    fn as_ref(&self) -> &[u8] { &self.data }
}

impl Drop for Backing {
    fn drop(&mut self) { self.held.fetch_sub(self.data.capacity(), Ordering::SeqCst); }
}

async fn handoff(len: usize) -> Result<(Bytes, Arc<AtomicUsize>), tokio::task::JoinError> {
    let mut data = vec![0; len + 2];
    for (byte, reading) in data[1..=len].iter_mut().zip((0..=u8::MAX).cycle()) {
        *byte = reading;
    }
    let held = Arc::new(AtomicUsize::new(data.capacity()));
    let source = Bytes::from_owner(Backing {
        data,
        held: held.clone(),
    });
    let window = Region::new(ALLOC);
    let borrowed = &source[1..=len];
    let range = source.slice(1..=len);
    assert_eq!(range.as_ptr(), borrowed.as_ptr());
    assert_eq!(window.change().allocations, 0);
    let address = borrowed.as_ptr() as usize;
    drop(source);
    let range = tokio::spawn(async move {
        tokio::task::yield_now().await;
        range
    })
    .await?;
    assert_eq!(range.as_ptr() as usize, address);
    assert_eq!(held.load(Ordering::SeqCst), len + 2);
    Ok((range, held))
}

fn measure<C: FrameCodec>(codec: C, header: usize, input: &Bytes, fresh: bool) -> io::Result<()> {
    let len = input.len();
    let mut encoder = codec.encoder();
    counters::reset();
    let window = Region::new(ALLOC);
    let payload = if fresh {
        let bytes = encode_pattern(len, len).map_err(|_| io::ErrorKind::InvalidData)?;
        counters::record_serialized(bytes.len());
        bytes
    } else {
        input.clone()
    };
    let address = payload.as_ptr();
    let frame = codec.wrap_payload(payload);
    let stats = window.change();
    let observed = C::frame_payload(&frame);
    assert_eq!(observed, input.as_ref());
    assert_eq!(address, observed.as_ptr());
    assert_eq!(input.as_ptr() == address, !fresh);
    assert_eq!(stats.allocations, usize::from(fresh));
    assert_eq!(stats.reallocations, 0);
    assert_eq!(stats.bytes_allocated, if fresh { len } else { 0 });
    let mut transport = BytesMut::new();
    let framing = Region::new(ALLOC);
    encoder.encode(frame, &mut transport)?;
    let framed = framing.change();
    let copies = counters::snapshot();
    assert_eq!(&transport[header..], input.as_ref());
    assert_eq!(copies.framed, len as u64);
    assert_eq!(copies.serialized, stats.bytes_allocated as u64);
    println!(
        "{len},{header},{fresh},{},{},{},{},{},{},{}",
        stats.allocations,
        stats.bytes_allocated,
        copies.serialized,
        framed.allocations,
        framed.reallocations,
        framed.bytes_allocated,
        copies.framed
    );
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    count::exercise();
    paths::exercise().await?;
    println!(concat!(
        "P,header,fresh,allocs,requested,encoded,frame_allocs,",
        "frame_reallocs,frame_requested,framed"
    ));
    for len in [1, 2, 4096, 65_536] {
        let (input, held) = handoff(len).await?;
        let refusal = Region::new(ALLOC);
        assert_eq!(encode_pattern(len, len - 1), Err(EncodeFailure::Limit));
        assert_eq!(refusal.change().allocations, 0);
        for fresh in [false, true] {
            measure(LengthDelimitedFrameCodec::new(65_536), 4, &input, fresh)?;
            measure(FixedHeaderFrameCodec::new(65_536), 20, &input, fresh)?;
        }
        // Unlike the server codec, this adapter requires mutable storage.
        let client = ClientCodecConfig::default().max_frame_length(65_536);
        let wrap = Region::new(ALLOC);
        let frame = client.wrap_payload(input.clone());
        let delta = wrap.change();
        assert_eq!(&frame[..], input.as_ref());
        assert_ne!(frame.as_ptr(), input.as_ptr());
        assert!(delta.bytes_allocated >= len);
        println!(
            "client shared P={len} allocs={} bytes={}",
            delta.allocations, delta.bytes_allocated
        );
        let copied = Region::new(ALLOC);
        let control = Bytes::copy_from_slice(&input);
        assert_ne!(control.as_ptr(), input.as_ptr());
        assert!(copied.change().bytes_allocated >= len);
        drop(input);
        assert_eq!(held.load(Ordering::SeqCst), 0);
    }
    Ok(())
}
