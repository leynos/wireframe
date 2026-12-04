//! Connection preamble encoding and decoding utilities.
//!
//! The optional preamble is exchanged before processing a connection. This
//! module provides helpers to encode and decode preambles using `bincode`.

use std::convert::Infallible;
use std::time::Duration;
use bincode::{
    BorrowDecode,
    Encode,
    config,
    encode_to_vec,
    error::{DecodeError, EncodeError},
};
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[cfg(test)]
mod arithmetic_tests;

mod decoder;

mod rejection;

pub use decoder::{PreambleDecodeStep, PreambleDecoder, decode_bincode_prefix};
pub use rejection::PreambleRejection;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod write_tests;

/// Default deadline for a connection preamble exchange.
///
/// The client bounds its preamble write and reply handler with this deadline
/// unless [`WireframeClientBuilder::preamble_timeout`] or
/// [`WireframeClientBuilder::disable_preamble_timeout`] changes it. The server
/// uses the same default for its preamble read.
///
/// [`WireframeClientBuilder::preamble_timeout`]: crate::client::WireframeClientBuilder::preamble_timeout
/// [`WireframeClientBuilder::disable_preamble_timeout`]: crate::client::WireframeClientBuilder::disable_preamble_timeout
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use wireframe::preamble::DEFAULT_PREAMBLE_TIMEOUT;
///
/// assert_eq!(DEFAULT_PREAMBLE_TIMEOUT, Duration::from_secs(10));
/// ```
pub const DEFAULT_PREAMBLE_TIMEOUT: Duration = Duration::from_secs(10);

/// Bound preamble reads so a peer cannot grow the initial buffer indefinitely.
const MAX_PREAMBLE_LEN: usize = 1024;

/// Stable error text shared by the preamble read guard and rejection metrics.
pub(crate) const PREAMBLE_TOO_LONG_ERROR: &str = "preamble too long";

/// Trait bound for types accepted as connection preambles.
///
/// The bound allows decoding borrowed data for any lifetime without
/// requiring an external decoding context. `Sync` is required because
/// preamble values are shared by reference with asynchronous handlers.
pub trait Preamble: for<'de> BorrowDecode<'de, ()> + Send + Sync + 'static {}

impl<T> Preamble for T where for<'de> T: BorrowDecode<'de, ()> + Send + Sync + 'static {}

/// Compute the end of a requested preamble-buffer growth.
///
/// Returns `Some(end)` only when `start + additional` is representable and
/// `end <= MAX_PREAMBLE_LEN`. A returned end is therefore at least `start`
/// and never exceeds the cap. An addition that would wrap, or a result that
/// would leave the cap (including a `start` already above it), returns `None`
/// instead of panicking or wrapping.
///
/// # Examples
///
/// ```text
/// checked_preamble_end(0, MAX_PREAMBLE_LEN) == Some(MAX_PREAMBLE_LEN);
/// checked_preamble_end(0, MAX_PREAMBLE_LEN + 1) == None;
/// checked_preamble_end(1, usize::MAX) == None;
/// ```
const fn checked_preamble_end(start: usize, additional: usize) -> Option<usize> {
    let Some(end) = start.checked_add(additional) else {
        return None;
    };
    if end <= MAX_PREAMBLE_LEN {
        Some(end)
    } else {
        None
    }
}

/// Decode a framework-fed prefix and retain unconsumed bytes for the application.
///
/// The closure keeps the legacy reader's generic bounds independent from the
/// server registration trait. The framework owns buffer growth and all I/O.
pub(crate) async fn read_preamble_with_decoder<R, T, E, D>(
    reader: &mut R,
    mut decode: D,
) -> Result<(T, Vec<u8>), PreambleRejection<E>>
where
    R: AsyncRead + Unpin,
    D: FnMut(&[u8]) -> PreambleDecodeStep<T, E>,
{
    // The empty prefix may already be a complete value, notably for `()`.
    let mut buffer = Vec::new();
    loop {
        match decode(&buffer) {
            PreambleDecodeStep::Complete { value, consumed } => {
                if consumed > buffer.len() {
                    return Err(PreambleRejection::InvalidDecoderOutput {
                        consumed,
                        available: buffer.len(),
                    });
                }
                return Ok((value, buffer.split_off(consumed)));
            }
            PreambleDecodeStep::NeedMore { additional } => {
                // A zero shortfall must make progress rather than spin.
                read_more(reader, &mut buffer, additional.max(1)).await?;
            }
            PreambleDecodeStep::Rejected(reason) => {
                return Err(PreambleRejection::Rejected(reason));
            }
            PreambleDecodeStep::Malformed(error) => {
                return Err(if matches!(error, DecodeError::LimitExceeded) {
                    PreambleRejection::LimitExceeded {
                        decode_error: Some(error),
                    }
                } else {
                    PreambleRejection::Malformed(error)
                });
            }
        }
    }
}


/// Read exactly the requested additional bytes while enforcing the preamble cap.
///
/// The growth target is computed and validated by [`checked_preamble_end`]
/// before the buffer is resized or the reader is polled. A request that would
/// overflow `usize` or exceed [`MAX_PREAMBLE_LEN`] returns the typed
/// [`PreambleRejection::LimitExceeded`] without mutating the buffer,
/// allocating, or consuming input.
async fn read_more<R, E>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    additional: usize,
) -> Result<(), PreambleRejection<E>>
where
    R: AsyncRead + Unpin,
{
    let start = buf.len();
    let Some(end) = checked_preamble_end(start, additional) else {
        return Err(PreambleRejection::LimitExceeded { decode_error: None });
    };
    buf.resize(end, 0);
    let mut read = 0;
    while read < additional {
        let range_start = start + read;
        let available = buf.len();
        let chunk =
            buf.get_mut(range_start..end)
                .ok_or(PreambleRejection::InvalidDecoderOutput {
                    consumed: range_start,
                    available,
                })?;
        match reader.read(chunk).await {
            Ok(0) => {
                return Err(PreambleRejection::Io {
                    error: io::Error::from(io::ErrorKind::UnexpectedEof),
                    additional: additional - read,
                });
            }
            Ok(n) => read += n,
            Err(error) => {
                return Err(PreambleRejection::Io {
                    error,
                    additional: additional - read,
                });
            }
        }
    }
    Ok(())
}

/// Asynchronously read and decode a connection preamble using bincode.
///
/// This helper reads the exact number of bytes required by `T`, as
/// indicated by [`DecodeError::UnexpectedEnd`]. Additional bytes are
/// requested from `reader` until decoding succeeds or fails for some
/// other reason. A preamble that encodes to no bytes, such as the
/// default `()`, decodes without reading anything, so a connection
/// whose client waits for an unsolicited frame still reaches setup.
///
/// Attempts to decode a value of type `T` from the beginning of the
/// byte stream, reading more bytes as needed until decoding succeeds or
/// an error occurs. Any bytes remaining after the decoded value are
/// returned as leftovers.
///
/// Decoding bounds bincode's accounted allocation at `MAX_PREAMBLE_LEN`
/// (1 KiB), rejecting oversized `Vec<u8>` lengths before allocation. The limit
/// follows bincode's resource accounting; type-specific resource bounds need
/// independent validation.
///
/// # Returns
///
/// A tuple containing the decoded value and any leftover bytes.
///
/// # Errors
///
/// Returns a [`DecodeError`] if decoding fails or if an I/O error occurs
/// while reading from `reader`.
///
/// # Examples
///
/// ```
/// use tokio::io::BufReader;
/// use wireframe::preamble::read_preamble;
///
/// #[derive(Debug, PartialEq, bincode::Encode, bincode::BorrowDecode)]
/// struct MyPreamble(u64);
///
/// #[tokio::main]
/// async fn main() {
///     let data = bincode::encode_to_vec(
///         MyPreamble(42),
///         bincode::config::standard()
///             .with_big_endian()
///             .with_fixed_int_encoding(),
///     )
///     .expect("Failed to encode example preamble");
///     let mut reader = BufReader::new(&data[..]);
///     let (preamble, leftover) = read_preamble::<_, MyPreamble>(&mut reader)
///         .await
///         .expect("Failed to decode preamble bytes");
///     assert_eq!(preamble.0, 42);
///     assert!(leftover.is_empty());
/// }
/// ```
pub async fn read_preamble<R, T>(reader: &mut R) -> Result<(T, Vec<u8>), DecodeError>
where
    R: AsyncRead + Unpin,
    // Decode borrowed data for any lifetime without external context.
    for<'de> T: BorrowDecode<'de, ()>,
{
    read_preamble_with_decoder(reader, decode_bincode_prefix::<T, Infallible>)
        .await
        .map_err(PreambleRejection::into_decode_error)
}

/// Failure from the staged preamble write.
///
/// The stage is explicit so a caller can distinguish an encoding failure from
/// a socket write or flush failure. The `index` reports the bytes the writer
/// had committed when the failure occurred, matching the indices
/// [`write_preamble`] reports through [`EncodeError::Io`].
#[derive(Debug)]
pub(crate) enum PreambleWriteError {
    /// The preamble could not be encoded.
    Encode(EncodeError),
    /// The encoded bytes could not be written or flushed.
    Io {
        /// The underlying socket failure.
        inner: io::Error,
        /// Bytes committed before the failure: zero for the write stage and
        /// the encoded length for the flush stage.
        index: usize,
    },
}

/// Encode a preamble and write every byte, reporting the failing stage.
///
/// [`write_preamble`] and the client preamble exchange share this helper so an
/// encoding failure is never mistaken for a transport failure. `write_all`
/// retries partial writes internally, so only a genuine writer error reaches
/// the `Io` arm.
pub(crate) async fn encode_and_write_preamble<W, T>(
    writer: &mut W,
    preamble: &T,
) -> Result<(), PreambleWriteError>
where
    W: AsyncWrite + Unpin,
    T: Encode,
{
    let config = config::standard()
        .with_big_endian()
        .with_fixed_int_encoding();
    let bytes = encode_to_vec(preamble, config).map_err(PreambleWriteError::Encode)?;
    writer
        .write_all(&bytes)
        .await
        .map_err(|inner| PreambleWriteError::Io { inner, index: 0 })?;
    writer
        .flush()
        .await
        .map_err(|inner| PreambleWriteError::Io {
            inner,
            index: bytes.len(),
        })?;
    Ok(())
}

/// Asynchronously encode and write a connection preamble using bincode.
///
/// This helper encodes the preamble using the same configuration as
/// [`read_preamble`] (big-endian, fixed int encoding) and writes the
/// resulting bytes to the provided writer.
///
/// # Errors
///
/// Returns an [`EncodeError`] if encoding fails, or wraps an I/O error
/// if writing to `writer` fails. A write failure reports index zero and a
/// flush failure reports the encoded length, as [`EncodeError::Io`] has always
/// done.
///
/// # Examples
///
/// ```
/// use tokio::io::{AsyncReadExt, duplex};
/// use wireframe::preamble::{read_preamble, write_preamble};
///
/// #[derive(Debug, PartialEq, bincode::Encode, bincode::BorrowDecode)]
/// struct MyPreamble(u64);
///
/// #[tokio::main]
/// async fn main() {
///     let (mut client, mut server) = duplex(64);
///     write_preamble(&mut client, &MyPreamble(42))
///         .await
///         .expect("Failed to write preamble");
///     drop(client);
///
///     let (decoded, leftover) = read_preamble::<_, MyPreamble>(&mut server)
///         .await
///         .expect("Failed to read preamble");
///     assert_eq!(decoded.0, 42);
///     assert!(leftover.is_empty());
/// }
/// ```
pub async fn write_preamble<W, T>(writer: &mut W, preamble: &T) -> Result<(), EncodeError>
where
    W: AsyncWrite + Unpin,
    T: Encode,
{
    encode_and_write_preamble(writer, preamble)
        .await
        .map_err(|error| match error {
            PreambleWriteError::Encode(source) => source,
            PreambleWriteError::Io { inner, index } => EncodeError::Io { inner, index },
        })
}
// weave: run 'weave explain src/preamble/mod.rs' for per-hunk detail, 'weave check' to verify your resolution
