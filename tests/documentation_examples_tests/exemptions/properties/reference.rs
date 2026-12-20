//! A deliberately simple reference scanner for generated Markdown fences.
//!
//! This module is the independent oracle for `count.rs`: it counts only
//! top-level ignored fences with the plain Markdown rules encoded here, and
//! `reference_ignored_fence_count` is compared with the production
//! `ignored_fence_count`. Keeping the oracle separate from the production
//! parser stops a shared mistake from hiding drift in generated coverage.

/// A fence-looking line, as seen by the test's simple reference scanner.
#[derive(Clone, Copy)]
enum FenceLine<'a> {
    Opening {
        marker: char,
        length: usize,
        info: &'a str,
    },
    Closing {
        marker: char,
        length: usize,
    },
}

/// An active fence tracked by the reference scanner.
#[derive(Clone, Copy)]
struct ReferenceFence {
    marker: char,
    length: usize,
}

impl ReferenceFence {
    /// Report whether `line` closes this fence.
    fn closes(self, line: &str) -> bool {
        matches!(
            parse_fence_line(line),
            Some(FenceLine::Closing { marker, length })
                if marker == self.marker && length >= self.length
        )
    }
}

/// Strip at most three leading spaces, as Markdown fence lines allow.
fn strip_three_spaces(line: &str) -> Option<&str> {
    let spaces = line.chars().take_while(|ch| *ch == ' ').count();
    if spaces > 3 {
        return None;
    }
    line.get(spaces..)
}

/// Parse a fence line without using the production parser.
fn parse_fence_line(line: &str) -> Option<FenceLine<'_>> {
    let indented = strip_three_spaces(line)?;
    let marker = match indented.chars().next()? {
        '`' => '`',
        '~' => '~',
        _ => return None,
    };
    let length = indented.chars().take_while(|ch| *ch == marker).count();
    if length < 3 {
        return None;
    }
    let info = indented.trim_start_matches(marker).trim();
    if marker == '`' && info.contains('`') {
        return None;
    }
    Some(if info.is_empty() {
        FenceLine::Closing { marker, length }
    } else {
        FenceLine::Opening {
            marker,
            length,
            info,
        }
    })
}

/// Plain rule for the generated top-level infos: ignore, without competition.
fn reference_is_ignored(info: &str) -> bool {
    let mut has_ignore = false;
    let mut competing = false;
    for token in info
        .split([',', ' ', '\t'])
        .filter(|token| !token.is_empty())
    {
        match token {
            "ignore" => has_ignore = true,
            "custom" | "text" => competing = true,
            _ => {}
        }
    }
    has_ignore && !competing
}

/// Report the marker, length and ignored status of a parsed fence line.
fn fence_details(parsed: FenceLine<'_>) -> (char, usize, bool) {
    match parsed {
        FenceLine::Opening {
            marker,
            length,
            info,
        } => (marker, length, reference_is_ignored(info)),
        FenceLine::Closing { marker, length } => (marker, length, false),
    }
}

/// Count only top-level ignored fences with a simple reference scanner.
pub(super) fn reference_ignored_fence_count(source: &str) -> usize {
    let mut active: Option<ReferenceFence> = None;
    let mut count = 0;
    for line in source.lines() {
        if let Some(fence) = active {
            if fence.closes(line) {
                active = None;
            }
            continue;
        }
        let Some(parsed) = parse_fence_line(line) else {
            continue;
        };
        let (marker, length, ignored) = fence_details(parsed);
        count += usize::from(ignored);
        active = Some(ReferenceFence { marker, length });
    }
    count
}
