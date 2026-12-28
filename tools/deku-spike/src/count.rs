//! Contrast direct count expansion with admission before entering the derive.

use deku::prelude::{DekuContainerRead, DekuRead};

#[derive(DekuRead)]
#[deku(endian = "big")]
struct Words {
    count: u16,
    #[deku(count = "count")]
    words: Vec<u16>,
}

/// Distinguish refusal from short input without retrying a refused layout.
#[derive(Debug, PartialEq, Eq)]
pub enum ReadFailure {
    /// Count exceeds the local allocation budget.
    Limit,
    /// Input ends before the complete counted field.
    Incomplete,
    /// The complete input failed the backend consistency checks.
    Layout,
}

/// Decode a small test field. The unchecked control is restricted to 256
/// words even when called with a larger input.
///
/// ```
/// use layout_spike::{ReadFailure, read_words};
/// assert_eq!(read_words(&[0, 3], Some(2)), Err(ReadFailure::Limit));
/// ```
pub fn read_words(input: &[u8], budget: Option<usize>) -> Result<Vec<u16>, ReadFailure> {
    let [hi, lo, rest @ ..] = input else {
        return Err(ReadFailure::Incomplete);
    };
    let count = usize::from(u16::from_be_bytes([*hi, *lo]));
    if count > 256 || budget.is_some_and(|max| count > max) {
        return Err(ReadFailure::Limit);
    }
    if budget.is_some() && rest.len() / 2 < count {
        return Err(ReadFailure::Incomplete);
    }
    let ((tail, offset), decoded) =
        Words::from_bytes((input, 0)).map_err(|_| ReadFailure::Incomplete)?;
    if !tail.is_empty() || offset != 0 || decoded.words.len() != usize::from(decoded.count) {
        return Err(ReadFailure::Layout);
    }
    Ok(decoded.words)
}
