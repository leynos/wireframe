//! Shared parser for the marker-delimited registers in the baselines document.
//!
//! The inversion register and the threshold register use the same Markdown
//! shape: a `-` item whose backticked spans name the entry and whose prose
//! follows the first em dash. Keeping one parser means a wrapped line, a
//! missing marker, or an empty block fails the same way in both registers,
//! instead of one register quietly dropping the entries the other cannot read.

use std::borrow::Cow;

/// Why a marker-delimited register could not be parsed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RegisterError {
    /// The register's start marker is absent.
    MissingStartMarker {
        /// The marker text that was not found.
        marker: String,
    },
    /// The register's end marker is absent after its start marker.
    MissingEndMarker {
        /// The marker text that was not found.
        marker: String,
    },
    /// The markers enclose no list items.
    EmptyRegister {
        /// The register name, used in the diagnostic.
        name: String,
    },
    /// A list item carries no backticked span.
    ItemWithoutSpans {
        /// The item text, used in the diagnostic.
        item: String,
    },
}

/// One parsed register item.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RegisterEntry {
    /// Backticked spans read from the entry, in order.
    pub(crate) spans: Vec<String>,
    /// Prose after the first em dash, trimmed.
    pub(crate) prose: String,
}

/// Parses one marker-delimited register.
///
/// The register is named without its marker punctuation, for example
/// `inversion-register`. Both registers are wrapped at 80 columns, so wrapped
/// continuation lines are joined before the spans are read.
///
/// # Errors
///
/// Returns [`RegisterError`] when a marker is missing, when the block lists no
/// items, or when an item carries no backticked span. Each case would otherwise
/// let a check pass while enforcing nothing.
pub(crate) fn register_entries(
    register: &str,
    name: &str,
) -> Result<Vec<RegisterEntry>, RegisterError> {
    let start = format!("<!-- {name}:start -->");
    let end = format!("<!-- {name}:end -->");
    let Some((_, after_start)) = register.split_once(&start) else {
        return Err(RegisterError::MissingStartMarker { marker: start });
    };
    let Some((body, _)) = after_start.split_once(&end) else {
        return Err(RegisterError::MissingEndMarker { marker: end });
    };

    let entries: Vec<RegisterEntry> = register_items(body)
        .into_iter()
        .map(parse_item)
        .collect::<Result<_, _>>()?;
    if entries.is_empty() {
        return Err(RegisterError::EmptyRegister {
            name: name.to_owned(),
        });
    }
    Ok(entries)
}

/// Joins each `- ` list item in `body` with its wrapped continuation lines.
fn register_items(body: &str) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for line in body.lines() {
        if let Some(item) = line.strip_prefix("- ") {
            items.push(item.to_owned());
        } else if line.starts_with("  ")
            && let Some(current) = items.last_mut()
        {
            current.push(' ');
            current.push_str(line.trim());
        }
    }
    items
}

/// Splits one item into its backticked spans and its prose.
///
/// Only spans before the first em dash are read. A backticked phrase in the
/// prose is commentary, not a second entry field, and reading it as one would
/// make a register entry depend on wording that is allowed to change.
fn parse_item(item: String) -> Result<RegisterEntry, RegisterError> {
    let (spans_text, prose) = match item.split_once('—') {
        Some((spans, prose)) => (spans, prose.trim().to_owned()),
        None => (item.as_str(), String::new()),
    };
    let spans: Vec<String> = spans_text
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    if spans.is_empty() {
        return Err(RegisterError::ItemWithoutSpans { item });
    }
    Ok(RegisterEntry { spans, prose })
}

/// A Markdown document a register is checked against.
///
/// The newtypes in this section keep the checkers' signatures describing their
/// domain rather than passing bare strings around, which is also what keeps
/// each module's string-argument ratio down.
#[derive(Clone, Copy)]
pub(crate) struct Doc<'a>(pub(crate) &'a str);

/// A repository-relative source path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceFile(pub(crate) String);

/// A named function a register entry expects to find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FunctionName(pub(crate) String);

/// One loaded source, paired with the path it registers under.
#[derive(Clone, Copy)]
pub(crate) struct LoadedSource<'a> {
    /// The repository-relative path.
    pub(crate) path: &'a str,
    /// The file's text.
    pub(crate) text: &'a str,
}

/// A Markdown heading's text, without its leading hashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Heading(pub(crate) Cow<'static, str>);

impl Heading {
    /// A heading written as a `const`, such as one of the document's sections.
    pub(crate) const fn constant(text: &'static str) -> Self { Self(Cow::Borrowed(text)) }

    /// Wraps a heading read from the document.
    pub(crate) const fn owned(text: String) -> Self { Self(Cow::Owned(text)) }

    /// Returns the heading's text.
    pub(crate) fn as_str(&self) -> &str { &self.0 }

    /// Returns the heading's text as an owned string, for an error payload.
    pub(crate) fn into_string(self) -> String { self.0.into_owned() }

    /// Reports whether `text` is this heading's text with its hashes removed.
    pub(crate) fn matches(&self, text: &str) -> bool {
        self.as_str().trim_start_matches('#').trim() == text
    }
}

/// A threshold identifier, such as `T4`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Identifier(pub(crate) String);

impl<'a> Doc<'a> {
    /// Returns the document's text.
    pub(crate) const fn text(self) -> &'a str { self.0 }
}

impl SourceFile {
    /// Returns the path as a string slice.
    pub(crate) fn as_str(&self) -> &str { &self.0 }
}

impl FunctionName {
    /// Wraps a name read from a register span.
    pub(crate) fn new(name: impl Into<String>) -> Self { Self(name.into()) }

    /// Returns the `fn name(` needle used to look the function up in a source.
    pub(crate) fn needle(&self) -> String { format!("fn {}(", self.0) }
}

impl<'a> LoadedSource<'a> {
    /// Builds one source pair.
    pub(crate) const fn new(path: &'a str, text: &'a str) -> Self { Self { path, text } }

    /// Reports whether this source is registered at `file`.
    pub(crate) fn is_at(&self, file: &SourceFile) -> bool { self.path == file.as_str() }

    /// Reports whether this source defines `function`.
    pub(crate) fn defines(&self, function: &FunctionName) -> bool {
        self.text.contains(&function.needle())
    }
}

#[cfg(test)]
mod tests {
    //! Parser tests over synthetic registers.

    use super::*;

    /// Wraps `body` in the markers for `name`.
    fn register(name: &str, body: &str) -> String {
        format!("<!-- {name}:start -->\n{body}\n<!-- {name}:end -->\n")
    }

    #[test]
    fn wrapped_items_are_joined_before_spans_are_read() {
        let document = register(
            "sample",
            "- `first` in\n  `some/file.rs` — flips when the item lands",
        );
        let entries = register_entries(&document, "sample").expect("the register parses");

        assert_eq!(entries.len(), 1, "the wrapped entry must become one item");
        assert_eq!(
            entries.first().map(|entry| entry.spans.clone()),
            Some(vec!["first".to_owned(), "some/file.rs".to_owned()]),
            "both spans must survive the join"
        );
    }

    #[test]
    fn spans_after_the_first_dash_are_prose_not_fields() {
        let document = register(
            "sample",
            "- `T1` `test` `some/file.rs` `present_test` — ignores `nonsense`",
        );
        let entries = register_entries(&document, "sample").expect("the register parses");
        let entry = entries.first().expect("the register lists one entry");

        assert_eq!(
            entry.spans,
            vec!["T1", "test", "some/file.rs", "present_test"],
            "backticked prose must not be read as a field"
        );
        assert_eq!(
            entry.prose, "ignores `nonsense`",
            "the prose must keep its text"
        );
    }

    #[test]
    fn item_order_is_preserved() {
        let document = register("sample", "- `second` x\n- `first` y");
        let entries = register_entries(&document, "sample").expect("the register parses");

        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.spans.first().map(String::as_str))
                .collect::<Vec<_>>(),
            vec![Some("second"), Some("first")],
            "the parser must not reorder entries"
        );
    }

    #[test]
    fn a_missing_marker_is_rejected() {
        let error = register_entries("- `first` — x", "sample")
            .expect_err("a register without markers must fail");
        assert_eq!(
            error,
            RegisterError::MissingStartMarker {
                marker: "<!-- sample:start -->".to_owned(),
            },
            "the error must name the missing start marker"
        );
    }

    #[test]
    fn an_empty_register_is_rejected() {
        let document = register("sample", "no items here");
        let error =
            register_entries(&document, "sample").expect_err("a register with no items must fail");
        assert_eq!(
            error,
            RegisterError::EmptyRegister {
                name: "sample".to_owned(),
            },
            "the error must name the empty register"
        );
    }
}
