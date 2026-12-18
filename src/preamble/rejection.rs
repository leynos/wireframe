//! Typed preamble failures with distinct consumer and framework outcomes.
//!
//! The bounded reader in [`super`] produces these values for the server's
//! typed rejection callback. Consumer reasons remain available as typed data,
//! while framework read, timeout, size, and decode failures retain separate
//! variants and any original bincode error.

use std::{convert::Infallible, io};

use bincode::error::DecodeError;

use super::PREAMBLE_TOO_LONG_ERROR;

/// A preamble rejection delivered before application dispatch.
///
/// Consumers can choose a reason-dependent reply, or no reply, by matching the
/// variants. Transport errors and deadlines are separate from decoding and
/// consumer rejection; neither string parsing nor inspecting an embedded I/O
/// error is needed to classify them. Only bincode-produced failures retain a
/// raw [`DecodeError`].
///
/// # Examples
///
/// ```
/// use wireframe::preamble::PreambleRejection;
///
/// #[derive(Debug, PartialEq)]
/// enum Reason {
///     UnsupportedVersion,
/// }
/// let rejection = PreambleRejection::Rejected(Reason::UnsupportedVersion);
/// assert_eq!(rejection.reason(), Some(&Reason::UnsupportedVersion));
/// assert!(rejection.decode_error().is_none());
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PreambleRejection<R> {
    /// A consumer-defined rejection of the preamble.
    #[error("preamble rejected: {0:?}")]
    Rejected(R),
    /// The framework's preamble read deadline elapsed.
    #[error("preamble read timed out")]
    TimedOut,
    /// Reading the preamble failed, including an unexpected end of stream.
    #[error("preamble read failed: {error}")]
    Io {
        /// Original transport failure, or `UnexpectedEof` for a closed reader.
        #[source]
        error: io::Error,
        /// Bytes still missing from the requested read increment.
        additional: usize,
    },
    /// The read-buffer cap or bincode's configured limit was exceeded.
    #[error("preamble exceeds the 1024-byte limit")]
    LimitExceeded {
        /// Original bincode error, absent when the framework rejected growth.
        #[source]
        decode_error: Option<DecodeError>,
    },
    /// Bincode rejected the encoding for a reason other than its limit.
    #[error("malformed preamble: {0}")]
    Malformed(#[source] DecodeError),
    /// A decoder claimed to consume more bytes than it received.
    #[error("preamble decoder consumed {consumed} bytes from {available} available bytes")]
    InvalidDecoderOutput {
        /// Number of bytes the decoder claimed to consume.
        consumed: usize,
        /// Number of buffered bytes supplied to the decoder.
        available: usize,
    },
}

impl<R> PreambleRejection<R> {
    /// Return the consumer reason, if this is a consumer rejection.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::preamble::PreambleRejection;
    /// let rejection = PreambleRejection::Rejected(7);
    /// assert_eq!(rejection.reason(), Some(&7));
    /// assert_eq!(PreambleRejection::<u8>::TimedOut.reason(), None);
    /// ```
    #[must_use]
    pub const fn reason(&self) -> Option<&R> {
        match self {
            Self::Rejected(reason) => Some(reason),
            _ => None,
        }
    }

    /// Return the original bincode error, if bincode produced this failure.
    ///
    /// Framework deadlines, read failures, buffer limits, and invalid decoder
    /// output do not synthesize a `DecodeError` for this accessor.
    ///
    /// # Examples
    ///
    /// ```
    /// use bincode::error::DecodeError;
    /// use wireframe::preamble::PreambleRejection;
    /// let rejection = PreambleRejection::<()>::Malformed(DecodeError::Other("bad encoding"));
    /// assert!(matches!(
    ///     rejection.decode_error(),
    ///     Some(DecodeError::Other("bad encoding"))
    /// ));
    /// assert!(PreambleRejection::<()>::TimedOut.decode_error().is_none());
    /// ```
    #[must_use]
    pub const fn decode_error(&self) -> Option<&DecodeError> {
        match self {
            Self::Malformed(error) => Some(error),
            Self::LimitExceeded { decode_error } => decode_error.as_ref(),
            _ => None,
        }
    }
}

impl PreambleRejection<Infallible> {
    /// Preserve the original bincode reader's public error representation.
    #[must_use]
    pub(super) fn into_decode_error(self) -> DecodeError {
        match self {
            Self::Rejected(reason) => match reason {},
            Self::TimedOut => DecodeError::Io {
                inner: io::Error::new(io::ErrorKind::TimedOut, "preamble read timed out"),
                additional: 0,
            },
            Self::Io { error, additional } => DecodeError::Io {
                inner: error,
                additional,
            },
            Self::LimitExceeded { decode_error } => {
                decode_error.unwrap_or(DecodeError::Other(PREAMBLE_TOO_LONG_ERROR))
            }
            Self::Malformed(error) => error,
            Self::InvalidDecoderOutput { .. } => {
                DecodeError::Other("preamble buffer range invalid")
            }
        }
    }
}
