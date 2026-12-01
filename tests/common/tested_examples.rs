//! Shared parser for marked examples in published user-facing documents.
//!
//! The parser walks a document once, pairing every `tested-example` marker with
//! the fence that follows it. Parsing is a query: it reports the identifiers a
//! document claims instead of writing them into caller-owned state, so a
//! document that fails validation cannot leave a partial claim behind.

use std::collections::HashSet;

#[path = "tested_examples/parsing.rs"]
mod parsing;

#[cfg(test)]
#[path = "tested_examples/tests.rs"]
mod tests;

#[path = "tested_examples/types.rs"]
pub(crate) mod types;

use parsing::{
    Fence,
    SourceLine,
    advance_open_example,
    container_diagnostic,
    dedents_below,
    fence_info,
    fence_source,
    is_hidden_fence,
    is_marker_like,
    opening_fence,
    opening_list_column,
    parse_marker,
    scan_top_level_line,
    valid_identifier,
};
use types::OpenExample;
pub use types::{ParsedDocument, PublishedDocument};

const USER_DOCUMENTS: &[(&str, &str)] = &[
    ("docs/api.md", include_str!("../../docs/api.md")),
    (
        "docs/developers-guide.md",
        include_str!("../../docs/developers-guide.md"),
    ),
    (
        "docs/users-guide.md",
        include_str!("../../docs/users-guide.md"),
    ),
    (
        "docs/v0-1-0-to-v0-2-0-migration-guide.md",
        include_str!("../../docs/v0-1-0-to-v0-2-0-migration-guide.md"),
    ),
    (
        "docs/v0-2-0-to-v0-3-0-migration-guide.md",
        include_str!("../../docs/v0-2-0-to-v0-3-0-migration-guide.md"),
    ),
    (
        "docs/v0-3-0-to-v0-4-0-migration-guide.md",
        include_str!("../../docs/v0-3-0-to-v0-4-0-migration-guide.md"),
    ),
    (
        "docs/rstest-bdd-v0-6-0-migration-guide.md",
        include_str!("../../docs/rstest-bdd-v0-6-0-migration-guide.md"),
    ),
    (
        "docs/hardening-wireframe-a-guide-to-production-resilience.md",
        include_str!("../../docs/hardening-wireframe-a-guide-to-production-resilience.md"),
    ),
    (
        "docs/wireframe-testing-crate.md",
        include_str!("../../docs/wireframe-testing-crate.md"),
    ),
    (
        "docs/rstest-bdd-users-guide.md",
        include_str!("../../docs/rstest-bdd-users-guide.md"),
    ),
    (
        "docs/wireframe-rstest-bdd-users-guide.md",
        include_str!("../../docs/wireframe-rstest-bdd-users-guide.md"),
    ),
    (
        "docs/whitaker-users-guide.md",
        include_str!("../../docs/whitaker-users-guide.md"),
    ),
    (
        "docs/server/configuration.md",
        include_str!("../../docs/server/configuration.md"),
    ),
    (
        "docs/mocking-network-outages-in-rust.md",
        include_str!("../../docs/mocking-network-outages-in-rust.md"),
    ),
    (
        "docs/rust-testing-with-rstest-fixtures.md",
        include_str!("../../docs/rust-testing-with-rstest-fixtures.md"),
    ),
    (
        "docs/behavioural-testing-in-rust-with-cucumber.md",
        include_str!("../../docs/behavioural-testing-in-rust-with-cucumber.md"),
    ),
    (
        "docs/rust-doctest-dry-guide.md",
        include_str!("../../docs/rust-doctest-dry-guide.md"),
    ),
    (
        "examples/async_stream.md",
        include_str!("../../examples/async_stream.md"),
    ),
    (
        "examples/multi_packet.md",
        include_str!("../../examples/multi_packet.md"),
    ),
    (
        "examples/ping_pong.md",
        include_str!("../../examples/ping_pong.md"),
    ),
];

/// A fenced example extracted from the exact published Markdown source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestedExample {
    /// Stable identifier written in the marker comment.
    pub id: String,
    /// Repository-relative path of the Markdown source.
    pub document: String,
    /// Language identifier attached to the Markdown fence.
    pub language: String,
    /// Exact text between the opening and closing fences.
    pub source: String,
    /// One-based line containing the opening fence.
    pub start_line: usize,
}

/// Repository-relative paths of every document the shared loader scans.
#[cfg(test)]
pub(crate) fn document_paths() -> impl Iterator<Item = &'static str> {
    USER_DOCUMENTS.iter().map(|(path, _)| *path)
}

/// Repository-relative paths named by the Rustdoc module list.
///
/// The list lives in `src/tested_documentation.rs` as `include_str!`
/// attributes, so reading it at compile time keeps the two inventories
/// comparable without a second hand-maintained copy.
#[cfg(test)]
fn rustdoc_document_paths() -> impl Iterator<Item = &'static str> {
    include_str!("../../src/tested_documentation.rs")
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("#[doc = include_str!(\"../")?
                .strip_suffix("\")]")
        })
}

/// Load examples from an explicit document list, sharing identifiers.
///
/// This is the merge boundary: a document's identifiers enter the shared set
/// only after it parses cleanly, so a later duplicate is rejected without
/// corrupting the claims made by earlier documents.
pub fn load_documents(documents: &[(&str, &str)]) -> Result<Vec<TestedExample>, String> {
    let mut identifiers = HashSet::new();
    let mut examples = Vec::new();
    for (path, text) in documents {
        let parsed = parse_document(&PublishedDocument::new(path, text), &identifiers)?;
        identifiers.extend(parsed.identifiers.into_iter().map(|(id, _)| id));
        examples.extend(parsed.examples);
    }
    Ok(examples)
}

/// Load every marked example from the published user-facing document set.
pub fn load_published_examples() -> Result<Vec<TestedExample>, String> {
    load_documents(USER_DOCUMENTS)
}

/// Parse one document without mutating caller-owned state.
///
/// `known` carries the identifiers claimed by earlier documents so a duplicate
/// is rejected here; the returned identifiers are left for the caller to merge
/// after a successful parse.
pub fn parse_document(
    document: &PublishedDocument<'_>,
    known: &HashSet<String>,
) -> Result<ParsedDocument, String> {
    let mut parsed = ParsedDocument::default();
    let mut open: Option<OpenExample> = None;
    let mut list_columns: Vec<usize> = Vec::new();

    for index in 0..document.line_count() {
        if let Some(active) = open.take() {
            if advance_open_example(document, &active, index)? {
                parsed
                    .examples
                    .push(finish_example(document, &active, index)?);
            } else {
                open = Some(active);
            }
            continue;
        }

        let Some(line) = document.line(index) else {
            continue;
        };
        track_list_columns(&mut list_columns, SourceLine::new(line));
        open = scan_top_level_line(document, index, known, &mut parsed)?;
        if let Some(active) = open.as_mut() {
            let fence_line = SourceLine::new(line);
            active.list_column = list_columns
                .last()
                .copied()
                .filter(|column| !dedents_below(fence_line, *column));
        }
    }

    if let Some(active) = open {
        return Err(unterminated_error(document, &active));
    }

    Ok(parsed)
}

/// Carry the open list items' content columns across a top-level line.
///
/// A list marker pushes its item, replacing any open item indented at least as
/// far; a later non-blank line that dedents below the innermost item pops that
/// item and every item it contained. A fence directly below the innermost item
/// therefore inherits its column and cannot outlive it.
fn track_list_columns(columns: &mut Vec<usize>, line: SourceLine<'_>) {
    if let Some(column) = opening_list_column(line) {
        while columns.last().is_some_and(|open| *open >= column) {
            columns.pop();
        }
        columns.push(column);
        return;
    }
    while columns
        .last()
        .is_some_and(|open| dedents_below(line, *open))
    {
        columns.pop();
    }
}

/// Build the diagnostic for an example whose fence never closed.
fn unterminated_error(document: &PublishedDocument<'_>, active: &OpenExample) -> String {
    format!(
        "{}:{}: tested example `{}` has an unterminated fence",
        document.path(),
        active.start_line,
        active.id
    )
}

/// Reject a marker comment that is malformed or not attached to a fence.
///
/// A marker is only meaningful when the very next line opens a fence; reporting
/// the mismatch here points the author at the marker rather than at a later
/// "missing its marker" error on the fence itself.
fn validate_marker_line(document: &PublishedDocument<'_>, index: usize) -> Result<(), String> {
    let Some(line) = document.line(index) else {
        return Ok(());
    };
    if !is_marker_like(SourceLine::new(line)) {
        return Ok(());
    }
    let path = document.path();
    let line_number = index + 1;
    parse_marker(SourceLine::new(line))
        .ok_or_else(|| format!("{path}:{line_number}: malformed tested-example marker"))?;
    let next_line = document
        .line(index + 1)
        .ok_or_else(|| format!("{path}:{line_number}: tested-example marker has no fence"))?;
    if opening_fence(SourceLine::new(next_line)).is_none() {
        // Only a hidden fence takes the container remedy here; a hidden marker
        // keeps its own adjacency diagnostic.
        if is_hidden_fence(document, index + 1) {
            return Err(container_diagnostic(document.path(), index + 2));
        }
        return Err(format!(
            "{path}:{line_number}: tested-example marker must immediately precede a fence"
        ));
    }
    Ok(())
}

/// Record the example that `index` opens, or return `None` for other lines.
///
/// The identifier is validated before it is recorded, so a rejected example
/// never appears in the returned claims.
fn parse_open_example(
    document: &PublishedDocument<'_>,
    index: usize,
    known: &HashSet<String>,
    parsed: &mut ParsedDocument,
) -> Result<Option<OpenExample>, String> {
    let Some(line) = document.line(index) else {
        return Ok(None);
    };
    let Some(fence) = opening_fence(SourceLine::new(line)) else {
        return Ok(None);
    };
    let line_number = index + 1;
    let id = example_identifier(document, index, known, &parsed.identifiers)?;
    let language = example_language(SourceLine::new(line), fence, document.path(), line_number)?;
    // The zero-based fence index equals the one-based number of the marker
    // line immediately above it, so `index` is stored unchanged.
    parsed.identifiers.push((id.clone(), index));
    Ok(Some(OpenExample {
        fence,
        id,
        language,
        start_line: line_number,
        list_column: opening_list_column(SourceLine::new(line)),
    }))
}

/// Return the identifier that the marker above the fence at `index` names.
///
/// The marker, its grammar, and the uniqueness of the identifier are separate
/// concerns from the fence itself, so a rejected example reports the marker
/// line rather than the fence that follows it.
fn example_identifier(
    document: &PublishedDocument<'_>,
    index: usize,
    known: &HashSet<String>,
    claimed: &[(String, usize)],
) -> Result<String, String> {
    let path = document.path();
    let line_number = index + 1;
    let id = index
        .checked_sub(1)
        .and_then(|previous| document.line(previous))
        .map(SourceLine::new)
        .and_then(parse_marker)
        .ok_or_else(|| format!("{path}:{line_number}: fenced example is missing its marker"))?;
    if !valid_identifier(&id) {
        return Err(format!(
            "{path}:{line_number}: tested-example identifier `{id}` is invalid"
        ));
    }
    if known.contains(&id) || claimed.iter().any(|(seen, _)| *seen == id) {
        return Err(format!(
            "{path}:{line_number}: duplicate tested-example identifier `{id}`"
        ));
    }
    Ok(id)
}

/// Return the language named by the first token of the fence's info string.
///
/// A fence whose only info is a Rustdoc attribute names no language, so those
/// tokens are rejected here instead of being recorded as a language.
fn example_language(
    line: SourceLine<'_>,
    fence: Fence,
    path: &str,
    line_number: usize,
) -> Result<String, String> {
    let language = fence_info(line, fence)
        .split(|character: char| character.is_whitespace() || character == ',')
        .next()
        .unwrap_or_default();
    if language.is_empty()
        || matches!(
            language,
            "no_run" | "ignore" | "compile_fail" | "should_panic"
        )
    {
        return Err(format!(
            "{path}:{line_number}: fenced example has no language identifier"
        ));
    }
    Ok(language.to_owned())
}

/// Build the example whose closing fence is on `closing_line`.
fn finish_example(
    document: &PublishedDocument<'_>,
    active: &OpenExample,
    closing_line: usize,
) -> Result<TestedExample, String> {
    let Some(source) = fence_source(document, active.start_line, closing_line) else {
        return Err(format!(
            "{}:{}: invalid tested-example fence boundaries",
            document.path(),
            active.start_line
        ));
    };
    Ok(TestedExample {
        id: active.id.clone(),
        document: document.path().to_owned(),
        language: active.language.clone(),
        source,
        start_line: active.start_line,
    })
}
