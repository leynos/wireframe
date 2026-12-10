//! The multiplex session is importable at its documented module path.

use wireframe::client::multiplex::{
    FrameCorrelation,
    MultiplexConfig,
    MultiplexDriver,
    MultiplexHandle,
    multiplex,
};

struct Adapter;

impl FrameCorrelation for Adapter {
    type Frame = bytes::Bytes;
    type Key = u32;

    fn stamp_key(&self, _frame: &mut bytes::Bytes, _key: &u32) {}

    fn reply_key(&self, _frame: &bytes::Bytes) -> Option<u32> { None }
}

fn takes_types<C, A>(
    _handle: Option<MultiplexHandle<C, A>>,
    _driver: Option<MultiplexDriver<tokio::io::DuplexStream, C, A>>,
) where
    C: wireframe::codec::FrameCodec,
    A: FrameCorrelation<Frame = C::Frame>,
{
}

fn main() {
    let config = MultiplexConfig::default();
    assert_eq!(config.max_pending_value(), 64);
    let _ = takes_types::<wireframe::codec::LengthDelimitedFrameCodec, Adapter>;
    let _ = multiplex::<tokio::io::DuplexStream, wireframe::codec::LengthDelimitedFrameCodec, Adapter>;
}
