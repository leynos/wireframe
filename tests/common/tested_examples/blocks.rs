//! Paragraph and block boundaries for list-item tracking.
//!
//! CommonMark ends a list item at a blank line, a new block, or a dedent that
//! follows one, but keeps ordinary text as a lazy paragraph continuation. These
//! predicates answer that narrow question for the loader's line walk.

use super::{
    ListItem,
    SourceLine,
    indentation_width,
    is_thematic_break,
    list_marker_length,
    may_start_item,
    opening_list_item,
};

/// Return whether `line` opens a list that can interrupt an open paragraph.
///
/// A non-empty bullet or a non-empty ordered list at 1 may; an empty item may not.
pub(crate) fn interrupts_paragraph(line: SourceLine<'_>) -> bool {
    if is_thematic_break(line.text()) {
        return false;
    }
    let indentation = indentation_width(line);
    let Some(marker) = line.text().get(indentation..) else {
        return false;
    };
    let Some(length) = list_marker_length(marker) else {
        return false;
    };
    let digits = length.saturating_sub(1);
    let content = marker.get(length..).unwrap_or_default();
    if content.trim().is_empty() {
        return false;
    }
    let first = marker.chars().next().unwrap_or(' ');
    if matches!(first, '-' | '+' | '*') {
        return true;
    }
    let number = marker.get(..digits).unwrap_or_default();
    let delimiter = marker.get(digits..length).unwrap_or_default();
    number == "1" && matches!(delimiter, "." | ")")
}

/// Return whether `line` starts a block that ends a lazy paragraph continuation.
///
/// Only a heading, fence, quote or break ends the item. Raw HTML is excluded:
/// treating it as a boundary lets an autolink drop the item and hide a fence.
pub(crate) fn starts_block(line: SourceLine<'_>) -> bool {
    let text = line.text().trim_start();
    is_atx_heading(text)
        || text.starts_with("```")
        || text.starts_with("~~~")
        || text.starts_with('>')
        || is_thematic_break(text)
}

/// Return whether `text` is a Setext heading underline.
///
/// A run of `=` under a paragraph turns it into a heading, so the paragraph is
/// no longer open. A `-` underline is already a thematic break.
fn is_setext_underline(text: &str) -> bool {
    let trimmed = text.trim_end();
    !trimmed.is_empty() && trimmed.chars().all(|character| character == '=')
}

/// Return whether `text` is an ATX heading.
///
/// A heading is one to six `#` characters followed by whitespace or the end of
/// the line, so `#tag` is ordinary paragraph text and stays a lazy
/// continuation of an open item.
fn is_atx_heading(text: &str) -> bool {
    let hashes = text
        .chars()
        .take_while(|character| *character == '#')
        .count();
    (1..=6).contains(&hashes)
        && text
            .chars()
            .nth(hashes)
            .is_none_or(|character| matches!(character, ' ' | '\t'))
}

/// Return the paragraph state that follows `line`.
///
/// A blank line or a block start ends the paragraph. A list marker ends it
/// only when the marker actually starts an item; one that cannot interrupt the
/// paragraph is ordinary text and keeps it open.
pub(crate) fn next_paragraph_state(
    line: SourceLine<'_>,
    paragraph_open: bool,
    items: &[ListItem],
) -> bool {
    if line.text().trim().is_empty() {
        return false;
    }
    // A Setext underline turns an open paragraph into a heading, so the
    // paragraph is no longer open. Without an open paragraph the same run of
    // `=` is ordinary text.
    if paragraph_open && is_setext_underline(line.text().trim_start()) {
        return false;
    }
    if starts_block(line) {
        return false;
    }
    match opening_list_item(line) {
        Some(_) => !may_start_item(items, line, paragraph_open),
        None => true,
    }
}
