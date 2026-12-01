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
        "- An example:\n\n",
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

/// Which accepted shape a positive case exercises.
#[derive(Clone, Copy)]
enum AcceptedShape {
    /// A thematic break that outranks a list marker.
    ThematicBreak,
    /// Marker padding beyond four spaces, which CommonMark reads as code.
    WidePadding,
    /// A sibling list whose marker replaces the previous item.
    SiblingList,
    /// An ATX heading that ends the list before the fence.
    HeadingEndsList,
}

/// Accepted shapes still load exactly one example.
///
/// A thematic break opens no item, and padding beyond four spaces keeps the
/// item's content at column two; both leave the marked fence scanned.
#[rstest]
#[case::thematic_break(AcceptedShape::ThematicBreak)]
#[case::wide_padding(AcceptedShape::WidePadding)]
#[case::sibling_list(AcceptedShape::SiblingList)]
#[case::heading_ends_list(AcceptedShape::HeadingEndsList)]
fn accepted_container_shapes_load_one_example(#[case] shape: AcceptedShape) {
    let source = match shape {
        AcceptedShape::ThematicBreak => concat!(
            "- - -\n",
            "\n",
            "<!-- tested-example: guide-001 -->\n",
            "```rust\n",
            "fn body() {}\n",
            "\n",
            "fn more() {}\n",
            "```\n",
        ),
        AcceptedShape::SiblingList => concat!(
            "- first\n",
            "\n",
            "1. second\n",
            "\n",
            "  <!-- tested-example: guide-001 -->\n",
            "  ```text\n",
            "body\n",
            "```\n",
        ),
        AcceptedShape::HeadingEndsList => concat!(
            "- item\n",
            "\n",
            "# Heading\n",
            "\n",
            "<!-- tested-example: guide-001 -->\n",
            "```text\n",
            "body\n",
            "```\n",
        ),
        AcceptedShape::WidePadding => concat!(
            "-     item\n",
            "\n",
            "  <!-- tested-example: guide-001 -->\n",
            "  ```rust\n",
            "  fn body() {}\n",
            "  ```\n",
            "\n",
            "after\n",
        ),
    };

    let parsed = parse(source).expect("the fence is an accepted example");

    assert_eq!(parsed.examples.len(), 1);
}

/// Which shape of a contained example a boundary case exercises.
#[derive(Clone, Copy)]
enum BoundaryCase {
    /// A closing fence that dedents below the item.
    DedentedClose,
    /// A nested item whose inner column must not linger.
    NestedItem,
    /// A nested item whose inner column dedents with no blank line.
    NestedItemNoBlank,
    /// A marker whose padding widens the content column.
    PaddedColumn,
}

/// A contained example ends where its list item ends.
///
/// CommonMark ends the item at a dedent, so a contained example that reaches
/// the boundary without its closing fence is unterminated. Each case pins one
/// edge of that rule.
#[rstest]
#[case::dedented_close(BoundaryCase::DedentedClose, 4)]
#[case::nested_item(BoundaryCase::NestedItem, 6)]
#[case::nested_item_no_blank(BoundaryCase::NestedItemNoBlank, 4)]
#[case::padded_column(BoundaryCase::PaddedColumn, 4)]
fn a_contained_example_ends_where_its_item_ends(#[case] case: BoundaryCase, #[case] line: usize) {
    let source = match case {
        BoundaryCase::DedentedClose => concat!(
            "- item\n",
            "\n",
            "  <!-- tested-example: guide-001 -->\n",
            "  ```rust\n",
            "  fn body() {}\n",
            "```\n",
        ),
        BoundaryCase::NestedItem => concat!(
            "- outer\n",
            "\n",
            "  - inner\n",
            "\n",
            "  <!-- tested-example: guide-001 -->\n",
            "  ```rust\n",
            "  fn body() {}\n",
            "outside\n",
        ),
        BoundaryCase::NestedItemNoBlank => concat!(
            "- outer\n",
            "  - inner\n",
            "  <!-- tested-example: guide-001 -->\n",
            "  ```rust\n",
            "  fn body() {}\n",
            "outside\n",
        ),
        BoundaryCase::PaddedColumn => concat!(
            "-  item\n",
            "\n",
            "   <!-- tested-example: guide-001 -->\n",
            "   ```rust\n",
            "  fn body() {}\n",
        ),
    };

    let error = parse(source).expect_err("the item boundary ends the example");

    assert_eq!(
        error,
        format!("guide.md:{line}: tested example `guide-001` has an unterminated fence")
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
