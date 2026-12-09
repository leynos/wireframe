//! Regressions for preamble allocation limits and the read-buffer growth guard.

use std::{
    io::{self, Cursor},
    pin::Pin,
    task::{Context, Poll},
};

use rstest::rstest;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};
use wireframe_testing::TestResult;

use super::{MAX_PREAMBLE_LEN, encode_and_write_preamble, read_more, read_preamble};

/// Fixed I/O message the terminal reader reports, letting a test prove that
/// `read_more` preserves the original error alongside the shortfall count.
const INJECTED_READ_ERROR: &str = "injected preamble read failure";

/// Configured preamble type containing an owned, peer-sized container.
#[derive(Debug, PartialEq, bincode::Encode, bincode::Decode)]
struct ContainerPreamble(Vec<u8>);

/// Terminal stream that ends the read or fails with a chosen I/O kind.
///
/// The stub never fills the buffer, so a [`Cursor`] chained ahead of it
/// delivers a fixed prefix first and `read_more` then observes the requested
/// terminal path.
#[derive(Debug)]
struct TerminalReader {
    /// Fault reported instead of end-of-stream when present.
    fault: Option<io::ErrorKind>,
}

impl AsyncRead for TerminalReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.fault.map_or(Poll::Ready(Ok(())), |kind| {
            Poll::Ready(Err(io::Error::new(kind, INJECTED_READ_ERROR)))
        })
    }
}

#[rstest]
#[case::above_preamble_ceiling(MAX_PREAMBLE_LEN as u64 + 1)]
#[case::maximum_native_length(usize::MAX as u64)]
#[tokio::test]
async fn oversized_preamble_container_fails_before_reading_its_body(#[case] declared: u64) {
    // Fixed-width big-endian encoding allows the entire attack input to fit
    // in eight bytes, without constructing the declared container.
    let prefix = crate::byte_order::write_network_u64(declared);
    let mut reader = Cursor::new(prefix);
    let error = read_preamble::<_, ContainerPreamble>(&mut reader)
        .await
        .expect_err("declared allocation must exceed the preamble budget");
    assert!(
        matches!(error, bincode::error::DecodeError::LimitExceeded),
        "{error:?}"
    );
    assert_eq!(reader.position(), 8, "reader.position() should equal 8");
    assert!(
        reader.position() <= MAX_PREAMBLE_LEN as u64,
        "assertion failed: reader.position() <= MAX_PREAMBLE_LEN as u64"
    );
}

#[tokio::test]
async fn preamble_read_buffer_accepts_exactly_the_ceiling() {
    let source = vec![0x5a_u8; MAX_PREAMBLE_LEN];
    let mut buffer = Vec::new();
    let mut reader = Cursor::new(source.as_slice());
    read_more(&mut reader, &mut buffer, MAX_PREAMBLE_LEN)
        .await
        .expect("a buffer that lands exactly on the ceiling must be accepted");
    assert_eq!(
        buffer.len(),
        MAX_PREAMBLE_LEN,
        "buffer.len() should equal MAX_PREAMBLE_LEN"
    );
    assert_eq!(buffer, source, "buffer should equal source");
    assert_eq!(
        reader.position(),
        MAX_PREAMBLE_LEN as u64,
        "reader.position() should equal MAX_PREAMBLE_LEN as u64"
    );
}

/// Validate the buffer state after a partial preamble read.
///
/// The read asked for seven bytes and delivered the two-byte prefix, so the
/// remaining five bytes must stay zero-filled for the shortfall report.
fn validate_partial_read_buffer(buffer: &[u8]) -> TestResult {
    if buffer.get(..2) != Some([0xaa_u8, 0xbb].as_slice()) {
        return Err(format!("the two-byte prefix must be retained, got {buffer:?}").into());
    }
    if buffer.len() != 7 {
        return Err(format!(
            "the buffer must hold all 7 requested bytes, got {}",
            buffer.len()
        )
        .into());
    }
    if buffer.get(2..) != Some([0_u8; 5].as_slice()) {
        return Err(format!("the unread tail must stay zero-filled, got {buffer:?}").into());
    }
    Ok(())
}

#[rstest]
#[case::eof_after_partial_read(None, io::ErrorKind::UnexpectedEof)]
#[case::reader_error_after_partial_read(
    Some(io::ErrorKind::ConnectionReset),
    io::ErrorKind::ConnectionReset
)]
#[tokio::test]
async fn partial_preamble_read_reports_missing_bytes(
    #[case] fault: Option<io::ErrorKind>,
    #[case] expected_kind: io::ErrorKind,
) -> TestResult {
    // Seven bytes requested, two delivered by the prefix reader, so the
    // shortfall arithmetic must report five.
    let mut buffer = Vec::new();
    let mut reader = Cursor::new([0xaa_u8, 0xbb]).chain(TerminalReader { fault });
    let error = read_more(&mut reader, &mut buffer, 7)
        .await
        .expect_err("a terminal reader must leave the requested bytes unread");
    let (inner, additional) = match error {
        bincode::error::DecodeError::Io { inner, additional } => (inner, additional),
        other => {
            return Err(
                format!("expected DecodeError::Io after a partial read, got {other:?}").into(),
            );
        }
    };
    if additional != 5 {
        return Err(
            format!("expected 5 missing bytes after a 2-byte prefix, got {additional}").into(),
        );
    }
    if inner.kind() != expected_kind {
        return Err(format!(
            "expected terminal I/O kind {expected_kind:?}, got {:?}",
            inner.kind()
        )
        .into());
    }
    if fault.is_some() && inner.to_string() != INJECTED_READ_ERROR {
        return Err(format!("the injected I/O error must be preserved, got {inner}").into());
    }
    validate_partial_read_buffer(&buffer)?;
    Ok(())
}

#[rstest]
#[case::empty(0)]
#[case::at_accounted_limit(MAX_PREAMBLE_LEN - std::mem::size_of::<u64>())]
#[tokio::test]
async fn bounded_preamble_preserves_valid_containers_and_following_bytes(#[case] length: usize) {
    let value = ContainerPreamble(vec![7; length]);
    let mut bytes = bincode::encode_to_vec(
        &value,
        bincode::config::standard()
            .with_big_endian()
            .with_fixed_int_encoding(),
    )
    .expect("encode valid preamble");
    let encoded_len = bytes.len();
    bytes.extend_from_slice(&[9, 10]);
    let mut reader = Cursor::new(bytes);
    let (decoded, leftover) = read_preamble::<_, ContainerPreamble>(&mut reader)
        .await
        .expect("preamble within the budget must decode");
    assert_eq!(decoded, value, "decoded should equal value");
    assert_eq!(
        leftover,
        [] as [u8; 0],
        "leftover should equal [] as [u8; 0]"
    );
    assert_eq!(
        reader.position(),
        encoded_len as u64,
        "reader.position() should equal encoded_len as u64"
    );
    assert!(
        encoded_len <= MAX_PREAMBLE_LEN,
        "assertion failed: encoded_len <= MAX_PREAMBLE_LEN"
    );
    assert_eq!(
        reader.get_ref().get(encoded_len..),
        Some([9, 10].as_slice()),
        "reader.get_ref().get(encoded_len..) should equal Some([9, 10].as_slice())"
    );
}

/// A zero-length preamble must not wait for the peer to speak.
///
/// The default `()` preamble encodes to no bytes, so decoding it has to succeed
/// both against a stream that never delivers anything and against one whose
/// first bytes are already buffered. A read would report end-of-file in the
/// first case and swallow the peer's input in the second; either way the
/// cursor's position staying at zero proves that nothing was read.
#[rstest]
#[case::silent_peer(&[])]
#[case::bytes_already_buffered(&[9, 10])]
#[tokio::test]
async fn empty_preamble_decodes_without_reading(#[case] pending: &[u8]) {
    let mut reader = Cursor::new(pending);
    let ((), leftover) = read_preamble::<_, ()>(&mut reader)
        .await
        .expect("an empty preamble must decode without reading");
    assert!(leftover.is_empty(), "no bytes are read ahead");
    assert_eq!(
        reader.position(),
        0,
        "the application reads the peer's bytes itself"
    );
}

/// Writer that records accepted bytes and counts flushes.
#[derive(Debug, Default)]
struct FlushProbe {
    /// Bytes accepted by the writer.
    written: Vec<u8>,
    /// Number of flushes observed.
    flushes: usize,
}

impl AsyncWrite for FlushProbe {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        this.written.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().flushes += 1;
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// The unit preamble encodes to no bytes, and the staged helper still flushes.
#[tokio::test]
async fn unit_preamble_encodes_to_no_bytes_and_still_flushes() -> TestResult {
    let config = bincode::config::standard()
        .with_big_endian()
        .with_fixed_int_encoding();
    let encoded = bincode::encode_to_vec((), config)?;
    if !encoded.is_empty() {
        return Err("the unit preamble must encode to no bytes".into());
    }

    let mut probe = FlushProbe::default();
    if encode_and_write_preamble(&mut probe, &()).await.is_err() {
        return Err("the unit preamble must stage and flush".into());
    }
    if !probe.written.is_empty() {
        return Err("the unit preamble must write no bytes".into());
    }
    if probe.flushes != 1 {
        return Err(format!("the staged helper must flush once, got {}", probe.flushes).into());
    }
    Ok(())
}
