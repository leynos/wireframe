//! List-container detection for the shared documentation example loader.
//!
//! The parent module walks published Markdown as top-level lines, so a fence
//! reached through a list marker or an indentation run would otherwise be
//! skipped without comment. This module answers the narrower questions about a
//! prefix: whether it can hide an example, and where a list-contained example
//! ends. The second question keeps such an example from outliving its item and
//! swallowing the rest of the document.

use super::{
    super::types::{ListItem, PublishedDocument},
    SourceLine,
};

/// What remains of a line once its container prefixes are removed.
///
/// The loader walks top-level blocks only, so a fence reached through a list
/// marker or an indentation run would otherwise be skipped without comment.
#[derive(Debug, Clone, Copy)]
struct ContainerPrefix<'a> {
    /// Text after every quote marker, list marker and indentation run.
    content: &'a str,
    /// Whether a list marker or indentation run could hide an example.
    hides_example: bool,
}

/// Reject an example hidden behind a list marker or an indentation run.
///
/// A four-space indent is a list continuation only while an item is open, and
/// this prefix rule does not use the walk's item state to tell the two apart,
/// so it fails closed: any prefix that could be a container rejects example
/// syntax unless the indentation is small enough for a top-level fence. An
/// indented code block
/// whose first content looks like a fence or marker is therefore rejected too;
/// the diagnostic names the line and tells the author how to recover.
pub(crate) fn reject_list_container_example(
    document: &PublishedDocument<'_>,
    index: usize,
) -> Result<(), String> {
    let Some(line) = document.line(index) else {
        return Ok(());
    };
    let prefix = strip_container_prefix(SourceLine::new(line));
    if !prefix.hides_example {
        return Ok(());
    }
    if !is_marker_like(SourceLine::new(prefix.content))
        && super::opening_fence(SourceLine::new(prefix.content)).is_none()
    {
        return Ok(());
    }
    Err(container_diagnostic(document.path(), index + 1))
}

/// Return whether `index` holds a fence that a container prefix hides.
///
/// A marker that follows a valid marker keeps its own adjacency diagnostic, so
/// only a hidden fence takes the container remedy from the marker look-ahead.
pub(crate) fn is_hidden_fence(document: &PublishedDocument<'_>, index: usize) -> bool {
    let Some(line) = document.line(index) else {
        return false;
    };
    let prefix = strip_container_prefix(SourceLine::new(line));
    prefix.hides_example && super::opening_fence(SourceLine::new(prefix.content)).is_some()
}

/// Build the diagnostic for an example hidden inside a list container.
pub(crate) fn container_diagnostic(path: &str, line_number: usize) -> String {
    format!(
        concat!(
            "{}:{}: tested examples inside a list item or indented block are not ",
            "scanned; move the fence out of the list and indent it by at most ",
            "three spaces"
        ),
        path, line_number
    )
}

/// Return whether `line` begins with a tested-example marker comment.
pub(crate) fn is_marker_like(line: SourceLine<'_>) -> bool {
    line.text().trim_start().starts_with("<!-- tested-example")
}

/// Strip interleaved quote markers, list markers and indentation from `line`.
///
/// Containers nest in any order before a block, so each pass measures the
/// whitespace run, then removes one quote or list marker and repeats. The
/// optional space after a quote marker is not measured as content indentation.
fn strip_container_prefix(line: SourceLine<'_>) -> ContainerPrefix<'_> {
    let mut remainder = line.text();
    let mut hides_example = false;
    loop {
        let (unindented, is_indented) = strip_indentation(remainder);
        hides_example |= is_indented;
        remainder = unindented;
        if let Some(unquoted) = super::quote_content(remainder) {
            remainder = unquoted;
            continue;
        }
        if let Some(unlisted) = list_item_content(remainder) {
            hides_example = true;
            remainder = unlisted;
            continue;
        }
        return ContainerPrefix {
            content: remainder,
            hides_example,
        };
    }
}

/// Remove a leading whitespace run and report whether it can start code.
///
/// A tab or four spaces put the remaining content in an indented code block,
/// out of reach of the top-level walk, even when no list item is open.
fn strip_indentation(text: &str) -> (&str, bool) {
    let mut consumed = 0;
    let mut spaces = 0;
    let mut has_tab = false;
    for character in text.chars() {
        match character {
            ' ' => spaces += 1,
            '\t' => has_tab = true,
            _ => break,
        }
        consumed += character.len_utf8();
    }
    (
        text.get(consumed..).unwrap_or_default(),
        has_tab || spaces >= 4,
    )
}

/// Remove one list-item marker, leaving its required whitespace in place.
fn list_item_content(text: &str) -> Option<&str> { text.get(list_marker_length(text)?..) }

/// Return the byte length of a leading list-item marker.
///
/// CommonMark accepts `-`, `+` or `*`, or one to nine digits followed by `.`
/// or `)`, and requires a space, tab or end of line after the marker. That
/// terminator is what keeps `-->`, `---` and `***` from looking like list
/// markers.
fn list_marker_length(text: &str) -> Option<usize> {
    match text.chars().next()? {
        '-' | '+' | '*' => is_item_terminator(text.get(1..)?.chars().next()).then_some(1),
        '0'..='9' => {
            let digits = text.chars().take_while(char::is_ascii_digit).count();
            if digits > 9 {
                return None;
            }
            let delimiter = text.get(digits..)?.chars().next()?;
            if !matches!(delimiter, '.' | ')') {
                return None;
            }
            let follows = text.get(digits + 1..)?.chars().next();
            is_item_terminator(follows).then_some(digits + 1)
        }
        _ => None,
    }
}

/// Return whether `character` can terminate a list-item marker.
fn is_item_terminator(character: Option<char>) -> bool {
    matches!(character, None | Some(' ' | '\t'))
}

/// Return the list item that `line` opens.
///
/// CommonMark gives an item's content the column just past its marker's
/// padding, measured from the line carrying the marker; the marker column
/// fixes the item's nesting level. A continuation line returns `None`, and a
/// thematic break returns `None` because it outranks a marker.
pub(crate) fn opening_list_item(line: SourceLine<'_>) -> Option<ListItem> {
    if is_thematic_break(line.text()) {
        return None;
    }
    let marker_indent = indentation_width(line);
    let marker = line.text().get(marker_indent..)?;
    let length = list_marker_length(marker)?;
    let marker_end = marker_indent + length;
    Some(ListItem {
        marker_indent,
        content_column: padded_column(marker.get(length..)?, marker_end),
    })
}

/// Return the content column that follows a list marker.
///
/// The padding after the marker runs from one to four columns, with a tab
/// advancing to the next four-column tab stop from the marker's end. More than
/// four columns means the content is an indented code block inside the item,
/// whose content starts one column past the marker.
fn padded_column(remainder: &str, marker_end: usize) -> usize {
    if remainder.trim().is_empty() {
        return marker_end + 1;
    }
    let mut column = marker_end;
    for character in remainder.chars() {
        match character {
            ' ' => column += 1,
            // A tab advances to the next four-column stop; `& 3` is the
            // remainder modulo four, which the workspace forbids as `%`.
            '\t' => column += 4 - (column & 3),
            _ => break,
        }
    }
    if column - marker_end > 4 {
        marker_end + 1
    } else {
        column.max(marker_end + 1)
    }
}

/// Return the visual width of a leading space or tab run.
///
/// A tab advances to the next four-column tab stop, as CommonMark measures it,
/// rather than adding a flat four columns.
fn leading_padding(text: &str) -> usize {
    let mut width = 0;
    for character in text.chars() {
        match character {
            ' ' => width += 1,
            '\t' => width += 4 - (width & 3),
            _ => break,
        }
    }
    width
}

/// Return whether `text` is a thematic break.
///
/// A break is at least three `-`, `*` or `_` characters with only spaces or
/// tabs between them. CommonMark gives it precedence over a list marker, so
/// `- - -` starts a break rather than a nested item.
fn is_thematic_break(text: &str) -> bool {
    let mut symbol = None;
    let mut count = 0;
    for character in text.chars() {
        match character {
            ' ' | '\t' => {}
            '-' | '*' | '_' => {
                if symbol.is_some_and(|seen| seen != character) {
                    return false;
                }
                symbol = Some(character);
                count += 1;
            }
            _ => return false,
        }
    }
    count >= 3
}

/// Return the innermost open item column that still contains `line`.
///
/// A fence can dedent below an inner item while staying inside the item that
/// contains it, so the innermost column at or above the line's indentation is
/// the item the block belongs to. `None` means the line is outside every open
/// item.
pub(crate) fn enclosing_column(items: &[ListItem], line: SourceLine<'_>) -> Option<usize> {
    let indentation = indentation_width(line);
    items
        .iter()
        .rev()
        .map(|item| item.content_column)
        .find(|column| indentation >= *column)
}

/// Return whether `line` opens a list that can interrupt an open paragraph.
///
/// CommonMark lets a non-empty bullet list, or a non-empty ordered list
/// starting at 1, interrupt a paragraph; an empty item never does.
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
/// CommonMark keeps an unindented line in an open item as a lazy continuation
/// of its paragraph, including inline HTML and autolinks, so only a heading,
/// fence, quote or break ends the item. Raw HTML is deliberately excluded:
/// treating it as a boundary would let an autolink drop the item and hide a
/// later fence, while keeping the item errs toward rejecting a fence instead.
pub(crate) fn starts_block(line: SourceLine<'_>) -> bool {
    let text = line.text().trim_start();
    is_atx_heading(text)
        || text.starts_with("```")
        || text.starts_with("~~~")
        || text.starts_with('>')
        || is_thematic_break(text)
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

/// Return whether a non-blank `line` is indented less than `column` characters.
///
/// That dedent is the container boundary: CommonMark ends a list item at the
/// first later block not indented to the item's content column, and a fenced
/// block inside the item cannot outlive it. Blank lines carry no indentation of
/// their own, so they are never a boundary and a contained example keeps them.
pub(crate) fn dedents_below(line: SourceLine<'_>, column: usize) -> bool {
    !line.text().trim().is_empty() && indentation_width(line) < column
}

/// Return the leading whitespace width of `line`, counting a tab as four.
fn indentation_width(line: SourceLine<'_>) -> usize { leading_padding(line.text()) }

/// Carry the open list items across a top-level line.
///
/// A marker replaces every item nested at least as deeply, so a sibling list
/// starts fresh; a dedent ends items after a blank line or at a new block.
pub(crate) fn track_list_items(items: &mut Vec<ListItem>, line: SourceLine<'_>, after_blank: bool) {
    match opening_list_item(line) {
        Some(item) => open_item(items, item, line, after_blank),
        None => close_items(items, line, after_blank),
    }
}

/// Push a freshly opened item, replacing any sibling at least as deep.
///
/// A marker starts an item only after a blank line, inside an open list, or
/// when it is the non-empty ordered list that may interrupt a paragraph.
fn open_item(items: &mut Vec<ListItem>, item: ListItem, line: SourceLine<'_>, after_blank: bool) {
    if after_blank {
        push_item(items, item);
        return;
    }
    if !items.is_empty() {
        push_item(items, item);
        return;
    }
    if interrupts_paragraph(line) {
        push_item(items, item);
    }
}

/// Push `item`, popping siblings nested at least as deeply.
fn push_item(items: &mut Vec<ListItem>, item: ListItem) {
    while items
        .last()
        .is_some_and(|open| open.marker_indent >= item.marker_indent)
    {
        items.pop();
    }
    items.push(item);
}

/// Pop every item that the line dedents out of.
///
/// Only a blank line or a new block ends a lazy paragraph continuation.
fn close_items(items: &mut Vec<ListItem>, line: SourceLine<'_>, after_blank: bool) {
    if !after_blank && !starts_block(line) {
        return;
    }
    while items
        .last()
        .is_some_and(|open| dedents_below(line, open.content_column))
    {
        items.pop();
    }
}
