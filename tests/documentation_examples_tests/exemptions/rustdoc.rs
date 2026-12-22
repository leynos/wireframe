//! Extract the Markdown lines carried by Rustdoc comments in Rust sources.
//!
//! Both line comments (`///`, `//!`) and block comments (`/**`, `/*!`) are
//! documentation comments, while ordinary comments and string literals are
//! skipped so a fence hidden from Rustdoc cannot bypass the exemption ledger.

use super::{Line, Source, ignored_fence_count_in_lines};

/// Count ignored fences in each Rustdoc document carried by `source`.
pub(super) fn ignored_fence_count(source: Source<'_>) -> usize {
    let mut scanner = Scanner::new(source.0);
    scanner.scan();
    scanner
        .documents
        .iter()
        .map(|document| ignored_fence_count_in_lines(document.iter().copied()))
        .sum()
}

/// A lightweight lexical scan over Rust source that captures doc comments.
struct Scanner<'a> {
    source: &'a str,
    bytes: &'a [u8],
    index: usize,
    documents: Vec<Vec<Line<'a>>>,
    current_doc: Vec<Line<'a>>,
}

impl<'a> Scanner<'a> {
    /// Create a scanner positioned at the start of `source`.
    fn new(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            index: 0,
            documents: Vec::new(),
            current_doc: Vec::new(),
        }
    }

    /// Read the byte at `index`, if it is within the source.
    fn byte(&self, index: usize) -> Option<u8> { self.bytes.get(index).copied() }

    /// Borrow the bytes from `start` to the end of the source.
    fn bytes_from(&self, start: usize) -> &'a [u8] { self.bytes.get(start..).unwrap_or_default() }

    /// Borrow the source text from `start` to the end.
    fn source_from(&self, start: usize) -> Option<&'a str> {
        let source = self.source;
        source.get(start..)
    }

    /// Borrow the source text between `start` and `end`.
    fn source_range(&self, start: usize, end: usize) -> Option<&'a str> {
        let source = self.source;
        source.get(start..end)
    }

    /// Walk the source, collecting Rustdoc comment content and skipping literals.
    fn scan(&mut self) {
        while self.index < self.bytes.len() {
            match self.byte(self.index) {
                Some(b'/') if self.byte(self.index + 1) == Some(b'/') => self.scan_line_comment(),
                Some(b'/') if self.byte(self.index + 1) == Some(b'*') => self.scan_block_comment(),
                Some(b'"') => self.skip_quoted(),
                Some(b'\'') => self.skip_char_or_lifetime(),
                Some(b'r') => self.scan_raw_string(),
                _ => self.advance_code(),
            }
        }
        self.finish_document();
    }

    /// End the current Rustdoc document when code leaves its comment group.
    fn advance_code(&mut self) {
        if self
            .byte(self.index)
            .is_some_and(|byte| !byte.is_ascii_whitespace())
        {
            self.finish_document();
        }
        self.index += 1;
    }

    /// Store the accumulated documentation once code ends its comment group.
    fn finish_document(&mut self) {
        if self.current_doc.is_empty() {
            return;
        }
        self.documents.push(std::mem::take(&mut self.current_doc));
    }

    /// Capture a doc line comment or skip an ordinary line comment.
    fn scan_line_comment(&mut self) {
        let start = self.index;
        let rest = self.bytes_from(start);
        let is_outer_doc = rest.starts_with(b"///") && !rest.starts_with(b"////");
        let doc_prefix = (is_outer_doc || rest.starts_with(b"//!")).then_some(3usize);
        let end = rest
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(self.bytes.len(), |offset| start + offset);
        if let Some(width) = doc_prefix
            && let Some(raw) = self.source_range(start + width, end)
        {
            self.current_doc
                .push(Line(raw.strip_prefix(' ').unwrap_or(raw)));
        }
        self.index = end.saturating_add(1).min(self.bytes.len());
    }

    /// Capture a doc block comment or skip an ordinary block comment.
    fn scan_block_comment(&mut self) {
        let start = self.index;
        let rest = self.bytes_from(start);
        let is_inner = rest.starts_with(b"/*!");
        let is_outer =
            rest.starts_with(b"/**") && !matches!(self.byte(start + 3), Some(b'*' | b'/'));
        let (content_end, next_index) = self.block_comment_bounds(start);
        if is_inner || is_outer {
            self.push_block_lines(start + 3, content_end);
        }
        self.index = next_index;
    }

    /// Find the end of the block comment starting at `start`, respecting nesting.
    fn block_comment_bounds(&self, start: usize) -> (usize, usize) {
        let mut depth = 1usize;
        let mut cursor = start + 2;
        while cursor + 1 < self.bytes.len() {
            let (next, closed) = self.block_comment_step(cursor, &mut depth);
            if closed {
                return (next - 2, next);
            }
            cursor = next;
        }
        (self.bytes.len(), self.bytes.len())
    }

    /// Advance over one comment token, reporting whether it closed the outer comment.
    fn block_comment_step(&self, cursor: usize, depth: &mut usize) -> (usize, bool) {
        match (self.byte(cursor), self.byte(cursor + 1)) {
            (Some(b'/'), Some(b'*')) => {
                *depth += 1;
                (cursor + 2, false)
            }
            (Some(b'*'), Some(b'/')) => {
                *depth -= 1;
                (cursor + 2, *depth == 0)
            }
            _ => (cursor + 1, false),
        }
    }

    /// Append source lines from a block doc comment after stripping its decoration.
    fn push_block_lines(&mut self, start: usize, end: usize) {
        let Some(content) = self.source_range(start, end) else {
            return;
        };
        for raw in content.lines() {
            let trimmed = raw.trim_start_matches([' ', '\t']);
            let text = trimmed
                .strip_prefix('*')
                .map_or(trimmed, |rest| rest.strip_prefix(' ').unwrap_or(rest));
            self.current_doc.push(Line(text));
        }
    }

    /// Skip a normal or byte string literal, honouring backslash escapes.
    fn skip_quoted(&mut self) {
        let mut cursor = self.index + 1;
        while cursor < self.bytes.len() {
            match self.byte(cursor) {
                Some(b'\\') => cursor += 2,
                Some(b'"') => {
                    cursor += 1;
                    break;
                }
                _ => cursor += 1,
            }
        }
        self.index = cursor.min(self.bytes.len());
    }

    /// Skip a raw string literal beginning at `self.index`, if there is one.
    fn scan_raw_string(&mut self) {
        self.index = self.raw_string_end(self.index).unwrap_or(self.index + 1);
    }

    /// Find the end of a raw string literal beginning at `start`, if any.
    fn raw_string_end(&self, start: usize) -> Option<usize> {
        if self.byte(start) != Some(b'r') {
            return None;
        }
        let mut cursor = start + 1;
        let mut hashes = 0usize;
        while self.byte(cursor) == Some(b'#') {
            hashes += 1;
            cursor += 1;
        }
        if self.byte(cursor) != Some(b'"') {
            return None;
        }
        cursor += 1;
        while cursor < self.bytes.len() {
            let closes_string =
                self.byte(cursor) == Some(b'"') && self.closing_hashes_follow(cursor + 1, hashes);
            if closes_string {
                return Some(cursor + 1 + hashes);
            }
            cursor += 1;
        }
        Some(self.bytes.len())
    }

    /// Report whether `hashes` hash characters follow at `start`.
    fn closing_hashes_follow(&self, start: usize, hashes: usize) -> bool {
        (0..hashes).all(|offset| self.byte(start + offset) == Some(b'#'))
    }

    /// Skip a character literal, or only the quote of a lifetime or label.
    fn skip_char_or_lifetime(&mut self) {
        let start = self.index;
        let Some(next) = self.byte(start + 1) else {
            self.index += 1;
            return;
        };
        if next == b'\\' {
            self.skip_escaped_char(start);
            return;
        }
        let char_len = self
            .source_from(start + 1)
            .and_then(|rest| rest.chars().next())
            .map_or(0, char::len_utf8);
        if char_len > 0 && self.byte(start + 1 + char_len) == Some(b'\'') {
            self.index = start + 2 + char_len;
        } else {
            self.index = start + 1;
        }
    }

    /// Skip a character literal whose escape starts at `start + 2`.
    fn skip_escaped_char(&mut self, start: usize) {
        let mut cursor = start + 2;
        match self.byte(cursor) {
            Some(b'u') => cursor = self.after_unicode_escape(cursor),
            Some(b'x') => cursor += 3,
            Some(_) => cursor += 1,
            None => {
                self.index = self.bytes.len();
                return;
            }
        }
        self.index = if self.byte(cursor) == Some(b'\'') {
            cursor + 1
        } else {
            self.bytes.len()
        };
    }

    /// Skip a `\u{...}` escape body beginning at the `u`.
    fn after_unicode_escape(&self, cursor: usize) -> usize {
        let mut next = cursor + 1;
        if self.byte(next) == Some(b'{') {
            next += 1;
            while next < self.bytes.len() && self.byte(next) != Some(b'}') {
                next += 1;
            }
            next += 1;
        }
        next
    }
}

#[cfg(test)]
mod tests {
    //! Regression coverage for line, block, ordinary and string forms.

    use rstest::rstest;

    use super::super::{Source, ignored_rustdoc_fence_count, scan};

    #[rstest]
    #[case::outer_with_stars("/**\n * ```rust,ignore\n * let value = 1;\n * ```\n */\n", 1)]
    #[case::outer_without_stars("/**\n```rust,ignore\nlet value = 1;\n```\n*/\n", 1)]
    #[case::inner_block("/*!\n```rust,ignore\nlet value = 1;\n```\n*/\n", 1)]
    #[case::nested_block_inside_doc(
        "/**\n/* inner */\n```rust,ignore\nlet value = 1;\n```\n*/\n",
        1
    )]
    #[case::line_docs("/// ```rust,ignore\n/// let value = 1;\n/// ```\n", 1)]
    fn documentation_comment_forms_are_counted(#[case] source: &str, #[case] expected: usize) {
        assert_eq!(ignored_rustdoc_fence_count(Source(source)), expected);
    }

    #[rstest]
    #[case::ordinary_block("/*\n```rust,ignore\nlet value = 1;\n```\n*/\n")]
    #[case::nested_ordinary_block(
        "/* outer /* inner */\n/// ```rust,ignore\n/// let value = 1;\n/// ```\n*/\n"
    )]
    #[case::three_star_block("/***\n```rust,ignore\nlet value = 1;\n```\n*/\n")]
    #[case::ordinary_line("// ```rust,ignore\n// let value = 1;\n// ```\n")]
    #[case::four_slash_line("//// ```rust,ignore\n//// let value = 1;\n//// ```\n")]
    #[case::normal_string("let _ = \"/// ```rust,ignore\\nlet value = 1;\\n```\";\n")]
    #[case::raw_string("let _ = r#\"\n/**\n```rust,ignore\nlet value = 1;\n```\n*/\"#;\n")]
    #[case::byte_string("let _ = b\"/// ```rust,ignore\";\n")]
    #[case::block_marker_in_normal_string("let _ = \"/** ```rust,ignore */\";\n")]
    fn ordinary_comments_and_strings_are_not_counted(#[case] source: &str) {
        assert_eq!(ignored_rustdoc_fence_count(Source(source)), 0);
    }

    #[test]
    fn char_literals_do_not_swallow_later_doc_comments() {
        let source = concat!(
            "let _ = '\"'; let _ = '\\'';\n",
            "/// ```rust,ignore\n",
            "/// let value = 1;\n",
            "/// ```\n",
        );

        assert_eq!(ignored_rustdoc_fence_count(Source(source)), 1);
    }

    #[test]
    fn doc_markers_inside_literals_are_skipped() {
        let source = concat!(
            "let _ = \"/// ```rust,ignore\\n\";\n",
            "let _ = r#\"/**\\n```rust,ignore\\n```\\n*/\"#;\n",
            "/// ```rust,ignore\n",
            "/// let value = 1;\n",
            "/// ```\n",
        );

        assert_eq!(ignored_rustdoc_fence_count(Source(source)), 1);
    }

    #[test]
    fn fence_state_resets_between_documented_items() {
        let source = concat!(
            "/// ```text\n",
            "/// An unclosed text block.\n",
            "fn first() {}\n",
            "\n",
            "/// ```rust,ignore\n",
            "/// omitted_example();\n",
            "/// ```\n",
            "fn second() {}\n",
        );
        let path = camino::Utf8Path::new("examples/boundary.rs");

        assert_eq!(ignored_rustdoc_fence_count(Source(source)), 1);
        assert!(scan::needs_ledger_entry(path, source));
    }

    #[test]
    fn unledgered_block_doc_file_needs_a_ledger_entry() {
        let path = camino::Utf8Path::new("examples/new-example.rs");
        let source = "/**\n * ```rust,ignore\n * let value = 1;\n * ```\n */\n";

        assert!(scan::needs_ledger_entry(path, source));
    }

    #[test]
    fn ordinary_block_comment_does_not_need_a_ledger_entry() {
        let path = camino::Utf8Path::new("examples/ordinary.rs");
        let source = "/*\n```rust,ignore\nlet value = 1;\n```\n*/\n";

        assert!(!scan::needs_ledger_entry(path, source));
    }
}
