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
#[case::multiline("Text ``[literal](ignored.md)\ncontinued``.")]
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
#[case::blank_line("\n")]
#[case::heading("## Next section\n")]
#[case::list_item("- Next item\n")]
#[case::fenced_block("```text\n[hidden](ignored.md)\n```\n")]
fn inline_code_cannot_hide_links_across_block_boundaries(#[case] boundary: &str) {
    let contents = format!("An unmatched `` before [real](missing.md).\n{boundary}Text ``.\n");
    let broken = broken_links(
        Utf8Path::new("README.md"),
        MarkdownDocument(&contents),
        |_| Ok(None),
    );
    assert_eq!(broken, ["README.md: missing.md (no file)"]);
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

#[rstest]
#[case::one_tab("\t")]
#[case::space_then_tab(" \t")]
#[case::extra_relative_padding("\t   ")]
fn list_fence_padding_uses_visual_tab_stops(#[case] padding: &str) {
    let contents = format!(
        "10. An item\n\n{padding}```text\n\t[hidden](ignored.md)\n{padding}```\n\t[real](missing.\
         md)\n",
    );
    let broken = broken_links(
        Utf8Path::new("README.md"),
        MarkdownDocument(&contents),
        |_| Ok(None),
    );
    assert_eq!(broken, ["README.md: missing.md (no file)"]);
}

#[test]
fn overindented_list_padding_is_not_a_fence_delimiter() {
    let document = MarkdownDocument("10. An item\n\n\t\t```text\n\t[real](missing.md)\n");
    let broken = broken_links(Utf8Path::new("README.md"), document, |_| Ok(None));
    assert_eq!(broken, ["README.md: missing.md (no file)"]);
}

#[rstest]
#[case::spaces("    ")]
#[case::tab("\t")]
fn standalone_indentation_does_not_open_a_fence_that_swallows_prose(#[case] padding: &str) {
    let contents = format!("{padding}```markdown\n\n## Visible heading\n[visible](missing.md)\n");
    let document = MarkdownDocument(&contents);
    let broken = broken_links(Utf8Path::new("README.md"), document, |_| Ok(None));
    assert_eq!(broken, ["README.md: missing.md (no file)"]);
    assert_eq!(
        document.anchors(),
        HashSet::from(["visible-heading".to_owned()])
    );
}
