//! Regression cases that exercise the published-document link checker.

use std::{cell::Cell, collections::HashSet};

use camino::Utf8Path;
use rstest::rstest;

use super::{MarkdownDocument, broken_links};

#[rstest]
#[case::root_from_docs("docs/start.md", "../README.md", None, 1)]
#[case::root_from_nested("docs/tutorial/start.md", "../../README.md", None, 1)]
#[case::above_root(
    "docs/start.md",
    "../../README.md",
    Some("docs/start.md: ../../README.md (target escapes the repository root)"),
    0
)]
fn parent_segments_cannot_escape_the_checkout(
    #[case] source: &str,
    #[case] target: &str,
    #[case] diagnostic: Option<&str>,
    #[case] expected_lookups: usize,
) {
    let contents = format!("[the README]({target})");
    let lookups = Cell::new(0);
    let broken = broken_links(
        Utf8Path::new(source),
        MarkdownDocument(&contents),
        |request| {
            assert_eq!(request.path, Utf8Path::new("README.md"));
            lookups.set(lookups.get() + 1);
            Ok(Some(String::new()))
        },
    );
    assert_eq!(lookups.get(), expected_lookups);
    assert_eq!(broken, diagnostic.into_iter().collect::<Vec<_>>());
}

#[rstest]
#[case::single("`[example](ignored.md)`")]
#[case::double("``[example](ignored.md) contains a single ` backtick``")]
#[case::unmatched("An unmatched ` backtick appears here.")]
#[case::mismatch("An unmatched `` run precedes `[example](ignored.md)`.")]
fn matching_inline_runs_hide_code_but_keep_prose(#[case] preceding: &str) {
    let contents = format!("{preceding} [real](missing.md).\n\n[ref]: reference.md\n");
    let broken = broken_links(
        Utf8Path::new("README.md"),
        MarkdownDocument(&contents),
        |_| Ok(None),
    );
    assert_eq!(
        broken,
        [
            "README.md: missing.md (no file)",
            "README.md: reference.md (no file)"
        ]
    );
}

#[rstest]
#[case::closed("    ````\n")]
#[case::dedented("")]
fn four_space_list_fences_leave_post_list_links_and_headings_visible(#[case] closing: &str) {
    let contents = format!(
        concat!(
            "10. An example\n\n",
            "    ````markdown\n",
            "    ```\n",
            "    ## Hidden heading\n",
            "    [hidden](hidden.md)\n",
            "{closing}\n",
            "## Visible heading\n",
            "[visible](missing.md)\n",
        ),
        closing = closing,
    );
    let document = MarkdownDocument(&contents);
    let broken = broken_links(Utf8Path::new("README.md"), document, |_| Ok(None));
    assert_eq!(broken, ["README.md: missing.md (no file)"]);
    assert_eq!(
        document.anchors(),
        HashSet::from(["visible-heading".to_owned()])
    );
}

#[test]
fn standalone_indentation_does_not_open_a_fence_that_swallows_prose() {
    let document =
        MarkdownDocument("    ```markdown\n\n## Visible heading\n[visible](missing.md)\n");
    let broken = broken_links(Utf8Path::new("README.md"), document, |_| Ok(None));
    assert_eq!(broken, ["README.md: missing.md (no file)"]);
    assert_eq!(
        document.anchors(),
        HashSet::from(["visible-heading".to_owned()])
    );
}
