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
    /// An autolink is paragraph text, not an HTML block that ends the item.
    AutolinkContinuation,
    /// After a heading, an ordered list may start above 1.
    OrderedAfterHeading,
    /// A Setext underline ends the paragraph, so `2.` may start a list.
    SetextHeading,
    /// A marker whose padding widens the content column.
    PaddedColumn,
}

const DEDENTED_CLOSE: &str = concat!(
    "- item\n",
    "\n",
    "  <!-- tested-example: guide-001 -->\n",
    "  ```rust\n",
    "  fn body() {}\n",
    "```\n",
);

const NESTED_ITEM: &str = concat!(
    "- outer\n",
    "\n",
    "  - inner\n",
    "\n",
    "  <!-- tested-example: guide-001 -->\n",
    "  ```rust\n",
    "  fn body() {}\n",
    "outside\n",
);

const NESTED_ITEM_NO_BLANK: &str = concat!(
    "- outer\n",
    "  - inner\n",
    "  <!-- tested-example: guide-001 -->\n",
    "  ```rust\n",
    "  fn body() {}\n",
    "outside\n",
);

const HASH_TAG_CONTINUATION: &str = concat!(
    "- item\n",
    "#tag\n",
    "\n",
    "  <!-- tested-example: guide-001 -->\n",
    "  ```text\n",
    "body\n",
    "```\n",
);

const BULLET_INTERRUPTS_PARAGRAPH: &str = concat!(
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
);

const AUTOLINK_CONTINUATION: &str = concat!(
    "- first\n",
    "<https://example.com>\n",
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
);

const PADDED_COLUMN: &str = concat!(
    "-  item\n",
    "\n",
    "   <!-- tested-example: guide-001 -->\n",
    "   ```rust\n",
    "  fn body() {}\n",
);

const ORDERED_AFTER_HEADING: &str = concat!(
    "# Heading\n",
    "2. An item:\n",
    "\n",
    "   <!-- tested-example: guide-001 -->\n",
    "   ```text\n",
    "   text\n",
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
);

const SETEXT_HEADING: &str = concat!(
    "Heading\n",
    "=======\n",
    "2. An item:\n",
    "\n",
    "   <!-- tested-example: guide-001 -->\n",
    "   ```text\n",
    "   text\n",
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
);

/// Return the fixture source for a boundary case.
fn boundary_source(case: BoundaryCase) -> &'static str {
    match case {
        BoundaryCase::DedentedClose => DEDENTED_CLOSE,
        BoundaryCase::NestedItem => NESTED_ITEM,
        BoundaryCase::NestedItemNoBlank => NESTED_ITEM_NO_BLANK,
        BoundaryCase::HashTagContinuation => HASH_TAG_CONTINUATION,
        BoundaryCase::BulletInterruptsParagraph => BULLET_INTERRUPTS_PARAGRAPH,
        BoundaryCase::AutolinkContinuation => AUTOLINK_CONTINUATION,
        BoundaryCase::OrderedAfterHeading => ORDERED_AFTER_HEADING,
        BoundaryCase::SetextHeading => SETEXT_HEADING,
        BoundaryCase::PaddedColumn => PADDED_COLUMN,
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
#[case::autolink_continuation(BoundaryCase::AutolinkContinuation, 5)]
#[case::ordered_after_heading(BoundaryCase::OrderedAfterHeading, 5)]
#[case::setext_heading(BoundaryCase::SetextHeading, 6)]
#[case::padded_column(BoundaryCase::PaddedColumn, 4)]
fn a_contained_example_ends_where_its_item_ends(#[case] case: BoundaryCase, #[case] line: usize) {
    let source = boundary_source(case);

    let error = parse(source).expect_err("the item boundary ends the example");

    assert_eq!(
        error,
        format!("guide.md:{line}: tested example `guide-001` has an unterminated fence")
    );
}
