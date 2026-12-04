//! Typed reader boundary, progress, and transport-failure regressions.

use std::{
    cell::Cell,
    convert::Infallible,
    io::{self, Cursor},
};

use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

use super::{
    super::{PreambleDecodeStep, PreambleRejection, read_preamble_with_decoder},
    INJECTED_READ_ERROR,
    TerminalReader,
};

/// Consumer-only reasons do not need to implement `Display` or `Error`.
#[derive(Debug, PartialEq)]
enum Reason {
    /// Reject a peer that belongs to another protocol.
    WrongProtocol,
}

#[rstest]
#[case::consumer_rejection(false)]
#[case::malformed_encoding(true)]
#[tokio::test]
async fn terminal_decoder_outcomes_do_not_read(#[case] malformed: bool) {
    let mut reader = Cursor::new([9]);
    let calls = Cell::new(0);
    let error = read_preamble_with_decoder(&mut reader, |bytes| {
        calls.set(calls.get() + 1);
        assert!(bytes.is_empty(), "the decoder sees an empty prefix first");
        if malformed {
            PreambleDecodeStep::<(), _>::Malformed(bincode::error::DecodeError::Other("bad"))
        } else {
            PreambleDecodeStep::Rejected(Reason::WrongProtocol)
        }
    })
    .await
    .expect_err("a terminal decoder result must reject the connection");
    assert_eq!(calls.get(), 1, "terminal outcomes stop decoding");
    assert_eq!(
        reader.position(),
        0,
        "terminal outcomes must not read the peer"
    );
    if malformed {
        assert!(
            matches!(error, PreambleRejection::Malformed(_)),
            "preserve malformed encoding"
        );
    } else {
        assert_eq!(
            error.reason(),
            Some(&Reason::WrongProtocol),
            "preserve the consumer reason"
        );
    }
}

#[rstest]
#[case::empty_buffer(0)]
#[case::after_read(2)]
#[tokio::test]
async fn completion_outside_the_supplied_prefix_is_rejected(#[case] available: usize) {
    let mut reader = Cursor::new([1, 2]);
    let error = read_preamble_with_decoder(&mut reader, |bytes| {
        if bytes.len() < available {
            PreambleDecodeStep::NeedMore {
                additional: available,
            }
        } else {
            PreambleDecodeStep::<(), Infallible>::Complete {
                value: (),
                consumed: available + 1,
            }
        }
    })
    .await
    .expect_err("out-of-range consumed counts must not reach split_off");
    assert!(
        matches!(error, PreambleRejection::InvalidDecoderOutput {
        consumed, available: supplied,
    } if consumed == available + 1 && supplied == available),
        "report the invalid boundary: {error:?}"
    );
    assert_eq!(
        reader.position(),
        u64::try_from(available).expect("small prefix length"),
        "only the requested prefix may be read"
    );
}

#[tokio::test]
async fn zero_shortfall_requests_one_byte_before_decoding_again() {
    let mut reader = Cursor::new([42, 99]);
    let result = read_preamble_with_decoder(&mut reader, |bytes| {
        bytes.first().map_or(
            PreambleDecodeStep::<_, Infallible>::NeedMore { additional: 0 },
            |&value| PreambleDecodeStep::Complete { value, consumed: 1 },
        )
    })
    .await
    .expect("a zero shortfall must still make progress");
    assert_eq!(result, (42, Vec::new()), "one byte completes the preamble");
    assert_eq!(
        reader.position(),
        1,
        "a zero shortfall must read exactly one byte"
    );
}

#[tokio::test]
async fn decoding_an_empty_value_never_polls_the_transport() {
    let mut reader = TerminalReader {
        fault: Some(io::ErrorKind::ConnectionReset),
    };
    let result = read_preamble_with_decoder(&mut reader, |bytes| {
        assert!(bytes.is_empty(), "decoding starts without reading");
        PreambleDecodeStep::<_, Infallible>::Complete {
            value: (),
            consumed: 0,
        }
    })
    .await
    .expect("an empty preamble must succeed even if reading would fail");
    assert_eq!(
        result,
        ((), Vec::new()),
        "an empty value has no leftover bytes"
    );
}

#[rstest]
#[case::eof(None, io::ErrorKind::UnexpectedEof)]
#[case::transport_error(Some(io::ErrorKind::ConnectionReset), io::ErrorKind::ConnectionReset)]
#[tokio::test]
async fn full_read_increment_preserves_transport_error_and_shortfall(
    #[case] fault: Option<io::ErrorKind>,
    #[case] expected_kind: io::ErrorKind,
) {
    let mut reader = Cursor::new([1, 2]).chain(TerminalReader { fault });
    let calls = Cell::new(0);
    let error = read_preamble_with_decoder(&mut reader, |_bytes| {
        calls.set(calls.get() + 1);
        PreambleDecodeStep::<(), Infallible>::NeedMore { additional: 7 }
    })
    .await
    .expect_err("a partial increment must fail before another decode");
    assert_eq!(calls.get(), 1, "do not decode a partially filled increment");
    assert!(
        error.decode_error().is_none(),
        "framework reads do not synthesize bincode errors"
    );
    let PreambleRejection::Io {
        error: transport,
        additional,
    } = error
    else {
        panic!("a terminal reader must produce a transport failure");
    };
    assert_eq!(additional, 5, "retain the remaining requested byte count");
    assert_eq!(
        transport.kind(),
        expected_kind,
        "retain the transport failure kind"
    );
    if fault.is_some() {
        assert_eq!(
            transport.to_string(),
            INJECTED_READ_ERROR,
            "retain the original error"
        );
    }
}

#[tokio::test]
async fn successful_decoder_splits_leftovers_at_its_consumed_boundary() {
    let (mut writer, mut reader) = duplex(16);
    writer
        .write_all(&[1, 2, 9, 10, 11])
        .await
        .expect("write a coalesced handshake and message");
    let (value, leftovers) = read_preamble_with_decoder(&mut reader, |bytes| {
        if bytes.len() < 4 {
            PreambleDecodeStep::<_, Infallible>::NeedMore { additional: 4 }
        } else {
            PreambleDecodeStep::Complete {
                value: 7,
                consumed: 2,
            }
        }
    })
    .await
    .expect("the preamble decoder must complete");
    assert_eq!(value, 7, "return the consumer value");
    assert_eq!(
        leftovers,
        [9, 10],
        "replay exactly the buffered application suffix"
    );
    assert_eq!(
        reader
            .read_u8()
            .await
            .expect("read the remaining message byte"),
        11,
        "bytes beyond the requested increment stay in the stream"
    );
}
