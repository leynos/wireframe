//! Regression cases that exercise the published-document link checker.

use std::{cell::Cell, collections::HashSet};

use camino::Utf8Path;
use proptest::prelude::*;
use rstest::rstest;

use super::{MarkdownDocument, RelativeLink, broken_links, resolve};

fn assert_only_the_real_link_is_missing(document: MarkdownDocument<'_>) {
    let broken = broken_links(Utf8Path::new("README.md"), document, |_| Ok(None));
    assert_eq!(broken, ["README.md: missing.md (no file)"]);
}

#[rstest]
#[case::root_from_docs(
    RelativeLink { source: Utf8Path::new("docs/start.md"), target: "../README.md" },
    None,
    1
)]
#[case::root_from_nested(
    RelativeLink { source: Utf8Path::new("docs/tutorial/start.md"), target: "../../README.md" },
    None,
    1
)]
#[case::above_root(
    RelativeLink { source: Utf8Path::new("docs/start.md"), target: "../../README.md" },
    Some("docs/start.md: ../../README.md (target escapes the repository root)"),
    0
)]
fn parent_segments_cannot_escape_the_checkout(
    #[case] link: RelativeLink<'_>,
    #[case] diagnostic: Option<&str>,
    #[case] expected_lookups: usize,
) {
    let contents = format!("[the README]({})", link.target);
    let lookups = Cell::new(0);
    let broken = broken_links(link.source, MarkdownDocument(&contents), |request| {
        assert_eq!(request.path, Utf8Path::new("README.md"));
        lookups.set(lookups.get() + 1);
        Ok(Some(String::new()))
    });
    assert_eq!(lookups.get(), expected_lookups);
    assert_eq!(broken, diagnostic.into_iter().collect::<Vec<_>>());
}

#[rstest]
#[case::single("`[example](ignored.md)`")]
#[case::double("``[example](ignored.md) contains a single ` backtick``")]
#[case::multiline("Text ``[literal](ignored.md)\ncontinued``.")]
#[case::backtick_info_is_inline("Text ``[literal](ignored.md)\n```example```\ncontinued``.")]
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
#[case::escaped_opener(MarkdownDocument(r"\`[real](missing.md)`"))]
#[case::even_backslashes(MarkdownDocument(r"\\`[literal](ignored.md)` [real](missing.md)"))]
#[case::unescaped_remainder(MarkdownDocument(r"\``[literal](ignored.md)` [real](missing.md)"))]
#[case::raw_closer(MarkdownDocument(r"`[literal](ignored.md)\` [real](missing.md)"))]
fn escapes_apply_only_to_inline_openers(#[case] document: MarkdownDocument<'_>) {
    assert_only_the_real_link_is_missing(document);
}

#[rstest]
#[case::inline_backticks(MarkdownDocument("```example```\n[real](missing.md)"))]
#[case::ordinary_backtick_fence(MarkdownDocument(
    "```text\n[hidden](ignored.md)\n```\n[real](missing.md)"
))]
#[case::tilde_fence_with_backtick_info(MarkdownDocument(
    "~~~text `info`\n[hidden](ignored.md)\n~~~\n[real](missing.md)"
))]
fn fence_openers_require_valid_info_strings(#[case] document: MarkdownDocument<'_>) {
    assert_only_the_real_link_is_missing(document);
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
#[case::opening_list_line(MarkdownDocument(
    "- Text `[literal](ignored.md)\n  continued` [real](missing.md)"
))]
#[case::tab_after_marker(MarkdownDocument(
    "-\tText `[literal](ignored.md)\n    continued` [real](missing.md)"
))]
#[case::non_interrupting_marker(MarkdownDocument(
    "Text `[literal](ignored.md)\n2. continuation` [real](missing.md)"
))]
fn a_list_item_can_start_a_paragraph_with_inline_code(#[case] document: MarkdownDocument<'_>) {
    assert_only_the_real_link_is_missing(document);
}

#[rstest]
#[case::sibling_item(MarkdownDocument("- Text `[real](missing.md)\n- another item`.\n"))]
#[case::item_heading(MarkdownDocument("- ## Heading `[real](missing.md)\n  Text`.\n"))]
fn list_item_blocks_do_not_share_inline_code_spans(#[case] document: MarkdownDocument<'_>) {
    assert_only_the_real_link_is_missing(document);
}

#[test]
fn a_list_item_can_open_with_a_fence() {
    let document =
        MarkdownDocument("- ```text\n  [hidden](ignored.md)\n  ```\n  [real](missing.md)\n");
    let broken = broken_links(Utf8Path::new("README.md"), document, |_| Ok(None));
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

proptest! {
    #[test]
    fn matching_raw_runs_hide_links_after_applying_opener_escape_parity(
        opening_width in 1usize..9,
        closing_width in 1usize..9,
        opener_backslashes in 0usize..8,
        closer_backslashes in 0usize..8,
    ) {
        let contents = format!(
            "Text {before}{open}[literal](ignored.md){inside}{close} and [real](missing.md).\n",
            before = "\\".repeat(opener_backslashes),
            open = "`".repeat(opening_width),
            inside = "\\".repeat(closer_backslashes),
            close = "`".repeat(closing_width),
        );
        let broken = broken_links(Utf8Path::new("README.md"), MarkdownDocument(&contents), |_| {
            Ok(None)
        });

        // Only an odd number of backslashes removes a character from the
        // opening delimiter. Before a closing delimiter they are literal.
        let escaped = opener_backslashes & 1;
        if opening_width == closing_width + escaped {
            prop_assert_eq!(broken, ["README.md: missing.md (no file)"]);
        } else {
            prop_assert_eq!(broken, ["README.md: ignored.md (no file)", "README.md: missing.md (no file)"]);
        }
    }

    #[test]
    fn list_fences_accept_the_same_padding_in_tabs_and_spaces(
        before_tab in 0usize..4,
        after_tab in 0usize..4,
    ) {
        // A tab after zero to three spaces reaches column four, the content
        // column after the ordered marker. Additional spaces are relative.
        let tab_padding = format!("{}\t{}", " ".repeat(before_tab), " ".repeat(after_tab));
        let space_padding = " ".repeat(4 + after_tab);
        for padding in [tab_padding, space_padding] {
            let contents = format!(concat!(
                "10. An item\n\n{padding}```text\n    [hidden](ignored.md)\n",
                "{padding}```\n    [real](missing.md)\n",
            ), padding = padding);
            let broken = broken_links(Utf8Path::new("README.md"), MarkdownDocument(&contents), |_| {
                Ok(None)
            });
            prop_assert_eq!(broken, ["README.md: missing.md (no file)"]);
        }
    }

    #[test]
    fn relative_paths_are_in_bounds_at_every_prefix(
        directories in prop::collection::vec("[a-z]{1,6}", 0..6),
        segments in prop::collection::vec(prop_oneof![
            "[a-z]{1,6}",
            Just(".".to_owned()),
            Just("..".to_owned()),
            Just(String::new()),
        ], 0..18),
    ) {
        let source = Utf8Path::new(&directories.join("/")).join("start.md");
        let target = segments.join("/");
        let source_depth = isize::try_from(directories.len()).expect("fixture depth fits in isize");
        // A named segment adds one level, a parent removes one, and dot and
        // empty segments keep the current depth. Even a later recovery cannot
        // excuse a prefix that has already left the checkout.
        let prefix_depths: Vec<_> = segments.iter().scan(source_depth, |depth, segment| {
            *depth += match segment.as_str() {
                ".." => -1,
                "." | "" => 0,
                _ => 1,
            };
            Some(*depth)
        }).collect();
        let in_bounds = prefix_depths.iter().all(|depth| *depth >= 0);

        let resolved = resolve(&source, &target);
        prop_assert_eq!(resolved.is_some(), in_bounds, "{} from {}", target, source);
        if let Some(normalized) = resolved {
            let expected_depth = prefix_depths.last().copied().unwrap_or(source_depth);
            let parts = normalized.split('/').filter(|part| !part.is_empty()).count();
            prop_assert_eq!(isize::try_from(parts).ok(), Some(expected_depth));
            prop_assert!(Utf8Path::new(&normalized).is_relative());
            let has_only_names = normalized.split('/').all(|part|
                !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase())
            );
            prop_assert!(normalized.is_empty() || has_only_names);
        }
    }

    #[test]
    fn colliding_heading_bases_each_add_one_unique_anchor(
        headings in prop::collection::vec(prop_oneof![
            Just("notes".to_owned()),
            (1_u8..6).prop_map(|suffix| format!("notes-{suffix}")),
        ], 1..25),
    ) {
        let mut contents = String::new();
        let mut previous = HashSet::new();
        for (index, heading) in headings.iter().enumerate() {
            contents.push_str("## ");
            contents.push_str(heading);
            contents.push('\n');
            let anchors = MarkdownDocument(&contents).anchors();

            prop_assert_eq!(anchors.len(), index + 1);
            prop_assert!(previous.is_subset(&anchors));
            if !previous.contains(heading) {
                // A generated suffix can already occupy a later heading's
                // base. Only an unclaimed base must be assigned unchanged.
                prop_assert!(anchors.contains(heading));
            }
            previous = anchors;
        }
    }
}
