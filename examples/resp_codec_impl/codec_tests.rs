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
    /// An unterminated line whose payload exceeds the line cap.
    UnterminatedOverLimit,
    /// A complete frame larger than the adapter cap.
    FrameOverLimit,
    /// A frame with an unknown type prefix.
    UnsupportedPrefix,
    /// A simple string whose line is not UTF-8.
    InvalidUtf8,
    /// An integer whose body is not a number.
    InvalidInteger,
    /// A bulk payload without its CRLF terminator.
    BulkBadTerminator,
}

impl NonConsumingCase {
    /// Encoded input bytes for this case.
    const fn input(self) -> &'static [u8] {
        match self {
            Self::Empty => b"",
            Self::AbsentDelimiter => b"+OK",
            Self::SplitCrlf => b"+OK\r",
            Self::LineOverLimit => b"+abcdef\r\n",
            Self::UnterminatedOverLimit => b"+abcdef",
            Self::FrameOverLimit => b"+abc\r\n",
            Self::UnsupportedPrefix => b"?",
            Self::InvalidUtf8 => b"+ab\xff\r\n",
            Self::InvalidInteger => b":abc\r\n",
            Self::BulkBadTerminator => b"$3\r\nabcXY",
        }
    }

    /// Adapter frame-size limit for this case.
    const fn limit(self) -> usize {
        match self {
            Self::FrameOverLimit => 3,
            Self::LineOverLimit | Self::UnterminatedOverLimit => 4,
            Self::Empty
            | Self::AbsentDelimiter
            | Self::SplitCrlf
            | Self::UnsupportedPrefix
            | Self::InvalidUtf8
            | Self::InvalidInteger
            | Self::BulkBadTerminator => 16,
        }
    }

    /// Expected rejection kind and message; `None` means incomplete.
    const fn rejection(self) -> Option<(io::ErrorKind, &'static str)> {
        match self {
            Self::Empty | Self::AbsentDelimiter | Self::SplitCrlf => None,
            Self::LineOverLimit | Self::UnterminatedOverLimit => {
                Some((io::ErrorKind::InvalidData, "line too long"))
            }
            Self::FrameOverLimit => Some((io::ErrorKind::InvalidData, "frame too large")),
            Self::UnsupportedPrefix => {
                Some((io::ErrorKind::InvalidData, "unsupported RESP prefix"))
            }
            Self::InvalidUtf8 => Some((io::ErrorKind::InvalidData, "invalid simple string")),
            Self::InvalidInteger => Some((io::ErrorKind::InvalidData, "invalid integer")),
            Self::BulkBadTerminator => {
                Some((io::ErrorKind::InvalidData, "bulk string missing terminator"))
            }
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
#[case(NonConsumingCase::UnterminatedOverLimit)]
#[case(NonConsumingCase::FrameOverLimit)]
#[case(NonConsumingCase::UnsupportedPrefix)]
#[case(NonConsumingCase::InvalidUtf8)]
#[case(NonConsumingCase::InvalidInteger)]
#[case(NonConsumingCase::BulkBadTerminator)]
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
    let mut buf = BytesMut::from(b"+OK\r".as_slice());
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
        RespFrame::SimpleString("OK".to_owned()),
        "the completed frame must carry the scanned line"
    );
    assert!(buf.is_empty(), "a completed frame must be consumed");
}

/// Two frames at the exact per-frame limit decode in order.
#[test]
fn successive_frames_decode_from_one_buffer() {
    let mut buf = BytesMut::from(b"+OK\r\n:1\r\n".as_slice());
    let mut decoder = RespFrameCodec::new(5).decoder();

    let first = decoder
        .decode(&mut buf)
        .expect("the first frame decodes")
        .expect("the first frame is present");
    assert_eq!(
        first,
        RespFrame::SimpleString("OK".to_owned()),
        "the first frame must consume exactly `+OK\\r\\n`"
    );
    assert_eq!(
        buf.to_vec(),
        b":1\r\n".to_vec(),
        "the second frame must remain buffered"
    );

    let second = decoder
        .decode(&mut buf)
        .expect("the second frame decodes")
        .expect("the second frame is present");
    assert_eq!(
        second,
        RespFrame::Integer(1),
        "the second frame must consume `:1\\r\\n`"
    );
    assert!(buf.is_empty(), "both frames must be consumed");
}

/// A complete frame consumes only itself, leaving any remainder intact.
#[test]
fn remainder_after_a_complete_frame_stays_unconsumed() {
    let mut buf = BytesMut::from(b"+OK\r\n:1".as_slice());
    let mut decoder = RespFrameCodec::new(5).decoder();
    decoder
        .decode(&mut buf)
        .expect("the complete first frame decodes");
    assert_eq!(
        buf.to_vec(),
        b":1".to_vec(),
        "the incomplete second frame must remain buffered"
    );
    let before = buf.to_vec();
    assert!(
        decoder
            .decode(&mut buf)
            .expect("an incomplete remainder is not an error")
            .is_none(),
        "an incomplete second frame must wait"
    );
    assert_eq!(
        buf.to_vec(),
        before,
        "an incomplete remainder must stay unconsumed"
    );

    let mut buf = BytesMut::from(b"+OK\r\n?".as_slice());
    let mut decoder = RespFrameCodec::new(5).decoder();
    decoder
        .decode(&mut buf)
        .expect("the complete first frame decodes");
    assert_eq!(
        buf.to_vec(),
        b"?".to_vec(),
        "the invalid second frame must remain buffered"
    );
    let before = buf.to_vec();
    let error = decoder
        .decode(&mut buf)
        .expect_err("an invalid second frame must fail");
    assert_eq!(
        error.to_string(),
        "unsupported RESP prefix",
        "the second frame must fail for its own prefix"
    );
    assert_eq!(
        buf.to_vec(),
        before,
        "an invalid remainder must stay unconsumed"
    );
}

/// The scanner cap and the adapter cap are separate limits.
#[test]
fn exact_frame_limit_separates_scanner_and_adapter() {
    use bytes::BufMut;

    let mut accepted = BytesMut::with_capacity(1024);
    accepted.put_u8(b'+');
    accepted.resize(1022, b'a');
    accepted.extend_from_slice(b"\r\n");
    assert_eq!(
        accepted.len(),
        1024,
        "the accepted frame must occupy the exact adapter limit"
    );
    let decoded = RespFrameCodec::new(1024)
        .decoder()
        .decode(&mut accepted)
        .expect("a frame at the exact limit decodes");
    assert_eq!(
        decoded,
        Some(RespFrame::SimpleString("a".repeat(1021))),
        "a 1021-byte body must fit a 1024-byte frame"
    );
    assert!(accepted.is_empty(), "the accepted frame must be consumed");

    let mut rejected = BytesMut::with_capacity(1025);
    rejected.put_u8(b'+');
    rejected.resize(1023, b'a');
    rejected.extend_from_slice(b"\r\n");
    assert_eq!(
        rejected.len(),
        1025,
        "the rejected frame must exceed the adapter limit"
    );
    let before = rejected.to_vec();
    let error = RespFrameCodec::new(1024)
        .decoder()
        .decode(&mut rejected)
        .expect_err("a frame over the adapter limit must fail");
    assert_eq!(
        error.to_string(),
        "frame too large",
        "the adapter must reject the frame after the scanner accepts its line"
    );
    assert_eq!(
        rejected.to_vec(),
        before,
        "the rejected frame must remain unconsumed"
    );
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
