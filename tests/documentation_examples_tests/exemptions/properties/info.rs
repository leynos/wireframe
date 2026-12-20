//! Property test for the rustdoc info-string rule on ignored Rust fences.
//!
//! Ignored-Rust classification decides which fences the exemption ledger
//! treats as exempt, so it must follow rustdoc's token-order rules rather than
//! a spelling table. This property compares `is_ignored_rust`, reached through
//! `opening_fence` in the parent module, with a generated oracle for both
//! backtick and tilde fences, including competing language tokens and
//! attribute blocks.

use proptest::prelude::*;

use super::super::{Line, is_ignored_rust, opening_fence};

/// A token or attribute block that can appear in a fence info string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece {
    Rust,
    Ignore,
    NoRun,
    ShouldPanic,
    TestHarness,
    CompileFail,
    StandaloneCrate,
    Custom,
    Edition2021,
    Text,
    ClassAttribute,
    NoteAttribute,
}

impl Piece {
    /// The spelling of this piece in an info string.
    const fn text(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Ignore => "ignore",
            Self::NoRun => "no_run",
            Self::ShouldPanic => "should_panic",
            Self::TestHarness => "test_harness",
            Self::CompileFail => "compile_fail",
            Self::StandaloneCrate => "standalone_crate",
            Self::Custom => "custom",
            Self::Edition2021 => "edition2021",
            Self::Text => "text",
            Self::ClassAttribute => "{.example}",
            Self::NoteAttribute => "(note)",
        }
    }
}

/// Every token and attribute block generated into an info string.
const INFO_PIECES: &[Piece] = &[
    Piece::Rust,
    Piece::Ignore,
    Piece::NoRun,
    Piece::ShouldPanic,
    Piece::TestHarness,
    Piece::CompileFail,
    Piece::StandaloneCrate,
    Piece::Custom,
    Piece::Edition2021,
    Piece::Text,
    Piece::ClassAttribute,
    Piece::NoteAttribute,
];

/// The separators rustdoc accepts between info-string tokens.
const SEPARATORS: &[char] = &[',', ' ', '\t'];

/// Join pieces with randomly selected separators.
fn render_info(pieces: &[Piece], separators: &[char]) -> String {
    let mut info = String::new();
    for (index, piece) in pieces.iter().enumerate() {
        if index > 0 {
            let separator = separators.get(index - 1).copied().unwrap_or(',');
            info.push(separator);
        }
        info.push_str(piece.text());
    }
    info
}

/// Decide whether rustdoc reads a fence with these pieces as ignored Rust.
///
/// Rustdoc ignores the fence only when `ignore` is present, no `custom` token
/// is present, and no non-Rust language token (`text`) wins over the Rust
/// tags. `text` records a competing language; `rust` always selects Rust;
/// `ignore`, `no_run` and `should_panic` select Rust only while no competing
/// language has been seen; `test_harness`, `compile_fail` and
/// `standalone_crate` keep an earlier Rust selection. Edition tokens and
/// attribute blocks do not affect the selection.
fn oracle_ignored_rust(pieces: &[Piece]) -> bool {
    if !pieces.contains(&Piece::Ignore) || pieces.contains(&Piece::Custom) {
        return false;
    }
    let mut other_language_seen = false;
    let mut rust_selected = false;
    for piece in pieces {
        match *piece {
            Piece::Rust => rust_selected = true,
            Piece::Ignore | Piece::NoRun | Piece::ShouldPanic => {
                rust_selected = !other_language_seen;
            }
            Piece::TestHarness | Piece::CompileFail | Piece::StandaloneCrate => {
                rust_selected = !other_language_seen || rust_selected;
            }
            Piece::Text => other_language_seen = true,
            Piece::Custom | Piece::Edition2021 | Piece::ClassAttribute | Piece::NoteAttribute => {}
        }
    }
    !other_language_seen || rust_selected
}

/// Generated pieces and their rendered info string.
fn info_cases() -> impl Strategy<Value = (Vec<Piece>, String)> {
    (
        prop::collection::vec(prop::sample::select(INFO_PIECES), 1..=6),
        prop::collection::vec(prop::sample::select(SEPARATORS), 0..=5),
    )
        .prop_map(|(pieces, separators)| {
            let info = render_info(&pieces, &separators);
            (pieces, info)
        })
}

proptest! {
    #[test]
    fn info_strings_match_the_rustdoc_ignore_rule((pieces, info) in info_cases()) {
        let expected = oracle_ignored_rust(&pieces);
        let backtick_line = format!("```{info}");
        let tilde_line = format!("~~~{info}");
        let backticks =
            opening_fence(Line(&backtick_line)).map(|open| is_ignored_rust(&open));
        let tildes = opening_fence(Line(&tilde_line)).map(|open| is_ignored_rust(&open));

        prop_assert_eq!(backticks, Some(expected), "backtick info: {:?}", info);
        prop_assert_eq!(tildes, Some(expected), "tilde info: {:?}", info);
    }
}
