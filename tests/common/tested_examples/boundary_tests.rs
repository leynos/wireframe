//! Boundary tests for examples contained in a list item.
//!
//! CommonMark ends a list item at a dedent, so a marked fence inside the item
//! cannot outlive it. These cases pin the accepted shapes and the boundary
//! diagnostics that keep a contained example from absorbing later content.

use rstest::rstest;

use super::parse;

/// Which contained-example boundary a case exercises.
#[derive(Clone, Copy)]
enum BoundaryCase {
    /// A closing fence that dedents below the item.
    DedentedClose,
    /// A nested item whose inner column must not linger.
    NestedItem,
    /// A nested item whose inner column dedents with no blank line.
    NestedItemNoBlank,
    /// A `#tag` line is paragraph text, not a heading that ends the item.
    HashTagContinuation,
    /// A non-empty bullet may interrupt a paragraph.
    BulletInterruptsParagraph,
    /// A marker whose padding widens the content column.
    PaddedColumn,
}

/// Return the fixture source for a boundary case.
fn boundary_source(case: BoundaryCase) -> &'static str {
    match case {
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
        BoundaryCase::HashTagContinuation => concat!(
            "- item\n",
            "#tag\n",
            "\n",
            "  <!-- tested-example: guide-001 -->\n",
            "  ```text\n",
            "body\n",
            "```\n",
        ),
        BoundaryCase::BulletInterruptsParagraph => concat!(
            "Intro\n",
            "- first\n",
            "\n",
            "  <!-- tested-example: guide-001 -->\n",
            "  ```text\n",
            "  text\n",
            "outside\n",
            "\n",
            "1. An example:\n",
            "\n",
            "    ```rust\n",
            "    fn main() { let x: u8 = \"wrong\"; }\n",
            "    ```\n",
            "\n",
            "```rust\n",
            "fn main() { let y: u8 = \"wrong\"; }\n",
            "```\n",
        ),
        BoundaryCase::PaddedColumn => concat!(
            "-  item\n",
            "\n",
            "   <!-- tested-example: guide-001 -->\n",
            "   ```rust\n",
            "  fn body() {}\n",
        ),
    }
}

/// A contained example ends where its list item ends.
///
/// CommonMark ends the item at a dedent, so an example reaching the boundary
/// without its closing fence is unterminated.
#[rstest]
#[case::dedented_close(BoundaryCase::DedentedClose, 4)]
#[case::nested_item(BoundaryCase::NestedItem, 6)]
#[case::nested_item_no_blank(BoundaryCase::NestedItemNoBlank, 4)]
#[case::hash_tag_continuation(BoundaryCase::HashTagContinuation, 5)]
#[case::bullet_interrupts_paragraph(BoundaryCase::BulletInterruptsParagraph, 5)]
#[case::padded_column(BoundaryCase::PaddedColumn, 4)]
fn a_contained_example_ends_where_its_item_ends(#[case] case: BoundaryCase, #[case] line: usize) {
    let source = boundary_source(case);

    let error = parse(source).expect_err("the item boundary ends the example");

    assert_eq!(
        error,
        format!("guide.md:{line}: tested example `guide-001` has an unterminated fence")
    );
}
