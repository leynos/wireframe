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
    admit_words(input, budget)?;
    let ((tail, offset), decoded) =
        Words::from_bytes((input, 0)).map_err(|_| ReadFailure::Incomplete)?;
    if !tail.is_empty() || offset != 0 {
        return Err(ReadFailure::Layout);
    }
    if decoded.words.len() != usize::from(decoded.count) {
        return Err(ReadFailure::Layout);
    }
    Ok(decoded.words)
}

fn admit_words(input: &[u8], budget: Option<usize>) -> Result<(), ReadFailure> {
    let [hi, lo, rest @ ..] = input else {
        return Err(ReadFailure::Incomplete);
    };
    let count = usize::from(u16::from_be_bytes([*hi, *lo]));
    if count > budget.unwrap_or(256).min(256) {
        return Err(ReadFailure::Limit);
    }
    if budget.is_some() && rest.len() / 2 < count {
        return Err(ReadFailure::Incomplete);
    }
    Ok(())
}

#[test]
fn every_count_prefix_respects_the_probe_ceiling_before_decoding() {
    for count in 0..=u16::MAX {
        let prefix = count.to_be_bytes();
        let expected = match count {
            0 => Ok(Vec::new()),
            1..=256 => Err(ReadFailure::Incomplete),
            _ => Err(ReadFailure::Limit),
        };
        assert_eq!(
            read_words(&prefix, Some(usize::MAX)),
            expected,
            "count {count}"
        );
        if count > 0 {
            let below = usize::from(count - 1);
            assert_eq!(read_words(&prefix, Some(below)), Err(ReadFailure::Limit));
        }
    }
}
