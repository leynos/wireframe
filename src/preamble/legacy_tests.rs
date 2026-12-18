//! Compatibility regressions for the original bincode preamble reader.

use std::io::{self, Cursor};

use bincode::{BorrowDecode, error::DecodeError};
use rstest::rstest;

use super::super::{MAX_PREAMBLE_LEN, read_preamble};

#[tokio::test]
async fn a_legacy_bincode_preamble_may_consume_exactly_1024_bytes() {
    let mut reader = Cursor::new(vec![7; MAX_PREAMBLE_LEN + 1]);
    let (value, leftover) = read_preamble::<_, [u8; MAX_PREAMBLE_LEN]>(&mut reader)
        .await
        .expect("the legacy bincode reader must accept the exact buffer cap");
    assert!(
        value.iter().all(|&byte| byte == 7),
        "return the complete array preamble"
    );
    assert!(
        leftover.is_empty(),
        "the bincode reader requests only the preamble bytes"
    );
    assert_eq!(
        reader.position(),
        MAX_PREAMBLE_LEN as u64,
        "leave the next application byte unread"
    );
}

/// Consumer decoder whose first byte requests an impossible extra increment.
struct OverflowingPreamble;

impl<'de> BorrowDecode<'de, ()> for OverflowingPreamble {
    fn borrow_decode<D: bincode::de::BorrowDecoder<'de, Context = ()>>(
        decoder: &mut D,
    ) -> Result<Self, DecodeError> {
        let _prefix = u8::borrow_decode(decoder)?;
        Err(DecodeError::UnexpectedEnd {
            additional: usize::MAX,
        })
    }
}

#[tokio::test]
async fn the_legacy_reader_maps_increment_overflow_to_its_existing_cap_error() {
    let mut reader = Cursor::new([7, 8]);
    let result = read_preamble::<_, OverflowingPreamble>(&mut reader).await;
    assert!(
        matches!(
            result,
            Err(DecodeError::Other(super::super::PREAMBLE_TOO_LONG_ERROR))
        ),
        "overflow must preserve the existing public cap error"
    );
    assert_eq!(
        reader.position(),
        1,
        "overflow must not read the rejected increment"
    );
}

/// A legacy preamble whose value stays on one thread.
struct LocalPreamble(std::rc::Rc<u8>);

impl<'de> BorrowDecode<'de, ()> for LocalPreamble {
    fn borrow_decode<D: bincode::de::BorrowDecoder<'de, Context = ()>>(
        decoder: &mut D,
    ) -> Result<Self, DecodeError> {
        u8::borrow_decode(decoder).map(|value| Self(std::rc::Rc::new(value)))
    }
}

#[tokio::test]
async fn the_legacy_reader_keeps_supporting_values_without_send_or_sync() {
    let mut reader = Cursor::new([42]);
    let (value, leftover) = read_preamble::<_, LocalPreamble>(&mut reader)
        .await
        .expect("the legacy reader must not inherit server decoder bounds");
    assert_eq!(*value.0, 42, "return the local consumer value");
    assert!(leftover.is_empty(), "the local preamble consumes one byte");
}

#[rstest]
#[case::eof(None, io::ErrorKind::UnexpectedEof)]
#[case::transport_error(Some(io::ErrorKind::ConnectionReset), io::ErrorKind::ConnectionReset)]
#[tokio::test]
async fn the_legacy_reader_preserves_io_errors_and_remaining_increment(
    #[case] fault: Option<io::ErrorKind>,
    #[case] expected_kind: io::ErrorKind,
) {
    use tokio::io::AsyncReadExt;

    let mut reader = Cursor::new([1, 2]).chain(super::TerminalReader { fault });
    let failure = read_preamble::<_, u64>(&mut reader)
        .await
        .expect_err("two bytes cannot complete a fixed-width u64");
    let DecodeError::Io { inner, additional } = failure else {
        panic!("the legacy reader must return its original bincode I/O representation");
    };
    assert_eq!(
        inner.kind(),
        expected_kind,
        "retain the transport error kind"
    );
    assert_eq!(
        additional, 6,
        "retain the unread part of the full increment"
    );
    if fault.is_some() {
        assert_eq!(
            inner.to_string(),
            super::INJECTED_READ_ERROR,
            "retain the original transport error"
        );
    }
}
