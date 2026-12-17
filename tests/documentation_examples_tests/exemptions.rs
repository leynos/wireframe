//! The `rust,ignore` exemption ledger and the fence counting it relies on.
//!
//! The published guides render fences labelled `rust,ignore` without compiling
//! them, so an ignored fence can drift from the API it claims to demonstrate.
//! The ledger is the contract that keeps that set deliberate: it names each
//! document that keeps exemptions, the count it keeps, and why. The tests here
//! fail when the tree, the ledger, or the figure quoted in the developers'
//! guide disagree.
//!
//! The fence parser follows Markdown's own rules so the count matches what a
//! reader sees: any run of three or more backticks or tildes, at most three
//! leading spaces, and no counting of a fence nested inside another block.

use rstest::rstest;

use crate::repo_access;

/// Every document that keeps `rust,ignore` fences, with the count it keeps.
///
/// The ledger is the contract behind the figure recorded in the developers'
/// guide: a document that gains or loses an ignored fence must say so here, so
/// the recorded figure and the tree cannot drift apart silently. The comment
/// above each entry names that document's reason for keeping exemptions.
pub(super) const EXEMPTION_LEDGER: &[(&str, usize)] = &[
    // Historical Cucumber guide: the workspace no longer builds cucumber.
    ("docs/behavioural-testing-in-rust-with-cucumber.md", 9),
    // Attribute and `#[path]` fragments whose structure lives in the test tree.
    ("docs/developers-guide.md", 2),
    // Design documents, an RFC and an ExecPlan outside the doctest inventory.
    ("docs/asynchronous-outbound-messaging-design.md", 2),
    (
        "docs/execplans/17-3-4-caller-supplied-asynchronous-connector.md",
        1,
    ),
    (
        "docs/rfcs/rfc-0001-protocol-agnostic-test-harness-lifecycle.md",
        3,
    ),
    ("docs/rust-binary-router-library-design.md", 1),
    ("docs/zero-copy-migration-guide-outline.md", 11),
    // Framework adapters, BDD scenarios and fragments the prose completes.
    (
        "docs/hardening-wireframe-a-guide-to-production-resilience.md",
        2,
    ),
    ("docs/mocking-network-outages-in-rust.md", 8),
    ("docs/rstest-bdd-users-guide.md", 33),
    ("docs/rstest-bdd-v0-6-0-migration-guide.md", 23),
    ("docs/rust-testing-with-rstest-fixtures.md", 5),
    ("docs/v0-3-0-migration-guide.md", 11),
    ("docs/wireframe-rstest-bdd-users-guide.md", 17),
    ("docs/wireframe-testing-crate.md", 6),
];

/// A document's repository-relative path, as the ledger and helpers name it.
///
/// The wrapper keeps a path distinct from the free-form diagnostic text the
/// helpers also handle, so a caller cannot pass one where the other is meant.
#[derive(Clone, Copy)]
struct DocumentPath<'a>(&'a str);

impl<'a> DocumentPath<'a> {
    /// Wrap a repository-relative path.
    const fn new(path: &'a str) -> Self { Self(path) }

    /// Read the named document from the repository.
    fn read(self) -> Result<String, String> {
        repo_access::read_repo_file(self.0)
            .map_err(|error| format!("{} should be readable: {error}", self.0))
    }
}

/// An opening fence: its delimiter character, length and info string.
struct OpeningFence<'a> {
    marker: char,
    length: usize,
    info: &'a str,
}

/// Parse `line` as an opening fence, if it is one.
///
/// Markdown allows at most three leading spaces and a run of three or more
/// backticks or tildes. A backtick fence's info string may not contain a
/// backtick.
fn opening_fence(line: &str) -> Option<OpeningFence<'_>> {
    let indented = line.trim_start_matches(' ');
    if line.len() - indented.len() > 3 {
        return None;
    }
    let marker = indented.chars().next()?;
    if !matches!(marker, '`' | '~') {
        return None;
    }
    let length = indented.chars().take_while(|c| *c == marker).count();
    if length < 3 {
        return None;
    }
    let info = indented.get(length..)?.trim();
    if marker == '`' && info.contains('`') {
        return None;
    }
    Some(OpeningFence {
        marker,
        length,
        info,
    })
}

/// Report whether `line` closes the fence opened by `open`.
///
/// A closing fence uses the same character, at least as many of them, and
/// carries nothing but whitespace after them.
fn closes_fence(line: &str, open: &OpeningFence<'_>) -> bool {
    let indented = line.trim_start_matches(' ');
    if line.len() - indented.len() > 3 {
        return false;
    }
    let length = indented.chars().take_while(|c| *c == open.marker).count();
    length >= open.length
        && indented
            .get(length..)
            .is_some_and(|rest| rest.trim().is_empty())
}

/// Report whether `open`'s info string names an ignored Rust block.
///
/// Rustdoc treats `ignore` as an ignored Rust block whether the language comes
/// first, last, or not at all, so the order does not matter.
fn is_ignored_rust(open: &OpeningFence<'_>) -> bool {
    let attributes: Vec<&str> = open.info.split(',').map(str::trim).collect();
    if !attributes.contains(&"ignore") {
        return false;
    }
    // With no language named, rustdoc applies its Rust defaults to these
    // attributes; any other leading token names a different language.
    attributes.contains(&"rust") || attributes.iter().all(|name| is_rustdoc_attribute(name))
}

/// Report whether `name` is a rustdoc attribute rather than a language.
fn is_rustdoc_attribute(name: &str) -> bool {
    matches!(
        name,
        "ignore"
            | "no_run"
            | "compile_fail"
            | "should_panic"
            | "test_harness"
            | "edition2018"
            | "edition2021"
            | "edition2024"
    )
}

/// Count the `rust,ignore` fences in `source`.
///
/// Only top-level fences count: a fence inside another block is literal
/// content, not a Rust block, so the enclosing fence is skipped whole.
pub(super) fn ignored_fence_count(source: &str) -> usize {
    let mut count = 0;
    let mut enclosing: Option<OpeningFence<'_>> = None;
    for line in source.lines() {
        if let Some(outer) = &enclosing {
            if closes_fence(line, outer) {
                enclosing = None;
            }
        } else if let Some(open) = opening_fence(line) {
            count += usize::from(is_ignored_rust(&open));
            enclosing = Some(open);
        }
    }
    count
}

/// Read the figure the developers' guide states for the exemption count.
fn documented_count(guide: &str) -> Option<usize> {
    guide.lines().find_map(|line| {
        let rest = line.strip_prefix("At the time of writing, ")?;
        rest.split(' ')
            .next()
            .and_then(|figure| figure.parse().ok())
    })
}

/// The count in `document`, checked against the ledger's claim for it.
fn count_offender(document: DocumentPath<'_>, expected: usize) -> Result<usize, String> {
    let actual = ignored_fence_count(&document.read()?);
    if actual == expected {
        return Ok(actual);
    }
    Err(format!(
        "{}: ledger says {expected} ignored fences, found {actual}",
        document.0
    ))
}

/// The figure the guide states, compared with the tree's total.
fn figure_offender(total: usize) -> Result<(), String> {
    let guide = DocumentPath::new("docs/developers-guide.md").read()?;
    match documented_count(&guide) {
        Some(recorded) if recorded == total => Ok(()),
        Some(recorded) => Err(format!(
            concat!(
                "the developers' guide records {} exemptions, ",
                "the tree has {}"
            ),
            recorded, total
        )),
        None => Err(String::from(
            "docs/developers-guide.md no longer states the exemption count",
        )),
    }
}

/// The ledger and the guide's figure match the tree.
#[test]
fn the_exemption_ledger_matches_the_tree() -> Result<(), String> {
    let mut offenders = Vec::new();
    let mut total = 0;
    for (document, expected) in EXEMPTION_LEDGER {
        match count_offender(DocumentPath::new(document), *expected) {
            Ok(actual) => total += actual,
            Err(reason) => offenders.push(reason),
        }
    }
    if let Err(reason) = figure_offender(total) {
        offenders.push(reason);
    }
    if offenders.is_empty() {
        return Ok(());
    }
    Err(offenders.join("\n"))
}

/// No document outside the ledger keeps an ignored fence.
#[test]
fn no_unledgered_document_keeps_an_ignored_fence() -> Result<(), String> {
    let dir =
        repo_access::repo_dir().map_err(|error| format!("repository root should open: {error}"))?;
    let mut unledgered = Vec::new();
    for directory in ["docs", "examples"] {
        collect_ignored_documents(&dir, camino::Utf8Path::new(directory), &mut unledgered)
            .map_err(|error| format!("{directory} should be readable: {error}"))?;
    }
    if unledgered.is_empty() {
        return Ok(());
    }
    Err(format!(
        "documents with ignored fences missing from EXEMPTION_LEDGER:\n{}",
        unledgered.join("\n")
    ))
}

/// Walk `directory`, collecting documents that hold an ignored fence but are
/// absent from [`EXEMPTION_LEDGER`].
///
/// Each entry's work is delegated, so the walk carries one fallible step at a
/// time and the loop keeps a single responsibility.
fn collect_ignored_documents(
    dir: &cap_std::fs_utf8::Dir,
    directory: &camino::Utf8Path,
    unledgered: &mut Vec<String>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    for result in dir.read_dir(directory)? {
        record_entry(dir, &result?, directory, unledgered)?;
    }
    Ok(())
}

/// Record one entry below `directory`, descending when it names a directory.
fn record_entry(
    dir: &cap_std::fs_utf8::Dir,
    entry: &cap_std::fs_utf8::DirEntry,
    directory: &camino::Utf8Path,
    unledgered: &mut Vec<String>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let path = directory.join(entry.file_name()?);
    if entry.file_type()?.is_dir() {
        return collect_ignored_documents(dir, &path, unledgered);
    }
    record_ignored_markdown(dir, &path, unledgered)
}

/// Record `path` when it is Markdown that keeps an unledgered ignored fence.
fn record_ignored_markdown(
    dir: &cap_std::fs_utf8::Dir,
    path: &camino::Utf8Path,
    unledgered: &mut Vec<String>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if path.extension() != Some("md") {
        return Ok(());
    }
    if ignored_fence_count(&dir.read_to_string(path)?) == 0 {
        return Ok(());
    }
    if EXEMPTION_LEDGER
        .iter()
        .any(|(document, _)| *document == path.as_str())
    {
        return Ok(());
    }
    unledgered.push(path.to_string());
    Ok(())
}

/// The info-string rule the ledger relies on.
#[rstest]
#[case::three_backticks("```rust,ignore", true)]
#[case::three_tildes("~~~rust,ignore", true)]
#[case::longer_delimiter("````rust,ignore", true)]
#[case::indented_three("   ```rust,ignore", true)]
#[case::indented_four("    ```rust,ignore", false)]
#[case::attribute_first("```ignore,rust", true)]
#[case::extra_attribute("```rust,no_run,ignore", true)]
#[case::plain_rust("```rust", false)]
#[case::text_fence("```text", false)]
#[case::bare_ignore("```ignore", true)]
#[case::ignore_no_run("```ignore,no_run", true)]
#[case::text_ignore("```text,ignore", false)]
#[case::two_delimiters("``rust,ignore", false)]
#[case::not_a_fence("use foo;", false)]
fn ignored_fence_lines_obey_the_markdown_fence_rule(#[case] line: &str, #[case] expected: bool) {
    let is_ignored = opening_fence(line).is_some_and(|open| is_ignored_rust(&open));
    assert_eq!(is_ignored, expected);
}

/// A longer delimiter is counted, which a fixed spelling would miss.
#[test]
fn longer_delimiters_are_counted() {
    let source = "````rust,ignore\nfn main() {}\n````\n\n```rust,ignore\n```\n";

    assert_eq!(ignored_fence_count(source), 2);
}

/// A fence inside another block is content, not a Rust block.
#[test]
fn nested_fences_do_not_count() {
    let source = "````markdown\n```rust,ignore\nfn main() {}\n```\n````\n";

    assert_eq!(ignored_fence_count(source), 0);
}

/// A shorter closer does not end a longer fence.
#[test]
fn a_shorter_closer_does_not_end_the_block() {
    let source = "````text\n```\n```rust,ignore\n```\n````\n```rust,ignore\n```\n";

    assert_eq!(ignored_fence_count(source), 1);
}

/// The figure is read from the guide's own sentence.
#[test]
fn the_documented_figure_is_parsed() {
    let guide = "Prose.\n\nAt the time of writing, 134 `rust,ignore` fences remain.\n";

    assert_eq!(documented_count(guide), Some(134));
}
