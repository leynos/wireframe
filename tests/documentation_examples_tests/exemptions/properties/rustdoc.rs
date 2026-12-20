//! Property test for Rustdoc fence counting over generated source.
//!
//! The Rustdoc scanner tracks documentation groups, nested block comments,
//! literal skipping and item boundaries. Concatenating fragments whose
//! expected ignored-fence counts are known exercises those transitions in
//! combination and compares `ignored_rustdoc_fence_count` with their
//! independent sum.

use proptest::prelude::*;

use super::super::{Source, ignored_rustdoc_fence_count};

/// A generated Rust source fragment and the ignored fences it contributes.
type Fragment = (&'static str, usize);

/// Doc-comment forms that each carry fenced ignored Rust examples.
const DOC_FRAGMENTS: &[Fragment] = &[
    (
        concat!(
            "/// ```rust,ignore\n",
            "/// let value = 1;\n",
            "/// ```\n",
            "fn outer_line() {}\n",
        ),
        1,
    ),
    (
        concat!(
            "//! ```rust,ignore\n",
            "//! let value = 1;\n",
            "//! ```\n",
            "fn inner_line() {}\n",
        ),
        1,
    ),
    (
        concat!(
            "/**\n",
            " * ```rust,ignore\n",
            " * let value = 1;\n",
            " * ```\n",
            " */\n",
            "fn outer_block() {}\n",
        ),
        1,
    ),
    (
        concat!(
            "/*!\n",
            "```rust,ignore\n",
            "let value = 1;\n",
            "```\n",
            "*/\n",
            "fn inner_block() {}\n",
        ),
        1,
    ),
    (
        concat!(
            "/**\n",
            " * ```rust,ignore\n",
            " * let value = 1;\n",
            " * ```\n",
            " * ```rust,ignore\n",
            " * let other = 2;\n",
            " * ```\n",
            " */\n",
            "fn two_outer_blocks() {}\n",
        ),
        2,
    ),
];

/// Hidden or ordinary forms whose fence-looking text must not count.
const HIDDEN_FRAGMENTS: &[Fragment] = &[
    (
        concat!(
            "// ```rust,ignore\n",
            "// let value = 1;\n",
            "fn ordinary_line() {}\n",
        ),
        0,
    ),
    (
        concat!(
            "/* outer /* inner */\n",
            "/// ```rust,ignore\n",
            "/// let value = 1;\n",
            "/// ```\n",
            "*/\n",
            "fn ordinary_nested_block() {}\n",
        ),
        0,
    ),
    (
        concat!(
            "/* outer /** nested doc marker */\n",
            "/// ```rust,ignore\n",
            "/// let value = 1;\n",
            "/// ```\n",
            "*/\n",
            "fn ordinary_nested_doc_markers() {}\n",
        ),
        0,
    ),
    (
        concat!(
            "let _ = \"/// ```rust,ignore\";\n",
            "let _ = \"/** ```rust,ignore */\";\n",
            "fn normal_string() {}\n",
        ),
        0,
    ),
    (
        concat!(
            "let _ = r#\"/// ```rust,ignore\n",
            "/**\n",
            "```\n",
            "*/\"#;\n",
            "fn raw_string() {}\n",
        ),
        0,
    ),
    (
        concat!(
            "let _ = b\"/// ```rust,ignore\";\n",
            "fn byte_string() {}\n",
        ),
        0,
    ),
    (
        concat!("let _ = '\"'; let _ = '\\'';\n", "fn char_literals() {}\n",),
        0,
    ),
];

/// Item-boundary fragments that exercise the scanner's document reset.
const BOUNDARY_FRAGMENTS: &[Fragment] = &[
    (
        concat!(
            "/// ```text\n",
            "/// An unclosed text fence.\n",
            "fn first_item() {}\n",
            "\n",
            "/// ```rust,ignore\n",
            "/// omitted_example();\n",
            "/// ```\n",
            "fn second_item() {}\n",
        ),
        1,
    ),
    (
        concat!(
            "/// ```rust,ignore\n",
            "/// An unclosed ignored fence.\n",
            "fn closed_first_item() {}\n",
            "/// ```\n",
            "/// ```rust,ignore\n",
            "/// second_example();\n",
            "/// ```\n",
            "fn after_boundary() {}\n",
        ),
        1,
    ),
];

/// A fragment selected from any generated category.
fn any_fragment() -> impl Strategy<Value = Fragment> {
    prop_oneof![
        prop::sample::select(DOC_FRAGMENTS),
        prop::sample::select(HIDDEN_FRAGMENTS),
        prop::sample::select(BOUNDARY_FRAGMENTS),
    ]
}

/// Generated source and its independent expected ignored-fence count.
fn rustdoc_source() -> impl Strategy<Value = (String, usize)> {
    (
        prop::sample::select(DOC_FRAGMENTS),
        prop::sample::select(HIDDEN_FRAGMENTS),
        prop::sample::select(BOUNDARY_FRAGMENTS),
        prop::collection::vec(any_fragment(), 0..=3),
    )
        .prop_map(|(doc, hidden, boundary, extras)| {
            let mut source = String::new();
            let mut expected = 0;
            for (fragment, count) in [doc, hidden, boundary].into_iter().chain(extras) {
                source.push_str(fragment);
                expected += count;
            }
            (source, expected)
        })
}

proptest! {
    #[test]
    fn rustdoc_counter_matches_generated_fragment_sum((source, expected) in rustdoc_source()) {
        let actual = ignored_rustdoc_fence_count(Source(&source));

        prop_assert_eq!(actual, expected, "generated source:\n{}", source);
    }
}

#[test]
fn every_fragment_matches_its_recorded_count() {
    for (fragment, expected) in DOC_FRAGMENTS
        .iter()
        .chain(HIDDEN_FRAGMENTS)
        .chain(BOUNDARY_FRAGMENTS)
    {
        assert_eq!(
            ignored_rustdoc_fence_count(Source(fragment)),
            *expected,
            "fragment:\n{fragment}"
        );
    }
}
