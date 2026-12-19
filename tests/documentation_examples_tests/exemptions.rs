//! The `rust,ignore` exemption ledger and the fence counting it relies on.
//!
//! Ignored fences render without compiling, so they can drift from the API;
//! the ledger names each exempt document and count and groups their reasons,
//! and the tests reject drift between tree, ledger and guide, using Markdown
//! fence rules for documents and Rustdoc comment rules for Rust source files.

use rstest::rstest;

use crate::repo_access;

#[path = "exemptions/properties.rs"]
mod properties;

#[path = "exemptions/scan.rs"]
mod scan;

/// Every document that keeps `rust,ignore` fences, with the count it keeps.
///
/// The ledger is the contract behind the figure recorded in the developers'
/// guide: a document that gains or loses an ignored fence must say so here, so
/// the recorded figure and the tree cannot drift apart silently. The comments
/// group entries by their reason for keeping exemptions.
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
    ("docs/mocking-network-outages-in-rust.md", 12),
    ("docs/rstest-bdd-users-guide.md", 28),
    ("docs/rstest-bdd-v0-6-0-migration-guide.md", 17),
    ("docs/rust-testing-with-rstest-fixtures.md", 2),
    ("docs/v0-3-0-migration-guide.md", 11),
    ("docs/wireframe-rstest-bdd-users-guide.md", 13),
    ("docs/wireframe-testing-crate.md", 5),
    // Example source: crate-private items cannot resolve in a standalone
    // doctest.
    ("examples/packet_enum_impl/preflight.rs", 4),
];

/// A repository-relative document path, distinct from diagnostic text.
#[derive(Clone, Copy)]
struct DocumentPath<'a>(&'a str);

impl DocumentPath<'_> {
    /// Read the named document from the repository.
    fn read(self) -> Result<String, String> {
        repo_access::read_repo_file(self.0)
            .map_err(|error| format!("{} should be readable: {error}", self.0))
    }
}

/// A source line borrowed from a Markdown document or Rust source file.
#[derive(Clone, Copy)]
pub(super) struct Line<'a>(pub(super) &'a str);

/// A complete Markdown document or Rust source file.
#[derive(Clone, Copy)]
pub(super) struct Source<'a>(pub(super) &'a str);

/// An opening fence: its delimiter character, length and info string.
struct OpeningFence<'a> {
    marker: char,
    length: usize,
    info: &'a str,
}

/// Parse `line` as an opening fence: at most three spaces, then three or more
/// backticks or tildes; a backtick fence's info string cannot contain backticks.
fn opening_fence(line: Line<'_>) -> Option<OpeningFence<'_>> {
    let text = line.0;
    let indented = text.trim_start_matches(' ');
    if text.len() - indented.len() > 3 {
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
fn closes_fence(line: Line<'_>, open: &OpeningFence<'_>) -> bool {
    let text = line.0;
    let indented = text.trim_start_matches(' ');
    if text.len() - indented.len() > 3 {
        return false;
    }
    let length = indented.chars().take_while(|c| *c == open.marker).count();
    length >= open.length
        && indented
            .get(length..)
            .is_some_and(|rest| rest.trim().is_empty())
}

/// Remove rustdoc's brace attribute blocks such as `{.example}` and comments.
fn strip_attribute_blocks(info: &str) -> String {
    let mut stripped = String::with_capacity(info.len());
    let mut rest = info;
    while let Some((prefix, after)) = split_attribute_block(rest) {
        stripped.push_str(prefix);
        rest = after;
    }
    stripped.push_str(rest);
    stripped
}

/// Split `info` before its first brace or parenthesis block, dropping the block.
fn split_attribute_block(info: &str) -> Option<(&str, &str)> {
    let start = info.find(['{', '('])?;
    let (prefix, block) = info.split_at(start);
    let opening = block.chars().next()?;
    let closing = if opening == '{' { '}' } else { ')' };
    let (_, after) = block.split_once(closing)?;
    Some((prefix, after))
}

/// Report whether `open`'s info string names an ignored Rust block.
///
/// Rustdoc splits the info string on commas, spaces and tabs, and lets each
/// token decide how later language tokens are read. Tracking the flags in
/// token order follows that rule: `rust ignore` stays Rust, while `text ignore`
/// names another language and is not compiled as Rust.
fn is_ignored_rust(open: &OpeningFence<'_>) -> bool {
    let mut seen_rust_tags = false;
    let mut seen_other_tags = false;
    let mut seen_custom = false;
    let mut ignored = false;
    let info = strip_attribute_blocks(open.info);
    for token in info
        .split([',', ' ', '\t'])
        .filter(|token| !token.is_empty())
    {
        match token {
            "rust" => seen_rust_tags = true,
            "ignore" => {
                ignored = true;
                seen_rust_tags = !seen_other_tags;
            }
            "no_run" | "should_panic" => seen_rust_tags = !seen_other_tags,
            "test_harness" | "compile_fail" | "standalone_crate" => {
                seen_rust_tags = !seen_other_tags || seen_rust_tags;
            }
            "custom" => seen_custom = true,
            _ if token.starts_with("edition") => {}
            _ => seen_other_tags = true,
        }
    }
    ignored && !seen_custom && (!seen_other_tags || seen_rust_tags)
}

/// Count the `rust,ignore` fences in the supplied Markdown lines.
fn ignored_fence_count_in_lines<'a>(lines: impl IntoIterator<Item = Line<'a>>) -> usize {
    let mut count = 0;
    let mut enclosing: Option<OpeningFence<'a>> = None;
    for line in lines {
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

/// Count the `rust,ignore` fences in `source`.
///
/// Only top-level fences count: a fence inside another block is literal
/// content, not a Rust block, so the enclosing fence is skipped whole.
pub(super) fn ignored_fence_count(source: Source<'_>) -> usize {
    ignored_fence_count_in_lines(source.0.lines().map(Line))
}

/// Extract the Markdown text of a Rustdoc comment line.
fn rustdoc_comment_line(line: Line<'_>) -> Option<Line<'_>> {
    let trimmed = line.0.trim_start();
    let rest = trimmed
        .strip_prefix("///")
        .or_else(|| trimmed.strip_prefix("//!"))?;
    if rest.starts_with('/') {
        return None;
    }
    Some(Line(rest.strip_prefix(' ').unwrap_or(rest)))
}

/// Count the `rust,ignore` fences in Rustdoc comments in a Rust source file.
pub(super) fn ignored_rustdoc_fence_count(source: Source<'_>) -> usize {
    ignored_fence_count_in_lines(source.0.lines().map(Line).filter_map(rustdoc_comment_line))
}

/// Read the figure the developers' guide states for the exemption count.
fn documented_count(guide: Source<'_>) -> Option<usize> {
    guide.0.lines().find_map(|line| {
        let rest = line.strip_prefix("At the time of writing, ")?;
        rest.split(' ')
            .next()
            .and_then(|figure| figure.parse().ok())
    })
}

/// The count in `document`, checked against the ledger's claim for it.
fn count_offender(document: DocumentPath<'_>, expected: usize) -> Result<usize, String> {
    let actual = scan::count_ignored_fences(document.0, &document.read()?);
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
    let guide = DocumentPath("docs/developers-guide.md").read()?;
    match documented_count(Source(&guide)) {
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
        match count_offender(DocumentPath(document), *expected) {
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
        scan::collect_ignored_documents(&dir, camino::Utf8Path::new(directory), &mut unledgered)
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
#[case::rust_space_ignore("```rust ignore", true)]
#[case::rust_tab_ignore("```rust\tignore", true)]
#[case::ignore_space_no_run("```ignore no_run", true)]
#[case::text_ignore("```text,ignore", false)]
#[case::text_space_ignore("```text ignore", false)]
#[case::class_attribute_ignored("```rust,{.example},ignore", true)]
#[case::class_attribute_text("```text,{.example},ignore", false)]
#[case::paren_comment("```rust,(note),ignore", true)]
#[case::two_delimiters("``rust,ignore", false)]
#[case::not_a_fence("use foo;", false)]
fn ignored_fence_lines_obey_the_markdown_fence_rule(#[case] line: &str, #[case] expected: bool) {
    let is_ignored = opening_fence(Line(line)).is_some_and(|open| is_ignored_rust(&open));
    assert_eq!(is_ignored, expected);
}

/// A longer delimiter is counted, which a fixed spelling would miss.
#[test]
fn longer_delimiters_are_counted() {
    let source = "````rust,ignore\nfn main() {}\n````\n\n```rust,ignore\n```\n";

    assert_eq!(ignored_fence_count(Source(source)), 2);
}

/// A fence inside another block is content, not a Rust block.
#[test]
fn nested_fences_do_not_count() {
    let source = "````markdown\n```rust,ignore\nfn main() {}\n```\n````\n";

    assert_eq!(ignored_fence_count(Source(source)), 0);
}

/// A shorter closer does not end a longer fence.
#[test]
fn a_shorter_closer_does_not_end_the_block() {
    let source = "````text\n```\n```rust,ignore\n```\n````\n```rust,ignore\n```\n";

    assert_eq!(ignored_fence_count(Source(source)), 1);
}

/// The figure is read from the guide's own sentence.
#[test]
fn the_documented_figure_is_parsed() {
    let guide = "Prose.\n\nAt the time of writing, 134 `rust,ignore` fences remain.\n";

    assert_eq!(documented_count(Source(guide)), Some(134));
}

/// A new document with a space- or tab-separated ignored fence needs an entry.
#[rstest]
#[case::comma("```rust,ignore\n```\n")]
#[case::space("```rust ignore\n```\n")]
#[case::tab("```rust\tignore\n```\n")]
fn new_documents_report_ignored_fences(#[case] source: &str) {
    let path = camino::Utf8Path::new("docs/new-guide.md");

    assert!(scan::needs_ledger_entry(path, source));
}

/// Rustdoc fences count only when written as doc comments on a source line.
#[test]
fn ignored_rustdoc_fences_count_in_doc_comments_only() {
    let source = concat!(
        "/// ```rust,ignore\n",
        "/// let x = 1;\n",
        "/// ```\n",
        "//// ```rust,ignore\n",
        "// ```rust,ignore\n",
        "//! ```rust,ignore\n",
        "//! ```\n",
    );

    assert_eq!(ignored_rustdoc_fence_count(Source(source)), 2);
}

/// An example source file with a Rustdoc ignore fence needs a ledger entry.
#[test]
fn new_source_files_report_ignored_rustdoc_fences() {
    let path = camino::Utf8Path::new("examples/new-example.rs");
    let source = "/// ```rust,ignore\n/// let x = 1;\n/// ```\n";

    assert!(scan::needs_ledger_entry(path, source));
}
