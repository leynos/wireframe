//! Allocation-free validation of an encoded [`Frame`] before bincode decodes it.
//!
//! bincode reserves container capacity from the peer-declared entry count
//! before it reads any entry. A small payload can therefore declare a huge
//! [`HashMap`](std::collections::HashMap) and force allocation and
//! initialization work far beyond its own size. The preflight walks the same
//! prefix bincode would read, checks every declared count and string length
//! against the bytes that actually remain, and mirrors the decoder's
//! claimed-byte budget for container reservations.

use bincode::{
    config,
    error::{AllowedEnumVariants, DecodeError},
};
use wireframe::message::Message;

use super::packet::Frame;

/// Maximum number of header entries accepted in one frame.
///
/// A frame that fits the default 1 KiB codec cannot carry more than 512
/// minimal entries anyway; this fixed policy cap keeps the reservation
/// predictable even when a caller raises the codec limit.
pub(crate) const MAX_HEADERS: usize = 256;

/// Smallest number of bytes one header entry can occupy: two empty strings.
const MIN_HEADER_ENTRY_BYTES: usize = 2;

/// Variant index of [`super::packet::ExamplePacket::Ping`].
const PING_VARIANT: u32 = 0;

/// Variant index of [`super::packet::ExamplePacket::Chat`].
const CHAT_VARIANT: u32 = 1;

/// Variant index of [`super::packet::ExamplePacket::Stats`].
const STATS_VARIANT: u32 = 2;

/// Variant range advertised when a packet discriminator is rejected.
const ALLOWED_VARIANTS: AllowedEnumVariants = AllowedEnumVariants::Range {
    min: PING_VARIANT,
    max: STATS_VARIANT,
};

/// Validate the encoded [`Frame`] prefix and return its consumed length.
///
/// The check performs no allocation. It mirrors bincode's claimed-byte
/// accounting for length prefixes, strings and container reservations, so an
/// accepted prefix is also within the bounded decoder's budget. Trailing bytes
/// after a complete frame are accepted, matching bincode's prefix-decoding
/// behaviour.
///
/// # Errors
///
/// Returns a [`DecodeError`] when a declared count or string length cannot be
/// satisfied by the remaining bytes, a string is not valid UTF-8, or the packet
/// discriminator is unknown. It never returns [`DecodeError::LimitExceeded`].
///
/// # Examples
///
/// This example stays `rust,ignore` because it calls the crate-private
/// `preflight_frame` helper in the example crate; a standalone doctest cannot
/// name that helper.
///
/// ```rust,ignore
/// // A ping frame is an empty header map followed by the ping discriminator.
/// let bytes = [0_u8, 0_u8];
/// assert_eq!(preflight_frame(&bytes).expect("valid frame"), bytes.len());
/// ```
///
/// This example also stays `rust,ignore` because it relies on the
/// crate-private `preflight_frame` helper and the surrounding imports.
///
/// ```rust,ignore
/// // A huge declared count is rejected before bincode can reserve the map,
/// // even though no entry bytes follow.
/// let bytes = bincode::encode_to_vec(100_000_u64, bincode::config::standard())
///     .expect("encode count");
/// assert!(preflight_frame(&bytes).is_err());
/// ```
#[must_use = "the preflight result decides whether decoding may proceed"]
pub(crate) fn preflight_frame(bytes: &[u8]) -> Result<usize, DecodeError> {
    let mut reader = Reader::new(bytes);
    validate_headers(&mut reader)?;
    validate_packet(&mut reader)?;
    Ok(reader.offset())
}

/// Validate the header count and every encoded header entry.
fn validate_headers(reader: &mut Reader<'_>) -> Result<(), DecodeError> {
    let declared_headers = reader.read_u64()?;
    let header_count = validate_header_count(reader, declared_headers)?;
    let entry_claim = std::mem::size_of::<(String, String)>();
    reader.claim(header_count.saturating_mul(entry_claim))?;
    for _ in 0..header_count {
        reader.unclaim(entry_claim);
        reader.read_string()?;
        reader.read_string()?;
    }
    Ok(())
}

/// Validate the packet discriminator and its variant payload.
fn validate_packet(reader: &mut Reader<'_>) -> Result<(), DecodeError> {
    let variant = reader.read_u32()?;
    match variant {
        PING_VARIANT => Ok(()),
        CHAT_VARIANT => validate_chat(reader),
        STATS_VARIANT => validate_stats(reader),
        found => Err(DecodeError::UnexpectedVariant {
            type_name: "ExamplePacket",
            allowed: &ALLOWED_VARIANTS,
            found,
        }),
    }
}

/// Validate a chat packet's user and message strings.
fn validate_chat(reader: &mut Reader<'_>) -> Result<(), DecodeError> {
    reader.read_string()?;
    reader.read_string()
}

/// Validate a stats packet's element count and every element.
fn validate_stats(reader: &mut Reader<'_>) -> Result<(), DecodeError> {
    let declared_count = reader.read_u64()?;
    let count = validate_element_count(reader, declared_count)?;
    for _ in 0..count {
        reader.read_element()?;
    }
    Ok(())
}

/// Decode `bytes` as a [`Frame`] after validating its declared lengths.
///
/// # Errors
///
/// Returns the preflight error when the declared counts or lengths exceed the
/// remaining bytes, or bincode's decode error when the bytes are not a valid
/// [`Frame`] prefix.
///
/// # Examples
///
/// This example stays `rust,ignore` because `Frame`, `ExamplePacket`, and
/// `decode_frame` are `pub(crate)` names in the example crate, not a standalone
/// public API.
///
/// ```rust,ignore
/// use std::collections::HashMap;
///
/// let frame = Frame {
///     headers: HashMap::new(),
///     packet: ExamplePacket::Ping,
/// };
/// let bytes = bincode::encode_to_vec(&frame, bincode::config::standard())
///     .expect("encode frame");
/// let (decoded, consumed) = decode_frame(&bytes).expect("valid frame");
/// assert!(matches!(decoded.packet, ExamplePacket::Ping));
/// assert_eq!(consumed, bytes.len());
/// ```
#[must_use = "the decoded frame and consumed count must be used"]
pub(crate) fn decode_frame(bytes: &[u8]) -> Result<(Frame, usize), DecodeError> {
    decode_frame_with(bytes, Frame::from_bytes)
}

/// Decode `bytes` with `decoder` after the shared allocation-free preflight.
///
/// The decoder receives the original slice, and its result, including the
/// consumed count, is returned unchanged. The preflight bound is relative to
/// the input bytes, not a whole-request heap quota.
///
/// # Errors
///
/// Returns the preflight error before invoking `decoder` when a declared count
/// or length cannot be satisfied, and otherwise returns the decoder's error.
///
/// # Examples
///
/// This example stays `rust,ignore` because it calls the crate-private
/// `decode_frame_with` and `Frame::from_bytes` in the example crate.
///
/// ```rust,ignore
/// let bytes = [0_u8, 0_u8];
/// let (_, consumed) = decode_frame_with(&bytes, Frame::from_bytes)
///     .expect("preflight and decoder accept a ping frame");
/// assert_eq!(consumed, bytes.len());
/// ```
#[must_use = "the decoded frame and consumed count must be used"]
pub(crate) fn decode_frame_with<D>(bytes: &[u8], decoder: D) -> Result<(Frame, usize), DecodeError>
where
    D: FnOnce(&[u8]) -> Result<(Frame, usize), DecodeError>,
{
    preflight_frame(bytes)?;
    decoder(bytes)
}

/// Reject a header count that cannot fit or exceeds the policy cap.
fn validate_header_count(reader: &Reader<'_>, declared: u64) -> Result<usize, DecodeError> {
    let count = usize::try_from(declared)
        .map_err(|_| DecodeError::Other("header count does not fit in usize"))?;
    if count > MAX_HEADERS {
        return Err(DecodeError::Other("header count exceeds MAX_HEADERS"));
    }
    let available = reader.remaining().len();
    let max_entries = available
        .checked_div(MIN_HEADER_ENTRY_BYTES)
        .unwrap_or_default();
    if count > max_entries {
        let required = count.saturating_mul(MIN_HEADER_ENTRY_BYTES);
        let additional = required.saturating_sub(available);
        return Err(DecodeError::UnexpectedEnd { additional });
    }
    Ok(count)
}

/// Reject a `Stats` element count the decoder budget or bytes cannot satisfy.
///
/// bincode claims `count * size_of::<u32>()` bytes from its running total
/// before it reads the vector. The preflight mirrors that claim: the total
/// includes eight bytes per length prefix, four bytes for the variant, and the
/// string bytes already walked, so it remains a true superset of the full
/// decoder even when a caller raises the codec limit.
fn validate_element_count(reader: &Reader<'_>, declared: u64) -> Result<usize, DecodeError> {
    let count = usize::try_from(declared)
        .map_err(|_| DecodeError::Other("element count does not fit in usize"))?;
    let total_claim = count
        .checked_mul(std::mem::size_of::<u32>())
        .and_then(|claim| reader.claimed().checked_add(claim));
    if total_claim.is_none_or(|total| total > wireframe::codec::MAX_FRAME_LENGTH) {
        return Err(DecodeError::Other("stats count exceeds the decoder budget"));
    }
    let available = reader.remaining().len();
    if count > available {
        return Err(DecodeError::UnexpectedEnd {
            additional: count.saturating_sub(available),
        });
    }
    Ok(count)
}

/// Cursor over the encoded frame prefix, tracking bytes consumed.
struct Reader<'a> {
    /// Encoded frame bytes supplied by the peer.
    bytes: &'a [u8],
    /// Offset of the next unread byte.
    offset: usize,
    /// Running total of bytes the bounded decoder would claim.
    claimed: usize,
}

impl<'a> Reader<'a> {
    /// Start reading at the beginning of `bytes`.
    const fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            offset: 0,
            claimed: 0,
        }
    }

    /// Number of bytes consumed so far.
    const fn offset(&self) -> usize { self.offset }

    /// Bytes the bounded decoder would have claimed so far.
    const fn claimed(&self) -> usize { self.claimed }

    /// Bytes that have not been consumed yet.
    fn remaining(&self) -> &'a [u8] { self.bytes.get(self.offset..).unwrap_or_default() }

    /// Decode one varint `u64` and advance past it.
    ///
    /// bincode claims a fixed eight bytes for a `u64`, regardless of the varint
    /// width on the wire.
    fn read_u64(&mut self) -> Result<u64, DecodeError> {
        let (value, consumed) =
            bincode::decode_from_slice::<u64, _>(self.remaining(), config::standard())?;
        self.advance(consumed)?;
        self.claim(std::mem::size_of::<u64>())?;
        Ok(value)
    }

    /// Decode one varint `u32` and advance past it.
    ///
    /// bincode claims a fixed four bytes for a `u32`, regardless of the varint
    /// width on the wire.
    fn read_u32(&mut self) -> Result<u32, DecodeError> {
        let (value, consumed) =
            bincode::decode_from_slice::<u32, _>(self.remaining(), config::standard())?;
        self.advance(consumed)?;
        self.claim(std::mem::size_of::<u32>())?;
        Ok(value)
    }

    /// Decode one `Stats` element.
    ///
    /// The vector loop unclaims each element's in-memory size before decoding
    /// it, so an element's own claim nets to zero.
    fn read_element(&mut self) -> Result<u32, DecodeError> {
        let (value, consumed) =
            bincode::decode_from_slice::<u32, _>(self.remaining(), config::standard())?;
        self.advance(consumed)?;
        Ok(value)
    }

    /// Read a length-prefixed UTF-8 string and advance past it.
    fn read_string(&mut self) -> Result<(), DecodeError> {
        let length = self.read_u64()?;
        self.read_str(length)
    }

    /// Validate and skip `declared_length` bytes of UTF-8.
    fn read_str(&mut self, declared_length: u64) -> Result<(), DecodeError> {
        let length = usize::try_from(declared_length)
            .map_err(|_| DecodeError::OutsideUsizeRange(declared_length))?;
        let start = self.offset;
        let end = start
            .checked_add(length)
            .ok_or(DecodeError::UnexpectedEnd { additional: length })?;
        let value = self
            .bytes
            .get(start..end)
            .ok_or_else(|| DecodeError::UnexpectedEnd {
                additional: length.saturating_sub(self.remaining().len()),
            })?;
        std::str::from_utf8(value).map_err(|inner| DecodeError::Utf8 { inner })?;
        self.claim(length)?;
        self.offset = end;
        Ok(())
    }

    /// Add `bytes` to the decoder claim total, enforcing the fixed budget.
    fn claim(&mut self, bytes: usize) -> Result<(), DecodeError> {
        self.claimed = self
            .claimed
            .checked_add(bytes)
            .ok_or(DecodeError::Other("decoder claim overflow"))?;
        if self.claimed > wireframe::codec::MAX_FRAME_LENGTH {
            return Err(DecodeError::Other("decoder claim exceeds the budget"));
        }
        Ok(())
    }

    /// Release `bytes` from the decoder claim total.
    ///
    /// bincode unclaims each map entry before decoding it, so the map's
    /// outstanding entry claims must be released in the same order.
    const fn unclaim(&mut self, bytes: usize) { self.claimed = self.claimed.saturating_sub(bytes); }

    /// Move the cursor forward by `consumed` bytes.
    fn advance(&mut self, consumed: usize) -> Result<(), DecodeError> {
        self.offset = self
            .offset
            .checked_add(consumed)
            .ok_or(DecodeError::Other("frame offset overflow"))?;
        Ok(())
    }
}
