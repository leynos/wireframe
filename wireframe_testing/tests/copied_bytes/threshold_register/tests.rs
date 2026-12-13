//! Live and negative-control tests for the threshold register.
//!
//! The live test reads the real baselines document. The negative controls use
//! synthetic registers because the real document cannot state a malformed
//! entry, and each control asserts the specific error variant its defect
//! produces.

use super::*;
use crate::doc_register::{Doc, LoadedSource, RegisterError};

/// Builds a document with the threshold prose, a register, and the headings
/// the procedure entries may name.
fn fixture(prose: &str, register_body: &str) -> String {
    format!(
        "## Acceptance thresholds\n\n{prose}\n\n<!-- threshold-register:start \
         -->\n\n{register_body}\n\n<!-- threshold-register:end -->\n\n## Justified \
         exceptions\n\n### Comparison protocol\n\n### Pipeline allocations\n"
    )
}

#[test]
fn threshold_register_matches_the_prose() {
    validate_baselines(Doc(BASELINES_DOC))
        .expect("the threshold register must match the prose and its named evidence");
}

/// One document that must produce a specific threshold error.
struct BadDocument {
    /// The prose above the register, or `None` for a document written in full.
    prose: Option<&'static str>,
    /// The register body between the markers.
    register: &'static str,
    /// The loaded source paths and their text.
    sources: &'static [(&'static str, &'static str)],
    /// The error the document must produce.
    expected: fn() -> ThresholdError,
}

/// The source every `test`-kind row names, holding one real function.
const SOME_SOURCE: &[(&str, &str)] = &[("some/file.rs", "fn present_test() {}")];

/// The source an unloaded-file row loads instead.
const OTHER_SOURCE: &[(&str, &str)] = &[("other/file.rs", "fn present_test() {}")];

/// Asserts that one malformed document produces its own error.
fn assert_document_error(case: &BadDocument) {
    let document = case.prose.map_or_else(
        || case.register.to_owned(),
        |prose| fixture(prose, case.register),
    );
    let sources: Vec<LoadedSource<'_>> = case
        .sources
        .iter()
        .map(|(path, text)| LoadedSource::new(path, text))
        .collect();

    assert_eq!(
        validate(Doc(&document), Doc(&document), &sources),
        Err((case.expected)()),
        "the register `{}` must report its own error",
        case.register
    );
}

#[test]
fn coverage_errors_are_reported() {
    for case in coverage_cases() {
        assert_document_error(&case);
    }
}

#[test]
fn entry_shape_errors_are_reported() {
    for case in shape_cases() {
        assert_document_error(&case);
    }
}

#[test]
fn kind_errors_are_reported() {
    for case in kind_cases() {
        assert_document_error(&case);
    }
}

/// The rows whose defect is about coverage of the prose.
fn coverage_cases() -> Vec<BadDocument> {
    vec![
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `test` `some/file.rs` `absent_test` — x",
            sources: SOME_SOURCE,
            expected: || ThresholdError::MissingTest {
                test: "absent_test".to_owned(),
                file: "some/file.rs".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `test` `some/file.rs` `present_test` — x",
            sources: OTHER_SOURCE,
            expected: || ThresholdError::FileNotLoaded {
                file: "some/file.rs".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. first rule.\n\nT1. second rule."),
            register: "- `T1` `test` `some/file.rs` `present_test` — x",
            sources: SOME_SOURCE,
            expected: || ThresholdError::DuplicateProseThreshold {
                identifier: "T1".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. first rule.\n\nT2. second rule."),
            register: "- `T1` `test` `some/file.rs` `present_test` — x",
            sources: SOME_SOURCE,
            expected: || ThresholdError::ProseThresholdWithoutEntry {
                identifier: "T2".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. first rule."),
            register: "- `T1` `test` `some/file.rs` `present_test` — x\n- `T2` `procedure` \
                       `Comparison protocol` — y",
            sources: SOME_SOURCE,
            expected: || ThresholdError::EntryWithoutProseThreshold {
                identifier: "T2".to_owned(),
            },
        },
    ]
}

/// The rows whose defect is about the shape of a single entry.
fn shape_cases() -> Vec<BadDocument> {
    vec![
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `bogus` `some/file.rs` — x",
            sources: &[],
            expected: || ThresholdError::UnknownKind {
                identifier: "T1".to_owned(),
                kind: "bogus".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `test` `some/file.rs` `present_test` — first\n- `T1` `test` \
                       `some/file.rs` `present_test` — second",
            sources: SOME_SOURCE,
            expected: || ThresholdError::DuplicateEntry {
                identifier: "T1".to_owned(),
                file: "some/file.rs".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `test` `some/file.rs` — x",
            sources: SOME_SOURCE,
            expected: || ThresholdError::TestWithoutNames {
                identifier: "T1".to_owned(),
            },
        },
    ]
}

/// The rows whose defect is about a `test` or `procedure` entry's spans.
fn kind_cases() -> Vec<BadDocument> {
    vec![
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `test` — x",
            sources: &[],
            expected: || ThresholdError::MissingFile {
                identifier: "T1".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` — x",
            sources: &[],
            expected: || ThresholdError::MissingKind {
                identifier: "T1".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `procedure` `Absent heading` — x",
            sources: &[],
            expected: || ThresholdError::MissingHeading {
                heading: "Absent heading".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `procedure` `Comparison protocol` `extra` — x",
            sources: &[],
            expected: || ThresholdError::ProcedureWithExtraSpans {
                identifier: "T1".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `procedure` `Comparison protocol` — first\n- `T1` `procedure` \
                       `Pipeline allocations` — second",
            sources: &[],
            expected: || ThresholdError::DuplicateProcedure {
                identifier: "T1".to_owned(),
            },
        },
        BadDocument {
            prose: Some("T1. rule."),
            register: "- `T1` `test` \
                       `wireframe_testing/tests/pipeline_allocation_invariants/checks/sample.rs` \
                       `unregistered_check` — x",
            sources: &[(
                "wireframe_testing/tests/pipeline_allocation_invariants/checks/sample.rs",
                "fn unregistered_check() {}",
            )],
            expected: || ThresholdError::UnregisteredCheck {
                test: "unregistered_check".to_owned(),
            },
        },
    ]
}

#[test]
fn an_import_without_a_registration_is_not_a_registered_check() {
    let registry = "use checks::sample::unregistered_check;\n\nconst CHECKS: [(&str, fn()); 1] \
                    =\n    [(\"some other check\", other)];\n";
    let registered = "const CHECKS: [(&str, fn()); 1] = [\n    (\n        \"a label\",\n        \
                      some_check,\n    ),\n];\n";

    assert!(
        !registered_check(registry, "unregistered_check"),
        "an import of a check must not count as its registration in CHECKS"
    );
    assert!(
        registered_check(registered, "some_check"),
        "a function paired in CHECKS must count as registered"
    );
}

#[test]
fn a_missing_prose_section_is_reported() {
    let document = "<!-- threshold-register:start -->\n- `T1` `procedure` `Comparison protocol` — \
                    x\n<!-- threshold-register:end -->\n\n### Comparison protocol\n"
        .to_owned();

    assert_eq!(
        validate(Doc(&document), Doc(&document), &[]),
        Err(ThresholdError::MissingSection {
            heading: THRESHOLDS_HEADING.as_str().to_owned(),
        }),
        "a document without the threshold section must be reported"
    );
}

#[test]
fn a_missing_register_marker_is_reported() {
    let document = "## Acceptance thresholds\n\nT1. rule.\n\n## Justified exceptions\n";

    assert_eq!(
        validate(Doc(document), Doc(document), &[]),
        Err(ThresholdError::Register(
            RegisterError::MissingStartMarker {
                marker: "<!-- threshold-register:start -->".to_owned(),
            }
        )),
        "a register without markers must be reported through the shared parser"
    );
}

#[test]
fn backticked_prose_after_the_dash_is_not_a_test_name() {
    let document = fixture(
        "T1. rule.",
        "- `T1` `test` `some/file.rs` `present_test` — see `nonsense`",
    );
    let sources = [LoadedSource::new("some/file.rs", "fn present_test() {}")];

    assert_eq!(
        validate(Doc(&document), Doc(&document), &sources),
        Ok(()),
        "backticked prose must not be required to name a test"
    );
}
