//! Coverage for the staged preamble write and its public error indices.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use bincode::error::EncodeError;
use tokio::io::AsyncWrite;
use wireframe_testing::TestResult;

use super::{PreambleWriteError, encode_and_write_preamble, write_preamble};

/// Message reported by the writer's injected faults.
const WRITE_FAULT: &str = "injected preamble write failure";
/// Message reported by the writer's injected flush fault.
const FLUSH_FAULT: &str = "injected preamble flush failure";
/// Message reported by the failing encoder.
const ENCODE_FAULT: &str = "injected preamble encode failure";

/// Writer that records committed bytes and injects write or flush faults.
#[derive(Debug)]
struct ScriptedWriter {
    /// Bytes the writer has accepted.
    written: Vec<u8>,
    /// Number of flushes observed.
    flush_count: usize,
    /// Largest slice a single write may accept.
    chunk_limit: usize,
    /// Total bytes the writer accepts before reporting a write fault.
    fail_write_after: Option<usize>,
    /// Fault reported by the next flush when present.
    flush_fault: Option<io::ErrorKind>,
}

impl ScriptedWriter {
    /// Build a writer that accepts every byte and flushes successfully.
    fn new() -> Self {
        Self {
            written: Vec::new(),
            flush_count: 0,
            chunk_limit: usize::MAX,
            fail_write_after: None,
            flush_fault: None,
        }
    }

    /// Build a writer that accepts `bytes` bytes before reporting a fault.
    fn failing_write_after(bytes: usize) -> Self {
        Self {
            fail_write_after: Some(bytes),
            ..Self::new()
        }
    }

    /// Build a writer whose flush reports `kind`.
    fn failing_flush(kind: io::ErrorKind) -> Self {
        Self {
            flush_fault: Some(kind),
            ..Self::new()
        }
    }

    /// Build a writer that accepts at most `limit` bytes per write.
    fn chunked(limit: usize) -> Self {
        Self {
            chunk_limit: limit,
            ..Self::new()
        }
    }
}

impl AsyncWrite for ScriptedWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let room = this
            .fail_write_after
            .map_or(usize::MAX, |after| after.saturating_sub(this.written.len()));
        if room == 0 {
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, WRITE_FAULT)));
        }
        let limit = this.chunk_limit.min(room).min(buf.len());
        let Some(chunk) = buf.get(..limit) else {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "chunk range invalid",
            )));
        };
        this.written.extend_from_slice(chunk);
        Poll::Ready(Ok(limit))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        this.flush_count += 1;
        this.flush_fault.map_or(Poll::Ready(Ok(())), |kind| {
            Poll::Ready(Err(io::Error::new(kind, FLUSH_FAULT)))
        })
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// Encoder that fails before producing any bytes.
#[derive(Debug)]
struct FailingEncode;

impl bincode::Encode for FailingEncode {
    fn encode<E: bincode::enc::Encoder>(&self, _encoder: &mut E) -> Result<(), EncodeError> {
        Err(EncodeError::Other(ENCODE_FAULT))
    }
}

/// The unit preamble encodes to no bytes, writes none, and still flushes.
#[tokio::test]
async fn empty_preamble_writes_nothing_but_still_flushes() -> TestResult {
    let encoded = bincode::encode_to_vec(
        (),
        bincode::config::standard()
            .with_big_endian()
            .with_fixed_int_encoding(),
    )?;
    if !encoded.is_empty() {
        return Err(format!("the unit preamble must encode to no bytes, got {encoded:?}").into());
    }

    let mut writer = ScriptedWriter::new();
    encode_and_write_preamble(&mut writer, &())
        .await
        .expect("the unit preamble must encode and write");

    if !writer.written.is_empty() {
        return Err(format!(
            "the unit preamble must write no bytes, got {:?}",
            writer.written
        )
        .into());
    }
    if writer.flush_count != 1 {
        return Err(format!(
            "the staged helper must flush once, got {}",
            writer.flush_count
        )
        .into());
    }
    Ok(())
}

/// A write failure is reported as the I/O stage, not as an encoding failure.
#[tokio::test]
async fn immediate_write_failure_reports_the_io_stage() -> TestResult {
    let mut writer = ScriptedWriter::failing_write_after(0);
    let error = encode_and_write_preamble(&mut writer, &42_u64)
        .await
        .expect_err("the writer must reject the first byte");
    match error {
        PreambleWriteError::Io { inner, index } => {
            if inner.kind() != io::ErrorKind::BrokenPipe {
                return Err(format!("expected BrokenPipe, got {:?}", inner.kind()).into());
            }
            if index != 0 {
                return Err(format!("a write failure must report index 0, got {index}").into());
            }
        }
        other @ PreambleWriteError::Encode(_) => {
            return Err(format!("expected an I/O-stage failure, got {other:?}").into());
        }
    }
    if writer.flush_count != 0 {
        return Err("a failed write must not flush".into());
    }
    Ok(())
}

/// A partial write followed by a fault is still attributed to the write stage.
#[tokio::test]
async fn partial_write_failure_reports_the_write_stage() -> TestResult {
    let mut writer = ScriptedWriter::failing_write_after(3);
    let error = encode_and_write_preamble(&mut writer, &42_u64)
        .await
        .expect_err("the writer must fail after three committed bytes");
    match error {
        PreambleWriteError::Io { index, .. } => {
            if index != 0 {
                return Err(format!("a write failure must report index 0, got {index}").into());
            }
        }
        other @ PreambleWriteError::Encode(_) => {
            return Err(format!("expected an I/O-stage failure, got {other:?}").into());
        }
    }
    if writer.written.len() != 3 {
        return Err(format!(
            "the writer must commit three bytes before failing, got {}",
            writer.written.len()
        )
        .into());
    }
    Ok(())
}

/// A chunked writer that accepts every byte must still complete the preamble.
#[tokio::test]
async fn chunked_writer_reassembles_the_encoded_preamble() -> TestResult {
    let mut writer = ScriptedWriter::chunked(2);
    encode_and_write_preamble(&mut writer, &42_u64)
        .await
        .expect("chunked writes must complete");
    let expected = bincode::encode_to_vec(
        42_u64,
        bincode::config::standard()
            .with_big_endian()
            .with_fixed_int_encoding(),
    )?;
    if writer.written != expected {
        return Err(format!(
            "chunked writes must reassemble {expected:?}, got {:?}",
            writer.written
        )
        .into());
    }
    if writer.flush_count != 1 {
        return Err(format!(
            "the staged helper must flush once, got {}",
            writer.flush_count
        )
        .into());
    }
    Ok(())
}

/// A flush failure reports the encoded length as its index.
#[tokio::test]
async fn flush_failure_reports_the_encoded_length() -> TestResult {
    let mut writer = ScriptedWriter::failing_flush(io::ErrorKind::ConnectionReset);
    let error = encode_and_write_preamble(&mut writer, &42_u64)
        .await
        .expect_err("the writer must fail its flush");
    match error {
        PreambleWriteError::Io { inner, index } => {
            if inner.kind() != io::ErrorKind::ConnectionReset {
                return Err(format!("expected ConnectionReset, got {:?}", inner.kind()).into());
            }
            let expected = writer.written.len();
            if index != expected {
                return Err(format!(
                    "a flush failure must report the encoded length {expected}, got {index}"
                )
                .into());
            }
        }
        other @ PreambleWriteError::Encode(_) => {
            return Err(format!("expected a flush-stage failure, got {other:?}").into());
        }
    }
    Ok(())
}

/// An encoding failure never reaches the writer and is not attributed to I/O.
#[tokio::test]
async fn encoding_failure_is_reported_separately() -> TestResult {
    let mut writer = ScriptedWriter::new();
    let error = encode_and_write_preamble(&mut writer, &FailingEncode)
        .await
        .expect_err("the encoder must fail");
    match error {
        PreambleWriteError::Encode(EncodeError::Other(message)) => {
            if message != ENCODE_FAULT {
                return Err(format!("expected {ENCODE_FAULT:?}, got {message:?}").into());
            }
        }
        other => return Err(format!("expected an encoding failure, got {other:?}").into()),
    }
    if !writer.written.is_empty() || writer.flush_count != 0 {
        return Err("an encoding failure must not touch the writer".into());
    }
    Ok(())
}

/// The public helper keeps its historical write and flush error indices.
#[tokio::test]
async fn public_write_preamble_preserves_error_indices() -> TestResult {
    let mut write_failure = ScriptedWriter::failing_write_after(0);
    let error = write_preamble(&mut write_failure, &42_u64)
        .await
        .expect_err("the writer must reject the first byte");
    match error {
        EncodeError::Io { index, .. } => {
            if index != 0 {
                return Err(format!("a write failure must report index 0, got {index}").into());
            }
        }
        other => return Err(format!("expected EncodeError::Io, got {other:?}").into()),
    }

    let mut flush_failure = ScriptedWriter::failing_flush(io::ErrorKind::ConnectionReset);
    let flush_error = write_preamble(&mut flush_failure, &42_u64)
        .await
        .expect_err("the writer must fail its flush");
    match flush_error {
        EncodeError::Io { index, .. } => {
            let expected = flush_failure.written.len();
            if index != expected {
                return Err(format!(
                    "a flush failure must report the encoded length {expected}, got {index}"
                )
                .into());
            }
        }
        other => return Err(format!("expected EncodeError::Io, got {other:?}").into()),
    }
    Ok(())
}
