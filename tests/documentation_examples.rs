//! Integration coverage for marked examples in published user-facing guides.

#![forbid(unsafe_code)]

#[path = "common/repo_access.rs"]
mod repo_access;
#[path = "common/tested_examples.rs"]
mod tested_examples;

use std::collections::HashSet;

use rstest::rstest;

#[test]
fn published_examples_load_from_the_marked_documents() {
    let examples = tested_examples::load_published_examples()
        .expect("every published example should have a unique valid marker");

    assert!(
        !examples.is_empty(),
        "the published guides should expose examples"
    );
    assert!(
        examples
            .iter()
            .all(|example| !example.source.trim().is_empty())
    );
    let identifiers: HashSet<_> = examples.iter().map(|example| example.id.as_str()).collect();
    assert_eq!(
        identifiers.len(),
        examples.len(),
        "every published example should carry a unique identifier"
    );
}

/// The gate is applied to the shipped file, not only to in-memory samples.
///
/// The test reads `docs/users-guide.md` from disk, removes one marker from that
/// real source, and requires the merge entrypoint used by the published
/// inventory to reject it with the document path and a useful reason. The
/// positive half of the boundary is
/// `published_examples_load_from_the_marked_documents`.
#[test]
fn the_gate_rejects_a_malformed_copy_of_a_shipped_document() {
    const MARKER: &str = "<!-- tested-example: guide-dependencies -->\n";
    let source = repo_access::read_repo_file("docs/users-guide.md")
        .expect("the shipped guide should be readable from the repository root");
    assert!(
        source.contains(MARKER),
        "the shipped guide should carry {MARKER}"
    );
    let mutated = source.replacen(MARKER, "", 1);

    let error = tested_examples::load_documents(&[("docs/users-guide.md", mutated.as_str())])
        .expect_err("a shipped document that lost its marker must fail the gate");

    assert!(
        error.contains("docs/users-guide.md:") && error.contains("missing its marker"),
        "unexpected gate diagnostic: {error}"
    );
}

#[rstest]
#[case("```rust\nfn main() {}\n```", "missing its marker")]
#[case(
    "<!-- tested-example: sample-1 -->\n```rust\nfn main() {}",
    "unterminated fence"
)]
#[case(
    "<!-- tested-example: sample-1 -->\n```\ntext\n```",
    "no language identifier"
)]
#[case(
    "<!-- tested-example: sample one -->\n```rust\nfn main() {}\n```",
    "identifier `sample one` is invalid"
)]
#[case(
    "<!-- tested-example:sample-1 -->\n```rust\nfn main() {}\n```",
    "malformed tested-example marker"
)]
#[case(
    "<!-- tested-example: sample-1 -->\nprose\n```rust\nfn main() {}\n```",
    "must immediately precede a fence"
)]
#[case("<!-- tested-example: sample-1 -->\n", "marker has no fence")]
#[case(
    "<!-- tested-example: sample-1 -->\n```ignore\nfn main() {}\n```",
    "no language identifier"
)]
#[case(
    "<!-- tested-example: sample-1 -->\n```no_run\nfn main() {}\n```",
    "no language identifier"
)]
#[case(
    "<!-- tested-example: sample-1 -->\n```compile_fail\nfn main() {}\n```",
    "no language identifier"
)]
#[case(
    "<!-- tested-example: sample-1 -->\n```should_panic\nfn main() {}\n```",
    "no language identifier"
)]
fn malformed_examples_fail_with_a_useful_reason(#[case] source: &str, #[case] expected: &str) {
    let document = tested_examples::PublishedDocument::new("fixture.md", source);
    let error = tested_examples::parse_document(&document, &HashSet::new())
        .expect_err("malformed examples should fail loading");

    assert!(error.contains(expected), "unexpected loader error: {error}");
}

/// A fence or marker behind a list marker or an indentation run is invisible
/// to the top-level walk, so the gate must name the line and the remedy.
#[rstest]
#[case(
    "1. An example:\n\n    ```rust\n    fn main() {}\n    ```",
    "fixture.md:3: tested examples inside a list item or indented block are not scanned; move the \
     fence out of the list and indent it by at most three spaces"
)]
#[case(
    "    <!-- tested-example: sample-1 -->\n    ```rust\n    fn main() {}\n    ```",
    "fixture.md:1: tested examples inside a list item or indented block are not scanned; move the \
     fence out of the list and indent it by at most three spaces"
)]
fn container_hidden_examples_fail_the_loader_gate(#[case] source: &str, #[case] expected: &str) {
    let error = tested_examples::load_documents(&[("fixture.md", source)])
        .expect_err("a container-hidden example must fail the gate");

    assert_eq!(error, expected, "unexpected gate diagnostic");
}

/// A Rustdoc attribute in the info string must not hide the language.
///
/// The negative cases above reject a fence whose *only* info token is a
/// Rustdoc attribute. This control proves the rule is about the missing
/// language rather than about the attribute itself: `rust,ignore` names a
/// language, so the loader accepts it and records `rust`.
#[test]
fn a_rust_fence_with_an_attribute_keeps_its_language() {
    let document = tested_examples::PublishedDocument::new(
        "fixture.md",
        "<!-- tested-example: sample-1 -->\n```rust,ignore\nfn main() {}\n```",
    );

    let parsed = tested_examples::parse_document(&document, &HashSet::new())
        .expect("a fence with a language and an attribute should load");

    assert_eq!(
        parsed
            .examples
            .first()
            .map(|example| example.language.as_str()),
        Some("rust"),
        "the loader should record the language, not the attribute"
    );
}

#[test]
fn duplicate_identifiers_fail_across_documents() {
    let first = "<!-- tested-example: sample-1 -->\n```rust\nfn main() {}\n```";
    let duplicate = "<!-- tested-example: sample-1 -->\n~~~rust\nfn main() {}\n~~~";

    let error = tested_examples::load_documents(&[("first.md", first), ("second.md", duplicate)])
        .expect_err("duplicate identifiers should fail loading");

    assert!(error.contains("duplicate tested-example identifier `sample-1`"));
}

/// Every document that keeps `rust,ignore` fences, with the count it keeps.
///
/// The ledger is the contract behind the figure recorded in the developers'
/// guide: a document that gains or loses an ignored fence must say so here, so
/// the recorded figure and the tree cannot drift apart silently. The comment
/// above each entry names that document's reason for keeping exemptions.
const EXEMPTION_LEDGER: &[(&str, usize)] = &[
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
    let names_rust = attributes.contains(&"rust") || attributes == ["ignore"];
    names_rust && attributes.contains(&"ignore")
}

/// Count the `rust,ignore` fences in `source`.
///
/// Only top-level fences count: a fence inside another block is literal
/// content, not a Rust block, so the enclosing fence is skipped whole.
fn ignored_fence_count(source: &str) -> usize {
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
