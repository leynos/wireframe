//! Boundary tests for examples contained in a list item.
//!
//! CommonMark ends a list item at a dedent, so a marked fence inside the item
//! cannot outlive it. These cases pin the accepted shapes and the boundary
//! diagnostics that keep a contained example from absorbing later content.

use proptest::prelude::*;
use rstest::rstest;

use super::{SourceLine, interrupts_paragraph, next_paragraph_state, parse};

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

proptest! {
    /// A fence inside a list item that dedents before its close never loads.
    ///
    /// The item column comes from the marker and its padding; the marker
    /// comment and fence sit at that column. A body line below the column ends
    /// the item, so the loader must report the container problem or the
    /// unterminated fence rather than accept the document.
    #[test]
    fn a_contained_fence_that_dedents_fails_closed(
        marker in prop_oneof![Just("-"), Just("+"), Just("*"), Just("1."), Just("1)")],
        padding in 1usize..5,
        body_indent in 0usize..6,
        use_tilde in any::<bool>(),
    ) {
        let column = marker.len() + padding;
        let fence_char = if use_tilde { '~' } else { '`' };
        let fence = fence_char.to_string().repeat(3);
        let indent = " ".repeat(column);
        let marker_padding = " ".repeat(padding);
        let body = format!("{}fn main() {{}}", " ".repeat(body_indent));
        let source = format!(
            "{marker}{marker_padding}item\n\n{indent}<!-- tested-example: guide-001 -->\n{indent}{fence}rust\n{body}\n"
        );

        let error = parse(&source).expect_err("a contained fence that dedents must fail");
        prop_assert!(error.starts_with("guide.md:"), "unexpected diagnostic: {}", error);
        prop_assert!(
            error.contains("not scanned") || error.contains("has an unterminated fence"),
            "unexpected diagnostic: {}",
            error
        );
    }

    /// A top-level fence after the item ends still loads.
    #[test]
    fn a_top_level_fence_after_a_list_item_dedent_loads(
        marker in prop_oneof![Just("-"), Just("+"), Just("*"), Just("1.")],
        padding in 1usize..5,
        prose in "[A-Za-z][A-Za-z ]{0,20}",
    ) {
        let marker_padding = " ".repeat(padding);
        let source = format!(
            "{prose}\n\n{marker}{marker_padding}item\n\n<!-- tested-example: guide-001 -->\n```rust\nfn main() {{}}\n```\n"
        );

        prop_assert!(parse(&source).is_ok(), "top-level fence should load: {}", source);
    }

    /// A blank line, block start or Setext underline closes an open paragraph.
    #[test]
    fn paragraph_state_follows_block_boundaries(prose in "[A-Za-z][A-Za-z ]{0,20}") {
        let heading = format!("# {}", prose);
        prop_assert!(!next_paragraph_state(SourceLine::new(""), true, &[]));
        prop_assert!(!next_paragraph_state(SourceLine::new(&heading), true, &[]));
        prop_assert!(!next_paragraph_state(SourceLine::new("```"), true, &[]));
        prop_assert!(!next_paragraph_state(SourceLine::new("> quote"), true, &[]));
        prop_assert!(next_paragraph_state(SourceLine::new(prose.as_str()), true, &[]));
    }

    /// Only a non-empty bullet or an ordered list at 1 interrupts a paragraph.
    #[test]
    fn only_non_empty_bullets_or_one_interrupt(
        space in " {0,3}",
        bullet in prop_oneof![Just('-'), Just('+'), Just('*')],
        text in "[A-Za-z]{1,10}",
    ) {
        let bullet_item = format!("{}{} {}", space, bullet, text);
        let one_item = format!("{}1. {}", space, text);
        let two_item = format!("{}2. {}", space, text);
        let empty_item = format!("{}{} ", space, bullet);
        prop_assert!(interrupts_paragraph(SourceLine::new(&bullet_item)));
        prop_assert!(interrupts_paragraph(SourceLine::new(&one_item)));
        prop_assert!(!interrupts_paragraph(SourceLine::new(&two_item)));
        prop_assert!(!interrupts_paragraph(SourceLine::new(&empty_item)));
    }
}
