//! Line framing whose decoder echoes rejected peer bytes in its error.
//!
//! The driver treats a decoder error as peer-derived data, so tests use this
//! framing to show that the error text never reaches a framework log.

use bytes::BytesMut;
use wireframe::adapter::{Decoded, FrameLimits, NativeDecoder, NativeFraming};

use super::{LineDecoder, LineEncoder, TestFrame};

/// Version of [`LineDecoder`] whose malformed-frame error quotes the peer
/// bytes that failed, as a decoder that names the offending input would.
#[derive(Clone, Copy, Debug, Default)]
pub struct EchoingLineDecoder;

/// Decoder error naming the rejected bytes.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("rejected peer line {line}")]
pub struct EchoingLineError {
    /// Peer bytes that failed to decode.
    pub line: String,
}

impl NativeDecoder for EchoingLineDecoder {
    type Frame = TestFrame;
    type Error = EchoingLineError;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Decoded<TestFrame>, EchoingLineError> {
        if src.first() == Some(&b'!') {
            let line = String::from_utf8_lossy(src).into_owned();
            return Err(EchoingLineError { line });
        }
        LineDecoder.decode(src).map_err(|error| EchoingLineError {
            line: error.to_string(),
        })
    }
}

/// Framing factory whose decoder echoes rejected peer bytes in its error.
#[derive(Clone, Copy, Debug)]
pub struct EchoingLineFraming {
    /// Inbound and outbound caps.
    limits: FrameLimits,
}

impl Default for EchoingLineFraming {
    fn default() -> Self {
        let cap = std::num::NonZeroUsize::new(65_536).unwrap_or(std::num::NonZeroUsize::MIN);
        Self {
            limits: FrameLimits::new(cap, cap),
        }
    }
}

impl NativeFraming for EchoingLineFraming {
    type Inbound = TestFrame;
    type Outbound = TestFrame;
    type Decoder = EchoingLineDecoder;
    type Encoder = LineEncoder;

    fn decoder(&self) -> EchoingLineDecoder { EchoingLineDecoder }

    fn encoder(&self) -> LineEncoder { LineEncoder }

    fn limits(&self) -> FrameLimits { self.limits }
}
