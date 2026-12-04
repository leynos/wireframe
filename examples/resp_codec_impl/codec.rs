//! RESP codec and adapter implementations.

use std::io;

use bytes::{Buf, Bytes, BytesMut};
use tokio_util::codec::{Decoder, Encoder};
use wireframe::codec::FrameCodec;

use super::{
    encode::{encode_frame, encoded_len},
    frame::RespFrame,
    parse::parse_frame,
};

/// RESP frame codec for use with Wireframe.
#[derive(Clone, Debug)]
pub struct RespFrameCodec {
    /// Upper bound applied before a frame is admitted to the transport.
    /// Keeping this limit in the codec makes decoder and encoder enforcement
    /// symmetrical, so neither direction can allocate an unbounded payload.
    max_frame_length: usize,
}

impl RespFrameCodec {
    /// Create a new RESP codec with the given maximum frame length.
    #[must_use]
    pub const fn new(max_frame_length: usize) -> Self { Self { max_frame_length } }
}

/// Tokio codec adapter for RESP frames.
#[derive(Clone, Debug)]
pub struct RespAdapter {
    /// Maximum encoded or decoded frame size delegated by the parent codec.
    /// The adapter checks it before advancing the input buffer or reserving
    /// output capacity, preserving the stream boundary on rejected frames.
    max_frame_length: usize,
}

impl RespAdapter {
    /// Build a Tokio adapter carrying the frame-size policy for one direction.
    const fn new(max_frame_length: usize) -> Self { Self { max_frame_length } }
}

impl Decoder for RespAdapter {
    type Item = RespFrame;
    type Error = io::Error;

    fn decode(&mut self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        let Some((frame, consumed)) = parse_frame(src, self.max_frame_length)? else {
            return Ok(None);
        };
        if consumed > self.max_frame_length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame too large",
            ));
        }
        src.advance(consumed);
        Ok(Some(frame))
    }
}

impl Encoder<RespFrame> for RespAdapter {
    type Error = io::Error;

    fn encode(&mut self, item: RespFrame, dst: &mut BytesMut) -> Result<(), Self::Error> {
        let len = encoded_len(&item)?;
        if len > self.max_frame_length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "frame too large",
            ));
        }
        dst.reserve(len);
        encode_frame(&item, dst)
    }
}

impl FrameCodec for RespFrameCodec {
    type Frame = RespFrame;
    type Decoder = RespAdapter;
    type Encoder = RespAdapter;

    fn decoder(&self) -> Self::Decoder { RespAdapter::new(self.max_frame_length) }

    fn encoder(&self) -> Self::Encoder { RespAdapter::new(self.max_frame_length) }

    fn frame_payload(frame: &Self::Frame) -> &[u8] {
        match frame {
            RespFrame::BulkString(Some(payload)) => payload.as_slice(),
            _ => &[],
        }
    }

    fn wrap_payload(&self, payload: Bytes) -> Self::Frame {
        RespFrame::BulkString(Some(payload.to_vec()))
    }

    fn max_frame_length(&self) -> usize { self.max_frame_length }
}

#[cfg(test)]
mod tests {
    //! Adapter decoding and encoding tests for RESP frames.

    use std::io;

    use bytes::BytesMut;
    use rstest::rstest;
    use tokio_util::codec::Decoder;
    use wireframe::codec::FrameCodec;

    use super::RespFrameCodec;
    use crate::resp_codec_impl::frame::RespFrame;

    /// A decode attempt that must not consume its input.
    #[derive(Clone, Copy, Debug)]
    enum NonConsumingCase {
        /// Empty buffer.
        Empty,
        /// Simple string without a delimiter.
        AbsentDelimiter,
        /// Simple string whose CRLF is split across reads.
        SplitCrlf,
        /// A line whose payload exceeds the line cap.
        LineOverLimit,
        /// A complete frame larger than the adapter cap.
        FrameOverLimit,
        /// A frame with an unknown type prefix.
        UnsupportedPrefix,
        /// A simple string whose line is not UTF-8.
        InvalidUtf8,
    }

    impl NonConsumingCase {
        /// Encoded input bytes for this case.
        const fn input(self) -> &'static [u8] {
            match self {
                Self::Empty => b"",
                Self::AbsentDelimiter => b"+OK",
                Self::SplitCrlf => b"+ab\r",
                Self::LineOverLimit => b"+abcdef\r\n",
                Self::FrameOverLimit => b"+abc\r\n",
                Self::UnsupportedPrefix => b"?",
                Self::InvalidUtf8 => b"+ab\xff\r\n",
            }
        }

        /// Adapter frame-size limit for this case.
        const fn limit(self) -> usize {
            match self {
                Self::LineOverLimit | Self::FrameOverLimit => 4,
                Self::Empty
                | Self::AbsentDelimiter
                | Self::SplitCrlf
                | Self::UnsupportedPrefix
                | Self::InvalidUtf8 => 16,
            }
        }

        /// Expected rejection kind and message; `None` means incomplete.
        const fn rejection(self) -> Option<(io::ErrorKind, &'static str)> {
            match self {
                Self::Empty | Self::AbsentDelimiter | Self::SplitCrlf => None,
                Self::LineOverLimit => Some((io::ErrorKind::InvalidData, "line too long")),
                Self::FrameOverLimit => Some((io::ErrorKind::InvalidData, "frame too large")),
                Self::UnsupportedPrefix => {
                    Some((io::ErrorKind::InvalidData, "unsupported RESP prefix"))
                }
                Self::InvalidUtf8 => Some((io::ErrorKind::InvalidData, "invalid simple string")),
            }
        }
    }

    /// A decode attempt that must produce a frame and consume its input.
    #[derive(Clone, Copy, Debug)]
    enum AcceptedCase {
        /// A complete frame whose size equals the adapter limit.
        ExactLimit,
        /// A line with a CR that is not followed by LF.
        MalformedCr,
    }

    impl AcceptedCase {
        /// Encoded input bytes for this case.
        const fn input(self) -> &'static [u8] {
            match self {
                Self::ExactLimit => b"+abc\r\n",
                Self::MalformedCr => b"+a\rb\r\n",
            }
        }

        /// Adapter frame-size limit for this case.
        const fn limit(self) -> usize {
            match self {
                Self::ExactLimit => 6,
                Self::MalformedCr => 16,
            }
        }

        /// Frame the decoder must return for this case.
        fn expected(self) -> RespFrame {
            match self {
                Self::ExactLimit => RespFrame::SimpleString("abc".to_owned()),
                Self::MalformedCr => RespFrame::SimpleString("a\rb".to_owned()),
            }
        }
    }

    /// Incomplete or rejected input must not advance the stream.
    #[rstest]
    #[case(NonConsumingCase::Empty)]
    #[case(NonConsumingCase::AbsentDelimiter)]
    #[case(NonConsumingCase::SplitCrlf)]
    #[case(NonConsumingCase::LineOverLimit)]
    #[case(NonConsumingCase::FrameOverLimit)]
    #[case(NonConsumingCase::UnsupportedPrefix)]
    #[case(NonConsumingCase::InvalidUtf8)]
    fn non_consuming_decode_preserves_input(#[case] case: NonConsumingCase) {
        let mut buf = BytesMut::from(case.input());
        let before = buf.to_vec();
        let mut decoder = RespFrameCodec::new(case.limit()).decoder();
        let outcome = decoder.decode(&mut buf);

        match (outcome, case.rejection()) {
            (Ok(None), None) => {}
            (Err(error), Some((kind, message))) => {
                assert_eq!(
                    error.kind(),
                    kind,
                    "the rejection kind must match the intended failure"
                );
                assert_eq!(
                    error.to_string(),
                    message,
                    "the rejection message must be reported unchanged"
                );
            }
            (other, _) => panic!("unexpected decode outcome: {other:?}"),
        }

        assert_eq!(
            buf.to_vec(),
            before,
            "incomplete or rejected input must remain unconsumed"
        );
    }

    /// A complete frame is returned and its bytes are consumed.
    #[rstest]
    #[case(AcceptedCase::ExactLimit)]
    #[case(AcceptedCase::MalformedCr)]
    fn accepted_frames_are_consumed(#[case] case: AcceptedCase) {
        let mut buf = BytesMut::from(case.input());
        let decoded = RespFrameCodec::new(case.limit())
            .decoder()
            .decode(&mut buf)
            .expect("a complete frame decodes");
        assert_eq!(
            decoded,
            Some(case.expected()),
            "the decoder must return the intended frame"
        );
        assert!(buf.is_empty(), "an accepted frame must advance the buffer");
    }

    /// A CR at the buffer end waits for its LF before any bytes are consumed.
    #[test]
    fn split_crlf_completes_when_the_line_feed_arrives() {
        let mut buf = BytesMut::from(b"+ab\r".as_slice());
        let mut decoder = RespFrameCodec::new(16).decoder();
        let before = buf.to_vec();
        let first = decoder
            .decode(&mut buf)
            .expect("split CRLF is not an error");
        assert!(first.is_none(), "a split CRLF must remain incomplete");
        assert_eq!(
            buf.to_vec(),
            before,
            "an incomplete frame must remain unconsumed"
        );

        buf.extend_from_slice(b"\n");
        let decoded = decoder
            .decode(&mut buf)
            .expect("a completed CRLF decodes")
            .expect("a completed frame is present");
        assert_eq!(
            decoded,
            RespFrame::SimpleString("ab".to_owned()),
            "the completed frame must carry the scanned line"
        );
        assert!(buf.is_empty(), "a completed frame must be consumed");
    }

    /// Two frames in one buffer decode in order from the same adapter.
    #[test]
    fn successive_frames_decode_from_one_buffer() {
        let mut buf = BytesMut::from(b"+OK\r\n:1\r\n".as_slice());
        let mut decoder = RespFrameCodec::new(16).decoder();

        let first = decoder
            .decode(&mut buf)
            .expect("the first frame decodes")
            .expect("the first frame is present");
        assert_eq!(
            first,
            RespFrame::SimpleString("OK".to_owned()),
            "the first frame must be the simple string"
        );

        let second = decoder
            .decode(&mut buf)
            .expect("the second frame decodes")
            .expect("the second frame is present");
        assert_eq!(
            second,
            RespFrame::Integer(1),
            "the second frame must be the integer"
        );
        assert!(buf.is_empty(), "both frames must be consumed");
    }

    /// `:-99\r\n` is six bytes: it fits a six-byte limit exactly and is
    /// rejected by a five-byte one.
    #[test]
    fn negative_integer_frame_is_accepted_at_its_exact_size_limit() {
        use tokio_util::codec::Encoder;

        use super::RespAdapter;

        let frame = RespFrame::Integer(-99);
        let mut dst = BytesMut::new();
        assert!(
            RespAdapter::new(6).encode(frame.clone(), &mut dst).is_ok(),
            "assertion failed: RespAdapter::new(6).encode(frame.clone(), &mut dst).is_ok()"
        );
        assert_eq!(
            dst.as_ref(),
            b":-99\r\n",
            "dst.as_ref() should equal b\":-99\\r\\n\""
        );

        let mut rejected = BytesMut::new();
        assert!(
            RespAdapter::new(5).encode(frame, &mut rejected).is_err(),
            "assertion failed: RespAdapter::new(5).encode(frame, &mut rejected).is_err()"
        );
        assert!(rejected.is_empty(), "assertion failed: rejected.is_empty()");
    }
}
