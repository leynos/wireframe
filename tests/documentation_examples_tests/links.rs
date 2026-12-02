//! Contracts for relative links in user-facing documentation.
//!
//! These documents are the on-ramp, so a dead link strands a reader. Each
//! relative link must name a file in this repository and, where it carries a
//! fragment, a heading in that file.

use std::{collections::HashSet, io};

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use proptest::prelude::*;
use rstest::rstest;

use super::{DOCUMENTS, read_document};

#[path = "links/prose.rs"]
mod prose;
#[path = "links/regressions.rs"]
mod regressions;

use self::prose::{FenceWalk, append_without_code_spans};

/// Convert a Markdown heading to its GitHub anchor.
fn github_anchor(heading: &str) -> String {
    heading
        .chars()
        .filter_map(|ch| match ch {
            ' ' | '-' => Some('-'),
            '_' => Some('_'),
            _ if ch.is_alphanumeric() => Some(ch.to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

/// Borrow Markdown for heading, prose and link queries over the same document.
#[derive(Clone, Copy)]
struct MarkdownDocument<'a>(&'a str);

impl<'a> MarkdownDocument<'a> {
    /// Yield the lines outside fenced code, using the tested-example delimiter rules.
    ///
    /// A three-backtick line in a four-backtick block stays inside that block, so
    /// a heading after that inner line cannot become an anchor.
    fn prose_lines(self) -> impl Iterator<Item = &'a str> {
        let mut walk = FenceWalk::new();
        self.0.lines().filter(move |line| walk.is_prose(line))
    }

    /// Collect the anchors of every ATX heading outside fenced code.
    fn anchors(self) -> HashSet<String> {
        let mut used = HashSet::new();
        for line in self.prose_lines().filter(|line| line.starts_with('#')) {
            let base = github_anchor(line.trim_start_matches('#').trim());
            reserve_anchor(&mut used, &base);
        }
        used
    }

    /// Remove fenced code and inline code, which may contain link-like text.
    fn prose_without_code(self) -> String {
        let mut prose = String::new();
        for line in self.prose_lines() {
            append_without_code_spans(line, &mut prose);
            prose.push('\n');
        }
        prose
    }

    /// Extract inline-link and reference-definition targets from Markdown.
    fn link_targets(self) -> Vec<String> {
        // A wrapped link splits across lines, so the text is matched as one string.
        let prose = self.prose_without_code();
        let unwrapped = prose.replace('\n', " ");
        let inline = unwrapped.split("](").skip(1).filter_map(|tail| {
            let target = tail.split(')').next()?.split_whitespace().next()?;
            Some(target.to_owned())
        });
        let definitions = prose.lines().filter_map(|line| {
            let rest = line.strip_prefix('[')?;
            let (label, target) = rest.split_once("]: ")?;
            (!label.starts_with('^'))
                .then(|| target.split_whitespace().next().map(str::to_owned))?
        });
        inline.chain(definitions).collect()
    }
}

/// Reserve the next unused anchor for this heading.
///
/// If `notes-1` already exists, a second `notes` heading must use `notes-2`.
fn reserve_anchor(used: &mut HashSet<String>, base: &str) {
    if used.insert(base.to_owned()) {
        return;
    }
    let mut suffix = 1;
    while !used.insert(format!("{base}-{suffix}")) {
        suffix += 1;
    }
}

fn is_external(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://") || target.starts_with("mailto:")
}

/// Resolve `target` against `source`, rejecting a `..` above the repository root.
/// For example, `../README.md` reaches `README.md` from `docs/start.md`.
fn resolve(source: &Utf8Path, target: &str) -> Option<String> {
    let base = source.parent().unwrap_or_else(|| Utf8Path::new(""));
    let mut parts: Vec<&str> = base.iter().collect();
    for segment in target.split('/') {
        match segment {
            "." | "" => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// The document containing a relative Markdown link and its extracted target.
#[derive(Clone, Copy)]
struct RelativeLink<'a> {
    source: &'a Utf8Path,
    target: &'a str,
}

/// The target path and whether its heading inventory must be read.
#[derive(Clone, Copy)]
struct FileLookup<'a> {
    path: &'a Utf8Path,
    needs_headings: bool,
}

/// Diagnose missing link destinations using an injected file lookup.
///
/// For example, `../guide.md#login` is broken when `guide.md` exists but has
/// no `#login` anchor. A link without a fragment only needs the file to exist.
fn link_problem(
    link: RelativeLink<'_>,
    lookup: impl FnOnce(FileLookup<'_>) -> io::Result<Option<String>>,
) -> io::Result<Option<&'static str>> {
    let (path, fragment) = link.target.split_once('#').unwrap_or((link.target, ""));
    let destination = if path.is_empty() {
        Some(link.source.as_str().to_owned())
    } else {
        resolve(link.source, path)
    };
    let Some(resolved) = destination else {
        return Ok(Some("target escapes the repository root"));
    };
    let request = FileLookup {
        path: Utf8Path::new(&resolved),
        needs_headings: !fragment.is_empty(),
    };
    let problem = match lookup(request)? {
        None => Some("no file"),
        Some(contents)
            if !fragment.is_empty()
                && !MarkdownDocument(&contents).anchors().contains(fragment) =>
        {
            Some("no heading")
        }
        Some(_) => None,
    };
    Ok(problem)
}

/// Read headings on demand, distinguishing an absent file from other failures.
/// For example, an invalid UTF-8 document reports its read error.
fn lookup_file(root: &Dir, request: FileLookup<'_>) -> io::Result<Option<String>> {
    let read = if request.needs_headings {
        root.read_to_string(request.path)
    } else {
        root.metadata(request.path).map(|_| String::new())
    };
    match read {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Report unresolved local destinations from one published document.
/// For example, a link to an absent heading reports its source and fragment.
fn broken_links(
    source: &Utf8Path,
    document: MarkdownDocument<'_>,
    lookup: impl Fn(FileLookup<'_>) -> io::Result<Option<String>>,
) -> Vec<String> {
    document
        .link_targets()
        .into_iter()
        .filter(|target| !is_external(target))
        .filter_map(|target| {
            let link = RelativeLink {
                source,
                target: &target,
            };
            match link_problem(link, &lookup) {
                Ok(problem) => problem.map(|reason| format!("{source}: {target} ({reason})")),
                Err(error) => Some(format!("{source}: {target} (read failed: {error})")),
            }
        })
        .collect()
}

#[test]
fn relative_links_resolve_to_files_and_headings() {
    let root = Dir::open_ambient_dir(env!("CARGO_MANIFEST_DIR"), ambient_authority())
        .expect("the repository root should open");
    let broken: Vec<_> = DOCUMENTS
        .iter()
        .flat_map(|source| {
            let document = read_document(source);
            broken_links(
                Utf8Path::new(source),
                MarkdownDocument(&document),
                |request| lookup_file(&root, request),
            )
        })
        .collect();
    assert!(broken.is_empty(), "broken links:\n{}", broken.join("\n"));
}

/// The collection path used for real documents must report both kinds of failure.
#[test]
fn the_document_link_checker_collects_missing_files_and_headings() {
    let document = MarkdownDocument(concat!(
        "[missing file](../absent.md)\n",
        "[missing heading](../guide.md#absent)\n",
        "[valid](../guide.md#present)\n",
    ));
    let broken = broken_links(Utf8Path::new("docs/nested/start.md"), document, |request| {
        Ok((request.path == Utf8Path::new("docs/guide.md")).then(|| "# Present".to_owned()))
    });
    assert_eq!(
        broken,
        [
            "docs/nested/start.md: ../absent.md (no file)",
            "docs/nested/start.md: ../guide.md#absent (no heading)",
        ],
    );
}

/// A target that exists but cannot be read must retain the I/O diagnosis.
#[test]
fn the_document_link_checker_reports_target_read_errors() {
    let root = Dir::open_ambient_dir(env!("CARGO_MANIFEST_DIR"), ambient_authority())
        .expect("the repository root should open");
    let document = MarkdownDocument("[heading in a directory](docs#absent)");
    let broken = broken_links(Utf8Path::new("README.md"), document, |request| {
        lookup_file(&root, request)
    });
    assert!(
        matches!(broken.as_slice(), [message] if message.starts_with("README.md: docs#absent (read failed:")),
        "unexpected link diagnostics: {broken:?}"
    );
}

#[rstest]
#[case("Your first server", "your-first-server")]
#[case("Handlers, `Packet`, and more", "handlers-packet-and-more")]
#[case("Read 1 KiB - fast", "read-1-kib---fast")]
fn anchors_follow_github_rules(#[case] heading: &str, #[case] expected: &str) {
    assert_eq!(github_anchor(heading), expected);
}

#[test]
fn duplicate_anchors_do_not_replace_an_existing_suffix() {
    let contents = "## Notes-1\n## Notes\n## Notes\n## Notes-1\n## Notes\n";
    let expected = ["notes-1", "notes", "notes-2", "notes-1-1", "notes-3"].map(str::to_owned);
    assert_eq!(
        MarkdownDocument(contents).anchors(),
        HashSet::from(expected)
    );
}

#[rstest]
#[case::missing_file("../missing.md", Some("no file"))]
#[case::missing_file_with_anchor("../missing.md#notes", Some("no file"))]
#[case::missing_heading("../guide.md#absent", Some("no heading"))]
#[case::existing_heading("../guide.md#notes", None)]
#[case::duplicate_heading("../guide.md#notes-1", None)]
#[case::existing_file_without_anchor("../guide.md", None)]
fn link_validation_checks_the_resolved_fixture(
    #[case] target: &str,
    #[case] expected: Option<&str>,
) {
    let link = RelativeLink {
        source: Utf8Path::new("docs/tutorial/start.md"),
        target,
    };
    let problem = link_problem(link, |request| {
        Ok((request.path == Utf8Path::new("docs/guide.md"))
            .then(|| "# Notes\n# Notes\n".to_owned()))
    })
    .expect("fixture lookup should succeed");
    assert_eq!(problem, expected);
}

#[test]
fn wrapped_links_and_reference_definitions_are_collected() {
    let contents = concat!(
        "See the [wrapped\n",
        "link](docs/a.md#b) and `[code](not-a-link.md)`.\n\n",
        "[ref]: docs/c.md\n",
        "[^1]: docs/footnote.md\n",
        "```text\n",
        "[fenced](not-a-link.md)\n",
        "[fenced-ref]: not-a-link.md\n",
        "```\n",
    );
    let targets = MarkdownDocument(contents).link_targets();
    assert_eq!(targets, ["docs/a.md#b", "docs/c.md"]);
}

proptest! {
    #[test]
    fn a_nested_shorter_fence_keeps_later_headings_and_links_visible(
        marker in prop_oneof![Just('`'), Just('~')],
        inner_length in 3usize..20,
        extra_width in 1usize..20,
        indent in 0usize..4,
    ) {
        let padding = " ".repeat(indent);
        let outer = marker.to_string().repeat(inner_length + extra_width);
        let inner = marker.to_string().repeat(inner_length);
        let contents = format!(
            concat!(
                "{padding}{outer}markdown\n",
                "{padding}{inner}rust\nfn main() {{}}\n",
                "# Hidden heading\n[hidden](hidden.md)\n[hidden-ref]: hidden.md\n",
                "{padding}{inner}\n",
                "{padding}{outer}\n",
                "# Visible heading\n[visible](visible.md)\n[visible-ref]: reference.md\n",
            ),
            padding = padding,
            outer = outer,
            inner = inner,
        );

        prop_assert_eq!(MarkdownDocument(&contents).anchors(), HashSet::from(["visible-heading".to_owned()]));
        prop_assert_eq!(MarkdownDocument(&contents).link_targets(), ["visible.md", "reference.md"]);
    }
}
