//! Select Markdown prose for link and heading validation.
//!
//! Use the example loader's fence and list rules so that example bodies cannot
//! masquerade as prose. The link audit also ignores delimited inline code.

use crate::tested_examples::{
    parsing::{
        Fence,
        SourceLine,
        container::indentation_width,
        dedents_below,
        enclosing_column,
        is_closing_fence,
        next_paragraph_state,
        opening_fence,
        track_list_items,
    },
    types::ListItem,
};

/// A fence belongs either to the document or to a particular list item.
#[derive(Clone, Copy)]
struct FencedBlock {
    delimiter: Fence,
    list_column: Option<usize>,
}

/// Carry the fences and list items that are open at the next line.
pub(super) struct FenceWalk {
    fence: Option<FencedBlock>,
    list_items: Vec<ListItem>,
    after_blank: bool,
    paragraph_open: bool,
}

impl FenceWalk {
    /// Start before the first line, where a list item can open a block.
    pub(super) fn new() -> Self {
        Self {
            fence: None,
            list_items: Vec::new(),
            after_blank: true,
            paragraph_open: false,
        }
    }

    /// Classify one line, taking into account the block that contains it.
    /// For example, a fence inside a list stops at the first item dedent.
    pub(super) fn is_prose(&mut self, line: &str) -> bool {
        let source = SourceLine::new(line);
        if let Some(block) = self.fence.filter(|block| block.contains(source)) {
            let content = at_list_content(source, block.list_column);
            self.fence = (!is_closing_fence(content, block.delimiter)).then_some(block);
            return false;
        }

        track_list_items(
            &mut self.list_items,
            source,
            self.after_blank,
            self.paragraph_open,
        );
        let list_column = enclosing_column(&self.list_items, source);
        self.fence =
            opening_fence(at_list_content(source, list_column)).map(|delimiter| FencedBlock {
                delimiter,
                list_column,
            });
        // A fence is a block boundary even when a dedent closes it implicitly.
        self.after_blank = self.fence.is_some() || line.trim().is_empty();
        self.paragraph_open = self.fence.is_none()
            && next_paragraph_state(source, self.paragraph_open, &self.list_items);
        self.fence.is_none()
    }
}

impl FencedBlock {
    /// Keep top-level fences and lines that have stayed in the opening item.
    fn contains(self, line: SourceLine<'_>) -> bool {
        self.list_column
            .is_none_or(|column| !dedents_below(line, column))
    }
}

/// Interpret the fence's indentation relative to its containing item.
/// For example, four list-padding spaces leave a fence at content column zero.
fn at_list_content(line: SourceLine<'_>, list_column: Option<usize>) -> SourceLine<'_> {
    let Some(column) = list_column else {
        return line;
    };
    if indentation_width(line).saturating_sub(column) <= 3 {
        // The fence predicates accept up to three relative columns. Drop the
        // valid padding after checking its visual width, including tab stops.
        return SourceLine::new(line.text().trim_start_matches([' ', '\t']));
    }
    line
}

/// Remove fenced blocks and inline code from the prose of a document.
/// For example, matching backticks can span two lines of the same paragraph.
pub(super) fn without_code(markdown: &str) -> String {
    let mut walk = FenceWalk::new();
    let mut prose = String::new();
    let mut paragraph = String::new();
    for line in markdown.lines() {
        let is_prose = walk.is_prose(line);
        if walk.paragraph_open {
            paragraph.push_str(line);
            paragraph.push('\n');
            continue;
        }

        append_without_code_spans(&paragraph, &mut prose);
        paragraph.clear();
        if is_prose {
            append_without_code_spans(line, &mut prose);
            prose.push('\n');
        }
    }
    append_without_code_spans(&paragraph, &mut prose);
    prose
}

/// One maximal backtick run, with the text on both sides.
struct BacktickRun<'a> {
    before: &'a str,
    width: usize,
    after: &'a str,
}

impl<'a> BacktickRun<'a> {
    /// Split at the first maximal run. For example, a double backtick has width two.
    fn first(text: &'a str) -> Option<Self> {
        let (before, following) = text.split_once('`')?;
        let after = following.trim_start_matches('`');
        let width = following.len() - after.len() + 1;
        Some(Self {
            before,
            width,
            after,
        })
    }

    /// Append the prefix and any escaped backtick, returning the opener width.
    fn append_opener_prefix(&self, prose: &mut String) -> usize {
        prose.push_str(self.before);
        let escapes = self
            .before
            .bytes()
            .rev()
            .take_while(|byte| *byte == b'\\')
            .count()
            & 1;
        prose.extend(std::iter::repeat_n('`', escapes));
        self.width - escapes
    }

    /// Find the first complete matching run. Backslashes in code are literal.
    fn after_matching_run(&self, opener_width: usize) -> Option<&'a str> {
        let mut remaining = self.after;
        while let Some(candidate) = Self::first(remaining) {
            if candidate.width == opener_width {
                return Some(candidate.after);
            }
            remaining = candidate.after;
        }
        None
    }
}

/// Append the block's prose, retaining every unmatched delimiter and its text.
/// For example, an unmatched backtick cannot hide a following Markdown link.
fn append_without_code_spans(mut block: &str, prose: &mut String) {
    while let Some(run) = BacktickRun::first(block) {
        let opener_width = run.append_opener_prefix(prose);
        block = run.after;
        if opener_width == 0 {
            continue;
        }
        if let Some(after_code) = run.after_matching_run(opener_width) {
            // Keep punctuation on opposite sides of a span from forming a token.
            prose.push(' ');
            block = after_code;
        } else {
            prose.extend(std::iter::repeat_n('`', opener_width));
        }
    }
    prose.push_str(block);
}
