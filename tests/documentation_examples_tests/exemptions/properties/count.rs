//! Property test for top-level-only counting of ignored fences.
//!
//! Generated sources combine random fence lengths, backticks and tildes,
//! nested blocks, shorter closers and indentation. A simple reference scanner
//! counts only top-level ignored fences for comparison with the production
//! `ignored_fence_count`; a companion property checks the same count when the
//! lines are Rustdoc comments and that ordinary comments contribute none.

use proptest::prelude::*;

use super::{
    super::{Source, ignored_fence_count, ignored_rustdoc_fence_count},
    reference::reference_ignored_fence_count,
};

/// Top-level info strings paired with whether they name ignored Rust fences.
const TOP_LEVEL_INFOS: &[(&str, bool)] = &[
    ("rust,ignore", true),
    ("rust ignore", true),
    ("rust\tignore", true),
    ("ignore", true),
    ("rust,no_run,ignore", true),
    ("rust,{.example},ignore", true),
    ("rust,(note),ignore", true),
    ("rust,no_run", false),
    ("rust", false),
    ("text", false),
    ("text,ignore", false),
    ("rust,ignore,custom", false),
    ("(note)", false),
];

/// Lines outside any fence that are not themselves fence openers.
const TOP_LEVEL_PROSE: &[&str] = &[
    "Intro prose",
    "",
    "    ```rust,ignore",
    "  Indented prose",
    "``rust,ignore",
    "```rust,ignore`",
    "Text with ```rust,ignore inline",
];

/// Lines emitted inside a fenced block.
const BODY_PROSE: &[&str] = &[
    "Body prose",
    "",
    "    indented body",
    "    ```",
    "Inline ```rust,ignore text",
];

/// Info strings used by generated nested and fake openings.
const NESTED_INFOS: &[&str] = &["rust,ignore", "rust ignore", "ignore", "rust,no_run"];

/// A run of one fence marker character.
fn fence_marker(marker: char, length: usize) -> String { marker.to_string().repeat(length) }

/// The marker opposite `marker`.
const fn other_marker(marker: char) -> char { if marker == '`' { '~' } else { '`' } }

/// One generated top-level block: prose or a closed fence with its expectation.
#[derive(Debug)]
enum Segment {
    Prose(&'static str),
    Fence { lines: Vec<String>, ignored: bool },
}

/// The generated shape of a top-level fence before rendering.
#[derive(Debug)]
struct FencePlan {
    marker: char,
    length: usize,
    info: &'static str,
    ignored: bool,
    opening_indent: usize,
    closing_indent: usize,
    closing_length: usize,
    trailing_spaces: usize,
    body: Vec<Vec<String>>,
}

impl FencePlan {
    /// Render the opening line of this block.
    fn open_line(&self) -> String {
        format!(
            "{}{}{}",
            " ".repeat(self.opening_indent),
            fence_marker(self.marker, self.length),
            self.info
        )
    }

    /// Render the closing line of this block.
    fn close_line(&self) -> String {
        format!(
            "{}{}{}",
            " ".repeat(self.closing_indent),
            fence_marker(self.marker, self.closing_length),
            " ".repeat(self.trailing_spaces)
        )
    }
}

/// Render a top-level block into its Markdown lines and expected flag.
fn render_top_level_fence(plan: FencePlan) -> Segment {
    let opening = plan.open_line();
    let closing = plan.close_line();
    let ignored = plan.ignored;
    let mut lines = vec![opening];
    for item in plan.body {
        lines.extend(item);
    }
    lines.push(closing);
    Segment::Fence { lines, ignored }
}

/// A marker choice for generated lines.
fn marker_strategy() -> impl Strategy<Value = char> { prop_oneof![Just('`'), Just('~')] }

/// A line of prose inside an active fence.
fn body_prose_line() -> impl Strategy<Value = Vec<String>> {
    prop::sample::select(BODY_PROSE).prop_map(|line| vec![line.to_owned()])
}

/// Compute a shorter closing-fence length below `outer_length`.
fn shorter_length(outer_length: usize, requested: usize) -> usize {
    requested.min(outer_length.saturating_sub(1))
}

/// A bare marker run too short to close the enclosing fence.
fn shorter_closer(marker: char, length: usize) -> impl Strategy<Value = Vec<String>> {
    (3usize..=6, 0usize..=3).prop_map(move |(requested, indent)| {
        let closer_length = shorter_length(length, requested);
        vec![format!(
            "{}{}",
            " ".repeat(indent),
            fence_marker(marker, closer_length)
        )]
    })
}

/// Compute a safe nested marker and length that cannot close the outer fence.
fn nested_shape(
    outer_marker: char,
    outer_length: usize,
    prefer_same: bool,
    requested: usize,
) -> (char, usize) {
    if prefer_same && outer_length > 3 {
        let shorter = requested.min(outer_length - 1);
        (outer_marker, shorter)
    } else {
        (other_marker(outer_marker), requested)
    }
}

/// A nested fenced block whose closer cannot end the outer fence.
fn nested_block(outer_marker: char, outer_length: usize) -> impl Strategy<Value = Vec<String>> {
    (
        any::<bool>(),
        3usize..=6,
        prop::sample::select(NESTED_INFOS),
        0usize..=3,
        0usize..=3,
        prop::collection::vec(prop::sample::select(BODY_PROSE), 0..=2),
    )
        .prop_map(
            move |(prefer_same, requested, info, opening_indent, closing_indent, inner)| {
                let (marker, length) =
                    nested_shape(outer_marker, outer_length, prefer_same, requested);
                let mut lines = vec![format!(
                    "{}{}{}",
                    " ".repeat(opening_indent),
                    fence_marker(marker, length),
                    info
                )];
                for line in inner {
                    lines.push(line.to_owned());
                }
                lines.push(format!(
                    "{}{}",
                    " ".repeat(closing_indent),
                    fence_marker(marker, length)
                ));
                lines
            },
        )
}

/// An ignored-looking opening line inside the outer fence, without a closer.
fn fake_opener(outer_marker: char) -> impl Strategy<Value = Vec<String>> {
    (
        prop_oneof![Just(outer_marker), Just(other_marker(outer_marker))],
        3usize..=6,
        prop::sample::select(NESTED_INFOS),
        0usize..=3,
    )
        .prop_map(|(marker, length, info, indent)| {
            vec![format!(
                "{}{}{}",
                " ".repeat(indent),
                fence_marker(marker, length),
                info
            )]
        })
}

/// One generated line group inside a top-level fence.
fn body_item(marker: char, length: usize) -> impl Strategy<Value = Vec<String>> {
    prop_oneof![
        body_prose_line(),
        nested_block(marker, length),
        shorter_closer(marker, length),
        fake_opener(marker),
    ]
}

/// A closed top-level fence with generated body content.
fn top_level_fence() -> impl Strategy<Value = Segment> {
    (
        marker_strategy(),
        3usize..=6,
        prop::sample::select(TOP_LEVEL_INFOS),
    )
        .prop_flat_map(|(marker, length, (info, ignored))| {
            let body_strategy = prop::collection::vec(body_item(marker, length), 0..=4);
            (
                0usize..=3,
                0usize..=3,
                length..=6,
                0usize..=2,
                body_strategy,
            )
                .prop_map(
                    move |(
                        opening_indent,
                        closing_indent,
                        closing_length,
                        trailing_spaces,
                        body,
                    )| {
                        FencePlan {
                            marker,
                            length,
                            info,
                            ignored,
                            opening_indent,
                            closing_indent,
                            closing_length,
                            trailing_spaces,
                            body,
                        }
                    },
                )
        })
        .prop_map(render_top_level_fence)
}

/// One top-level segment of a generated Markdown document.
fn segment() -> impl Strategy<Value = Segment> {
    prop_oneof![
        prop::sample::select(TOP_LEVEL_PROSE).prop_map(Segment::Prose),
        top_level_fence(),
    ]
}

/// Render generated segments and count the top-level ignored blocks.
fn render_segments(segments: Vec<Segment>) -> (String, usize) {
    let mut source = String::new();
    let mut expected = 0;
    for segment in segments {
        match segment {
            Segment::Prose(line) => {
                source.push_str(line);
                source.push('\n');
            }
            Segment::Fence { lines, ignored } => {
                for line in lines {
                    source.push_str(&line);
                    source.push('\n');
                }
                expected += usize::from(ignored);
            }
        }
    }
    (source, expected)
}

/// Generated Markdown and its expected top-level ignored-fence count.
fn markdown_cases() -> impl Strategy<Value = (String, usize)> {
    prop::collection::vec(segment(), 1..=8).prop_map(render_segments)
}

/// Prefix every line of `source` with `prefix`, keeping the line breaks.
fn prefixed_lines(source: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        out.push_str(prefix);
        out.push_str(line);
        out.push('\n');
    }
    out
}

proptest! {
    #[test]
    fn ignored_fence_count_matches_the_reference_scanner((source, expected) in markdown_cases()) {
        let actual = ignored_fence_count(Source(&source));
        let reference = reference_ignored_fence_count(&source);

        prop_assert_eq!(actual, expected, "generated source:\n{}", source);
        prop_assert_eq!(reference, expected, "reference scanner drifted:\n{}", source);
    }

    #[test]
    fn rustdoc_fence_count_matches_markdown_fences((source, expected) in markdown_cases()) {
        let docs = prefixed_lines(&source, "/// ");
        let comments = prefixed_lines(&source, "// ");

        prop_assert_eq!(ignored_rustdoc_fence_count(Source(&docs)), expected);
        prop_assert_eq!(ignored_rustdoc_fence_count(Source(&comments)), 0);
    }
}
