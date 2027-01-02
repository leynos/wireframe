//! Borrow big-endian wire words without requiring aligned input or a decoded buffer.

/// A sequence of big-endian 16-bit words backed by the original bytes.
///
/// ```
/// use wireframe::layout::BigEndianWords;
///
/// let words = BigEndianWords::new(&[[0x12, 0x34]]);
/// assert!(words.values().eq([0x1234]));
/// ```
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BigEndianWords<'a>(&'a [[u8; 2]]);

impl<'a> BigEndianWords<'a> {
    /// Wrap complete pairs, for example `BigEndianWords::new(&[[0, 7]])`.
    #[must_use]
    pub const fn new(pairs: &'a [[u8; 2]]) -> Self { Self(pairs) }

    /// Iterate decoded values, as in `words.values().sum::<u16>()`.
    pub fn values(self) -> impl ExactSizeIterator<Item = u16> + 'a {
        self.0
            .iter()
            .map(|pair| bytes::Buf::get_u16(&mut pair.as_slice()))
    }

    /// Return the original wire bytes, for example `words.as_bytes().len()`.
    #[must_use]
    pub const fn as_bytes(self) -> &'a [u8] { self.0.as_flattened() }
}
