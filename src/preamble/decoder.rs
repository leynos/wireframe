//! Synchronous decoding decisions for framework-fed preamble bytes.
//!
//! [`PreambleDecoder`] lets a consumer classify buffered wire bytes without
//! taking ownership of transport reads. Its [`PreambleDecodeStep`] results
//! drive the bounded reader in [`super`], while [`decode_bincode_prefix`]
//! adapts bincode decoding to the same contract.

use std::fmt::Debug;

use bincode::{BorrowDecode, borrow_decode_from_slice, config, error::DecodeError};

use super::MAX_PREAMBLE_LEN;

/// The next action after inspecting the currently buffered preamble bytes.
///
/// A decoder sees the raw wire prefix, starting with an empty slice. It may
/// request another bounded increment, finish at a byte boundary, or reject the
/// peer. The framework owns all reads and retains bytes beyond `consumed` for
/// application processing.
///
/// This enum is non-exhaustive. Downstream matches must retain a wildcard arm
/// so future decoding outcomes can be added without breaking consumers.
#[derive(Debug)]
#[must_use]
#[non_exhaustive]
pub enum PreambleDecodeStep<T, R> {
    /// A complete preamble and the number of wire bytes it consumed.
    Complete {
        /// Decoded value passed to the existing success handler.
        value: T,
        /// Number of bytes consumed from the beginning of the supplied slice.
        consumed: usize,
    },
    /// Read a further increment before calling the decoder again.
    NeedMore {
        /// Additional bytes needed; zero is normalized to one by the reader.
        additional: usize,
    },
    /// The consumer rejected the prefix for this reason.
    Reject(R),
    /// Bincode could not decode the supplied encoding.
    ///
    /// A bincode [`DecodeError::LimitExceeded`] is classified separately as
    /// [`super::PreambleRejection::LimitExceeded`] by the framework reader.
    Malformed(DecodeError),
}

impl<T, R> PreambleDecodeStep<T, R> {
    /// Validate or transform a complete value, preserving its wire boundary.
    ///
    /// The mapping runs only after decoding the whole value. It cannot reject
    /// an earlier protocol stage before the remaining fields arrive. A staged
    /// handshake must inspect the raw prefix in its decoder instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use wireframe::preamble::PreambleDecodeStep;
    ///
    /// let decoded = PreambleDecodeStep::Complete {
    ///     value: 3_u8,
    ///     consumed: 1,
    /// };
    /// let validated = decoded.try_map(|version| {
    ///     if version == 1 {
    ///         Ok(version)
    ///     } else {
    ///         Err("unsupported version")
    ///     }
    /// });
    /// assert!(matches!(
    ///     validated,
    ///     PreambleDecodeStep::Reject("unsupported version")
    /// ));
    /// ```
    pub fn try_map<U, F>(self, map: F) -> PreambleDecodeStep<U, R>
    where
        F: FnOnce(T) -> Result<U, R>,
    {
        match self {
            Self::Complete { value, consumed } => match map(value) {
                Ok(mapped) => PreambleDecodeStep::Complete {
                    value: mapped,
                    consumed,
                },
                Err(reason) => PreambleDecodeStep::Reject(reason),
            },
            Self::NeedMore { additional } => PreambleDecodeStep::NeedMore { additional },
            Self::Reject(reason) => PreambleDecodeStep::Reject(reason),
            Self::Malformed(error) => PreambleDecodeStep::Malformed(error),
        }
    }
}

/// A synchronous decoder that inspects preamble bytes supplied by Wireframe.
///
/// The decoder performs no I/O. It receives the complete buffered prefix on
/// every call, starting with an empty slice, and must return promptly. The
/// framework bounds its read buffer to 1 KiB; allocations and CPU work inside
/// a consumer decoder beyond that buffer are not framework-bounded. In
/// particular, an asynchronous read deadline cannot pre-empt synchronous work.
///
/// Closures with the matching signature implement this trait.
///
/// # Examples
///
/// ```
/// use wireframe::preamble::{PreambleDecodeStep, PreambleDecoder, decode_bincode_prefix};
///
/// let decoder = |bytes: &[u8]| decode_bincode_prefix::<u8, ()>(bytes);
/// assert!(matches!(
///     decoder.decode(&[42]),
///     PreambleDecodeStep::Complete {
///         value: 42,
///         consumed: 1,
///     }
/// ));
/// ```
pub trait PreambleDecoder<T>: Send + Sync + 'static {
    /// Consumer-defined reason delivered to the paired rejection handler.
    type Rejection: Debug + Send + Sync + 'static;

    /// Inspect raw wire bytes without performing I/O.
    fn decode(&self, bytes: &[u8]) -> PreambleDecodeStep<T, Self::Rejection>;
}

impl<T, R, F> PreambleDecoder<T> for F
where
    F: Fn(&[u8]) -> PreambleDecodeStep<T, R> + Send + Sync + 'static,
    R: Debug + Send + Sync + 'static,
{
    type Rejection = R;

    fn decode(&self, bytes: &[u8]) -> PreambleDecodeStep<T, Self::Rejection> { self(bytes) }
}

/// Decode a bincode value at the start of a raw preamble wire prefix.
///
/// Uses the same big-endian, fixed-width integer configuration and 1 KiB
/// bincode allocation accounting as [`super::read_preamble`]. A short prefix
/// requests bincode's estimated additional byte count. Other bincode errors
/// remain available unchanged through [`PreambleDecodeStep::Malformed`]. Bytes
/// after the decoded value are excluded from `consumed`.
///
/// Use [`PreambleDecodeStep::try_map`] for validation after full decoding. To
/// reject before the full value arrives, inspect earlier raw fields directly
/// in a [`PreambleDecoder`]; this helper does not implement staged rejection.
///
/// # Examples
///
/// ```
/// use wireframe::preamble::{PreambleDecodeStep, decode_bincode_prefix};
///
/// let step = decode_bincode_prefix::<u16, ()>(&[0, 7, 99]);
/// assert!(matches!(
///     step,
///     PreambleDecodeStep::Complete {
///         value: 7,
///         consumed: 2
///     }
/// ));
/// assert!(matches!(
///     decode_bincode_prefix::<u16, ()>(&[0]),
///     PreambleDecodeStep::NeedMore { additional: 1 }
/// ));
/// ```
pub fn decode_bincode_prefix<T, R>(bytes: &[u8]) -> PreambleDecodeStep<T, R>
where
    for<'de> T: BorrowDecode<'de, ()>,
{
    let configuration = config::standard()
        .with_big_endian()
        .with_fixed_int_encoding()
        .with_limit::<MAX_PREAMBLE_LEN>();
    match borrow_decode_from_slice::<T, _>(bytes, configuration) {
        Ok((value, consumed)) => PreambleDecodeStep::Complete { value, consumed },
        Err(DecodeError::UnexpectedEnd { additional }) => {
            PreambleDecodeStep::NeedMore { additional }
        }
        Err(error) => PreambleDecodeStep::Malformed(error),
    }
}
