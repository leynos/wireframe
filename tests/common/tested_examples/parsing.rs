//! Fence and marker mechanics for the shared documentation example loader.
//!
//! The parent module decides which fences are examples and in what order; this
//! module answers the narrower questions about a single line: does it open or
//! close a fence, what info string does it carry, where does its body end, and
//! what identifier does a marker comment name. Keeping those rules here leaves
//! the parent free to walk the document and keeps both files within the
//! repository's module size limit.

use std::collections::HashSet;

#[path = "container.rs"]
pub(crate) mod container;

pub(super) use container::{
    container_diagnostic,
    interrupts_paragraph,
    is_hidden_fence,
    is_marker_like,
    reject_list_container_example,
};
pub(crate) use container::{
    dedents_below,
    enclosing_column,
    next_paragraph_state,
    track_list_items,
};

use super::{
    parse_open_example,
    types::{OpenExample, ParsedDocument, PublishedDocument},
    validate_marker_line,
};

/// One line of published Markdown, as the parser sees it.
///
/// The parser's unit is a source line rather than a bare string, so wrapping it
/// gives the line-oriented helpers a type instead of an unstructured `&str`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SourceLine<'a> {
    text: &'a str,
}

impl<'a> SourceLine<'a> {
    /// Wrap `text` as one line of published Markdown.
    pub(crate) fn new(text: &'a str) -> Self { Self { text } }

    pub(crate) fn text(&self) -> &'a str { self.text }
}

/// A fence marker and the number of characters it repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fence {
    /// The fence character, either a backtick or a tilde.
    pub(super) marker: char,
    /// How many marker characters the fence repeats.
    pub(super) length: usize,
}

/// Return how many spaces `text` carries before its first other character.
fn leading_spaces(text: &str) -> usize {
    text.chars()
        .take_while(|character| *character == ' ')
        .count()
}

/// Return the fence when `line` opens one.
///
/// Markdown lets a fence be indented by up to three spaces while still opening
/// a block and requires at least three marker characters. Backtick fences also
/// forbid backticks in the info string. For example, `   ~~~rust` opens a
/// three-tilde fence.
pub(crate) fn opening_fence(line: SourceLine<'_>) -> Option<Fence> {
    let text = line.text();
    let indentation = leading_spaces(text);
    if indentation > 3 {
        return None;
    }
    let remainder = text.get(indentation..)?;
    let marker = remainder.chars().next()?;
    if !matches!(marker, '`' | '~') {
        return None;
    }
    let length = remainder
        .chars()
        .take_while(|character| *character == marker)
        .count();
    let info = remainder.get(length..)?;
    (length >= 3 && (marker != '`' || !info.contains('`'))).then_some(Fence { marker, length })
}

/// Report whether the line at `index` closes `active`, or fails on its boundary.
///
/// A closing fence ends the example. A line that dedents below the enclosing
/// list item's content column ends the item, and therefore the block, without a
/// closing fence; that is an error rather than a silent success, so a contained
/// example cannot absorb later content. Keeping this branch out of the walk
/// also keeps the walk free of nested conditionals.
pub(super) fn advance_open_example(
    document: &PublishedDocument<'_>,
    active: &OpenExample,
    index: usize,
) -> Result<bool, String> {
    let Some(line) = document.line(index) else {
        return Ok(false);
    };
    let is_boundary = active
        .list_column
        .is_some_and(|column| dedents_below(SourceLine::new(line), column));
    if is_boundary {
        return Err(format!(
            "{}:{}: tested example `{}` has an unterminated fence",
            document.path(),
            active.start_line,
            active.id
        ));
    }
    Ok(is_closing_fence(SourceLine::new(line), active.fence))
}

/// Reject a hidden example and record the one a top-level line opens.
///
/// Grouping the checks leaves the walk with one fallible call per line.
pub(super) fn scan_top_level_line(
    document: &PublishedDocument<'_>,
    index: usize,
    known: &HashSet<String>,
    parsed: &mut ParsedDocument,
) -> Result<Option<OpenExample>, String> {
    reject_block_quote_example(document, index)?;
    reject_list_container_example(document, index)?;
    validate_marker_line(document, index)?;
    parse_open_example(document, index, known, parsed)
}

/// Return whether `line` closes `fence`.
///
/// A closing fence repeats at least as many marker characters as the opener and
/// carries no info string. For example, `~~~~` closes `~~~rust`, while a second
/// `~~~rust` in the body leaves the fence open.
pub(crate) fn is_closing_fence(line: SourceLine<'_>, fence: Fence) -> bool {
    let text = line.text();
    let indentation = leading_spaces(text);
    if indentation > 3 {
        return false;
    }
    let Some(remainder) = text.get(indentation..) else {
        return false;
    };
    let length = remainder
        .chars()
        .take_while(|character| *character == fence.marker)
        .count();
    remainder
        .get(length..)
        .is_some_and(|suffix| length >= fence.length && suffix.trim().is_empty())
}

/// Return the info string that follows the fence marker on `line`.
pub(super) fn fence_info(line: SourceLine<'_>, fence: Fence) -> &str {
    let text = line.text();
    let indentation = leading_spaces(text);
    let Some(remainder) = text.get(indentation..) else {
        return "";
    };
    let info_start = remainder
        .chars()
        .take_while(|character| *character == fence.marker)
        .count();
    remainder.get(info_start..).unwrap_or_default().trim()
}

/// Return the text between the opening fence and `closing_line`.
///
/// The body keeps a trailing newline when it has any lines at all, so the value
/// matches the bytes a reader sees between the fences.
pub(super) fn fence_source(
    document: &PublishedDocument<'_>,
    start_line: usize,
    closing_line: usize,
) -> Option<String> {
    let mut source = document.lines().get(start_line..closing_line)?.join("\n");
    source.push_str(if start_line < closing_line { "\n" } else { "" });
    Some(source)
}

/// Return the content of `line` once its block-quote markers are removed.
///
/// CommonMark allows a block quote to contain fenced code, but the loader only
/// scans top-level blocks. Reporting the container here lets the parent reject
/// such a fence with a remedy instead of skipping it without comment.
pub(super) fn block_quote_content(line: SourceLine<'_>) -> Option<&str> {
    let text = line.text();
    let indentation = leading_spaces(text);
    if indentation > 3 {
        return None;
    }
    let remainder = text.get(indentation..)?.strip_prefix('>')?;
    let mut content = remainder.strip_prefix(' ').unwrap_or(remainder);
    while let Some(nested) = nested_quote_content(content) {
        content = nested;
    }
    Some(content)
}

/// Return the content after a nested quote marker, when one follows `text`.
///
/// CommonMark allows up to three spaces before a block-quote marker, so those
/// spaces belong to the container rather than to the quoted text. Four or more
/// spaces mean the remainder is an indented code block inside the quote, whose
/// indentation the caller must still see.
fn nested_quote_content(text: &str) -> Option<&str> {
    let spaces = leading_spaces(text);
    if spaces > 3 {
        return None;
    }
    let remainder = text.get(spaces..)?.strip_prefix('>')?;
    Some(remainder.strip_prefix(' ').unwrap_or(remainder))
}

/// Reject an example that a block quote would hide from the document walk.
///
/// The walk only understands top-level blocks, so a fence or marker inside a
/// block quote would be skipped and never validated. Failing loudly keeps the
/// inventory complete and tells the author how to recover.
pub(super) fn reject_block_quote_example(
    document: &PublishedDocument<'_>,
    index: usize,
) -> Result<(), String> {
    let Some(content) = document
        .line(index)
        .map(SourceLine::new)
        .and_then(block_quote_content)
    else {
        return Ok(());
    };
    if !is_marker_like(SourceLine::new(content))
        && opening_fence(SourceLine::new(content)).is_none()
    {
        return Ok(());
    }
    Err(format!(
        concat!(
            "{}:{}: tested examples inside a block quote are not scanned; ",
            "move the fence out of the quote"
        ),
        document.path(),
        index + 1
    ))
}

/// Remove one block-quote marker and its single optional following space.
///
/// Further spaces stay in the returned content so the caller measures them as
/// quoted indentation rather than as part of the marker.
pub(crate) fn quote_content(text: &str) -> Option<&str> {
    let remainder = text.strip_prefix('>')?;
    Some(remainder.strip_prefix(' ').unwrap_or(remainder))
}

/// Return the identifier from a `<!-- tested-example: id -->` comment.
///
/// The surrounding spacing is part of the grammar: a marker with extra spaces or
/// missing delimiters is reported rather than silently accepted.
pub(super) fn parse_marker(line: SourceLine<'_>) -> Option<String> {
    let comment = line.text().trim();
    let body = comment
        .strip_prefix("<!-- tested-example: ")?
        .strip_suffix(" -->")?;
    (!body.is_empty()).then(|| body.to_owned())
}

/// Return whether `identifier` follows the marker grammar.
///
/// Identifiers appear in test names and diagnostics, so they are restricted to
/// lower-case ASCII letters, digits, `-` and `_`, and must not start with `-`
/// or `_`.
pub(super) fn valid_identifier(identifier: &str) -> bool {
    identifier.chars().all(|character| {
        character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || character == '-'
            || character == '_'
    }) && identifier
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
}
