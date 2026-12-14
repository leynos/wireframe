//! Parsing of the acceptance-threshold prose.
//!
//! Kept apart from the register checker so both files stay within the
//! repository's 400-line limit. The prose is the source of truth: the
//! identifier set it states must equal the register's, so this module reads
//! identifiers and headings and nothing else.

use super::{Heading, Identifier, ThresholdError};
use crate::doc_register::Doc;

/// Heading that opens the acceptance-threshold prose.
pub(crate) const THRESHOLDS_HEADING: Heading = Heading::constant("## Acceptance thresholds");

/// Heading that closes the acceptance-threshold prose.
pub(crate) const SECTION_END: Heading = Heading::constant("## Justified exceptions");

/// Returns the sorted, duplicate-free threshold identifiers in the prose.
///
/// # Errors
///
/// Returns [`ThresholdError`] when the threshold section is absent, states no
/// threshold, or states one threshold twice.
pub(crate) fn prose_threshold_ids(document: Doc<'_>) -> Result<Vec<Identifier>, ThresholdError> {
    let body = section_body(document, THRESHOLDS_HEADING, SECTION_END)?;
    let mut ids: Vec<Identifier> = body.lines().filter_map(threshold_id).collect();
    if ids.is_empty() {
        return Err(ThresholdError::NoProseThresholds);
    }
    ids.sort();
    if let Some(duplicate) = ids.windows(2).find_map(|pair| {
        let (first, second) = (pair.first()?, pair.get(1)?);
        (first == second).then(|| first.clone())
    }) {
        return Err(ThresholdError::DuplicateProseThreshold {
            identifier: duplicate.0,
        });
    }
    Ok(ids)
}

/// Reports whether `document` has a heading with exactly `heading` as its text.
pub(crate) fn has_heading(document: Doc<'_>, heading: &Heading) -> bool {
    document
        .text()
        .lines()
        .filter_map(heading_text)
        .any(|text| heading.matches(text))
}

/// Returns the text between two headings.
fn section_body(document: Doc<'_>, start: Heading, end: Heading) -> Result<&str, ThresholdError> {
    let Some((_, after_start)) = document.text().split_once(start.as_str()) else {
        return Err(ThresholdError::MissingSection {
            heading: start.into_string(),
        });
    };
    let Some((body, _)) = after_start.split_once(end.as_str()) else {
        return Err(ThresholdError::MissingSection {
            heading: end.into_string(),
        });
    };
    Ok(body)
}

/// Reads a `T<digits>.` identifier from the start of a paragraph.
fn threshold_id(line: &str) -> Option<Identifier> {
    let rest = line.strip_prefix('T')?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let after = rest.strip_prefix(digits.as_str())?;
    after
        .starts_with('.')
        .then(|| Identifier(format!("T{digits}")))
}

/// Returns a heading line's text without its leading hashes.
fn heading_text(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('#')?;
    Some(rest.trim_start_matches('#').trim())
}
