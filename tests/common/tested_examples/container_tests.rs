//! Tests for the list-container rule that keeps hidden examples out of guides.
//!
//! A fence or marker behind a list marker, a tab or four spaces would be
//! skipped by the top-level walk, so the loader fails closed and names the
//! line. These cases pin the accepted indentation, the rejected prefixes and
//! the diagnostics that tell an author how to recover.

use proptest::prelude::*;
use rstest::rstest;

use super::parse;

/// Diagnostic shared by every container-hidden example.
const CONTAINER_REMEDY: &str = concat!(
    "tested examples inside a list item or indented block are not scanned; ",
    "move the fence out of the list and indent it by at most three spaces"
);

#[rstest]
#[case::list_continuation(
    "Prose.\n\n1. An example:\n\n    ```rust\n    fn main() {}\n    ```\n",
    5
)]
#[case::indented_marker(
    "Prose.\n\n    <!-- tested-example: guide-001 -->\n    ```rust\n    fn main() {}\n    ```\n",
    3
)]
#[case::hidden_fence_after_marker(
    "<!-- tested-example: guide-001 -->\n    ```rust\n    fn main() {}\n    ```\n",
    2
)]
#[case::tab_continuation("\t```rust\n\tfn main() {}\n\t```\n", 1)]
#[case::bullet_fence("- ```rust\n", 1)]
#[case::bullet_marker("- <!-- tested-example: guide-001 -->\n", 1)]
#[case::ordered_fence("10. ```rust\n", 1)]
#[case::quote_then_bullet("> - ```rust\n", 1)]
#[case::bullet_then_quote("- > ```rust\n", 1)]
#[case::deep_quoted_indent("Prose.\n\n>     ```rust\n", 3)]
#[case::tilde_indent("    ~~~rust\n", 1)]
#[case::tilde_bullet("* ~~~rust\n", 1)]
#[case::plus_bullet("+ ```rust\n", 1)]
#[case::paren_ordered("1) ```rust\n", 1)]
fn container_hidden_examples_are_rejected(#[case] source: &str, #[case] line: usize) {
    let error = parse(source).expect_err("a container-hidden example must fail the scan");

    assert_eq!(error, format!("guide.md:{line}: {CONTAINER_REMEDY}"));
}

#[rstest]
#[case::ten_digit_marker("1234567890. ```rust\n")]
#[case::dashes("---\n")]
#[case::stars("***\n")]
#[case::arrow("--> ```rust\n")]
#[case::plain_indented_code("Prose.\n\n    let example = \"plain\";\n")]
fn lines_without_a_hidden_example_are_accepted(#[case] source: &str) {
    parse(source).expect("the line must not be mistaken for a hidden example");
}

#[rstest]
#[case::one_space(" ")]
#[case::two_spaces("  ")]
#[case::three_spaces("   ")]
fn marked_top_level_fences_accept_up_to_three_leading_spaces(#[case] padding: &str) {
    for marker in ['`', '~'] {
        let fence = marker.to_string().repeat(3);
        let source = format!(
            "<!-- tested-example: guide-001 -->\n{padding}{fence}rust\n{padding}fn main() \
             {{}}\n{padding}{fence}\n"
        );
        let parsed = parse(&source).expect("a top-level fence may be indented up to three spaces");
        let expected = format!("{padding}fn main() {{}}\n");
        assert_eq!(parsed.examples.len(), 1);
        assert_eq!(
            parsed
                .examples
                .first()
                .map(|example| example.source.as_str()),
            Some(expected.as_str())
        );
    }
}

#[test]
fn list_continuations_and_example_bodies_keep_their_source() {
    let continuation = concat!(
        "- An example:\n\n",
        "  <!-- tested-example: guide-001 -->\n",
        "  ```rust\n",
        "  fn main() {}\n",
        "  ```\n",
    );
    let parsed = parse(continuation).expect("a two-space continuation is still scanned");
    assert_eq!(
        parsed
            .examples
            .first()
            .map(|example| example.source.as_str()),
        Some("  fn main() {}\n")
    );

    let body = concat!(
        "    ```rust\n",
        "\t<!-- tested-example: inner-001 -->\n",
        "- ```text\n",
        "1. ~~~rust\n",
    );
    let source = format!("<!-- tested-example: guide-001 -->\n```markdown\n{body}```\n");
    let nested = parse(&source).expect("an open example hides later lines from the walk");

    assert_eq!(nested.examples.len(), 1);
    assert_eq!(
        nested
            .examples
            .first()
            .map(|example| example.source.as_str()),
        Some(body)
    );
    assert_eq!(nested.identifiers, vec![("guide-001".to_owned(), 1)]);
}

/// An example inside a list item cannot outlive the item.
///
/// CommonMark ends the item at the first later block that dedents below the
/// item's content column, so the fenced block inside it ends there too. The
/// document ends with a matching `text` fence, which would close the example
/// if the boundary were not detected, so only boundary detection can produce
/// this diagnostic.
#[test]
fn a_list_contained_example_ends_at_the_item_boundary() {
    let source = concat!(
        "- first\n",
        "\n",
        "  <!-- tested-example: sample-001 -->\n",
        "  ```text\n",
        "  text\n",
        "outside\n",
        "\n",
        "1. An example:\n",
        "\n",
        "    ```rust\n",
        "    fn main() {}\n",
        "    ```\n",
        "\n",
        "```text\n",
        "more\n",
        "```\n",
    );

    let error = parse(source).expect_err("the contained example cannot stay open");

    assert_eq!(
        error,
        "guide.md:4: tested example `sample-001` has an unterminated fence"
    );
}

/// A published-style example indented inside a list item still loads.
///
/// Real guides carry list-contained examples with blank lines in their bodies,
/// so the boundary is the dedent, not the blank line itself.
#[test]
fn a_list_indented_example_keeps_its_blank_lines() {
    let source = concat!(
        "1. An example:\n\n",
        "  <!-- tested-example: guide-001 -->\n",
        "  ```rust\n",
        "  fn first() {}\n",
        "\n",
        "  fn second() {}\n",
        "  ```\n",
        "\n",
        "After the list.\n",
    );

    let parsed = parse(source).expect("a list-contained example with blank lines loads");

    assert_eq!(
        parsed
            .examples
            .first()
            .map(|example| example.source.as_str()),
        Some("  fn first() {}\n\n  fn second() {}\n")
    );
}

/// A thematic break outranks a list marker, so it opens no item.
///
/// `- - -` is three dashes with spaces, which CommonMark renders as a break
/// rather than nested items. Treating it as an item would give a later
/// top-level fence a fictitious content column.
#[test]
fn a_thematic_break_does_not_open_a_list_item() {
    let source = concat!(
        "- - -\n",
        "\n",
        "<!-- tested-example: guide-001 -->\n",
        "```rust\n",
        "fn body() {}\n",
        "\n",
        "fn more() {}\n",
        "```\n",
    );

    let parsed = parse(source).expect("a break does not end the example");

    assert_eq!(parsed.examples.len(), 1);
}

/// A closing fence indented less than the item ends the block, not the fence.
///
/// CommonMark ends the item at the dedent, so the block has no closing fence
/// and the example is unterminated rather than silently closed.
#[test]
fn a_dedented_closing_fence_does_not_close_a_contained_example() {
    let source = concat!(
        "- item\n",
        "\n",
        "  <!-- tested-example: guide-001 -->\n",
        "  ```rust\n",
        "  fn body() {}\n",
        "```\n",
    );

    let error = parse(source).expect_err("the dedent ends the item");

    assert_eq!(
        error,
        "guide.md:4: tested example `guide-001` has an unterminated fence"
    );
}

/// A nested item is tracked as a stack, so its inner column does not linger.
#[test]
fn a_nested_item_ends_when_its_outer_item_ends() {
    let source = concat!(
        "- outer\n",
        "\n",
        "  - inner\n",
        "\n",
        "  <!-- tested-example: guide-001 -->\n",
        "  ```rust\n",
        "  fn body() {}\n",
        "outside\n",
    );

    let error = parse(source).expect_err("both items end at the dedent");

    assert_eq!(
        error,
        "guide.md:6: tested example `guide-001` has an unterminated fence"
    );
}

/// The content column includes the marker's padding.
///
/// For `-  item` the content starts at column 3, not column 2, so a body line
/// at column 2 is outside the item and ends the example.
#[test]
fn the_item_column_includes_the_marker_padding() {
    let source = concat!(
        "-  item\n",
        "\n",
        "   <!-- tested-example: guide-001 -->\n",
        "   ```rust\n",
        "  fn body() {}\n",
    );

    let error = parse(source).expect_err("the body line is outside the item");

    assert_eq!(
        error,
        "guide.md:4: tested example `guide-001` has an unterminated fence"
    );
}

/// A valid marker followed by a hidden marker keeps the marker diagnostic.
#[test]
fn a_hidden_marker_after_a_marker_reports_the_marker_adjacency() {
    let source = concat!(
        "<!-- tested-example: guide-001 -->\n",
        "    <!-- tested-example: guide-002 -->\n",
    );

    let error = parse(source).expect_err("the second marker cannot attach to a fence");

    assert_eq!(
        error,
        "guide.md:1: tested-example marker must immediately precede a fence"
    );
}

/// A two-digit ordered marker is a list marker like any other.
#[test]
fn a_two_digit_ordered_continuation_is_rejected() {
    let source = concat!(
        "Prose.\n\n",
        "10. An example:\n\n",
        "    ```rust\n",
        "    fn main() {}\n",
        "    ```\n",
    );

    let error = parse(source).expect_err("a two-digit item hides its fence");

    assert_eq!(error, format!("guide.md:5: {CONTAINER_REMEDY}"));
}

/// A quote marker indented by four spaces is still a hidden container.
#[test]
fn an_indented_quote_marker_hides_the_fence_after_it() {
    let source = "Prose.\n\n    > ```rust\n";

    let error = parse(source).expect_err("the indented quote hides the fence");

    assert_eq!(error, format!("guide.md:3: {CONTAINER_REMEDY}"));
}

/// Strategies for the prefixes the loader treats as a list container.
fn container_prefix() -> impl Strategy<Value = String> {
    prop_oneof![
        (4usize..9).prop_map(|spaces| " ".repeat(spaces)),
        Just("\t".to_owned()),
        "[*+-] ",
        "[1-9][0-9]{0,8}[.)] ",
        "[*+-] > ",
        "> [*+-] ",
    ]
}

proptest! {
    #[test]
    fn container_prefixed_fences_are_rejected_on_their_own_line(
        prefix in container_prefix(),
        fence_length in 3usize..6,
        use_tilde in any::<bool>(),
    ) {
        let marker = if use_tilde { '~' } else { '`' };
        let fence = marker.to_string().repeat(fence_length);
        let source = format!("Prose.\n\n{prefix}{fence}rust\n");

        let error = parse(&source).expect_err("a container-hidden fence must fail the scan");
        prop_assert_eq!(error, format!("guide.md:3: {CONTAINER_REMEDY}"));
    }
}
