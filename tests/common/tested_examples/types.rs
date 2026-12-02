//! Document, example and claim types shared by the loader's modules.
//!
//! The parent module owns the published inventory and the document walk, while
//! the parser and container modules answer narrower questions about one line.
//! Holding their shared values here lets each module refer to one definition
//! without exceeding the repository's module size limit.

use super::{Fence, TestedExample};

/// A published Markdown document split into the lines scanned for examples.
///
/// Grouping the path with its lines keeps the parser helpers from threading a
/// bare path and a bare line slice through every call, and gives diagnostics a
/// single source for the document name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedDocument<'a> {
    path: &'a str,
    lines: Vec<&'a str>,
}

impl<'a> PublishedDocument<'a> {
    /// Split `text` into the lines scanned for tested examples.
    pub fn new(path: &'a str, text: &'a str) -> Self {
        Self {
            path,
            lines: text.lines().collect(),
        }
    }

    pub(crate) fn path(&self) -> &'a str { self.path }

    pub(crate) fn line(&self, index: usize) -> Option<&'a str> { self.lines.get(index).copied() }

    pub(crate) fn lines(&self) -> &[&'a str] { &self.lines }

    pub(crate) fn line_count(&self) -> usize { self.lines.len() }
}

/// A document's examples together with the identifiers it claimed.
///
/// Returning the claims instead of writing them into a caller-owned set keeps
/// parsing a query, so a rejected document leaves no partial identifier behind.
#[derive(Debug, Default)]
pub struct ParsedDocument {
    /// Examples in the order they appear in the document.
    pub examples: Vec<TestedExample>,
    /// Identifier and one-based marker line for each claimed example.
    pub identifiers: Vec<(String, usize)>,
}

/// An example whose opening fence has been read but not yet closed.
#[derive(Debug)]
pub(crate) struct OpenExample {
    /// The fence that opened the example, used to detect its close.
    pub(crate) fence: Fence,
    /// Stable identifier written in the preceding marker comment.
    pub(crate) id: String,
    /// Language named by the first token of the fence info string.
    pub(crate) language: String,
    /// One-based line containing the opening fence.
    pub(crate) start_line: usize,
    /// Content column of the enclosing list item, when the fence is inside one.
    ///
    /// A contained example ends at the first later block that dedents below
    /// this column, so it cannot swallow the rest of the document.
    pub(crate) list_column: Option<usize>,
}

/// One open list item, as the walk tracks it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ListItem {
    /// Column of the item's marker, which fixes its nesting level.
    pub(crate) marker_indent: usize,
    /// Column where the item's content starts.
    pub(crate) content_column: usize,
}
