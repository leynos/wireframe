//! Live and negative-control tests for the threshold register.
//!
//! The live test reads the real baselines document. The negative controls use
//! synthetic registers because the real document cannot state a malformed
//! entry, and each control asserts the specific error variant its defect
//! produces.

use super::*;
use crate::doc_register::RegisterError;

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
    validate(BASELINES_DOC, BASELINES_DOC, &SOURCES)
        .expect("the threshold register must match the prose and its named evidence");
}

#[test]
fn a_missing_test_is_reported() {
    let document = fixture(
        "T1. rule.",
        "- `T1` `test` `some/file.rs` `absent_test` — x",
    );
    let sources = [("some/file.rs", "fn present_test() {}")];

    assert_eq!(
        validate(&document, &document, &sources),
        Err(ThresholdError::MissingTest {
            test: "absent_test".to_owned(),
            file: "some/file.rs".to_owned(),
        }),
        "a missing test must be named"
    );
}

#[test]
fn an_unloaded_file_is_reported_separately() {
    let document = fixture(
        "T1. rule.",
        "- `T1` `test` `some/file.rs` `present_test` — x",
    );
    let sources = [("other/file.rs", "fn present_test() {}")];

    assert_eq!(
        validate(&document, &document, &sources),
        Err(ThresholdError::FileNotLoaded {
            file: "some/file.rs".to_owned(),
        }),
        "an unloaded file must not be reported as a missing test"
    );
}

#[test]
fn a_duplicate_register_entry_is_reported() {
    let document = fixture(
        "T1. rule.",
        "- `T1` `test` `some/file.rs` `present_test` — first\n- `T1` `test` `some/file.rs` \
         `present_test` — second",
    );
    let sources = [("some/file.rs", "fn present_test() {}")];

    assert_eq!(
        validate(&document, &document, &sources),
        Err(ThresholdError::DuplicateEntry {
            identifier: "T1".to_owned(),
            file: "some/file.rs".to_owned(),
        }),
        "the same threshold and file must not be registered twice"
    );
}

#[test]
fn a_duplicate_prose_threshold_is_reported() {
    let document = fixture(
        "T1. first rule.\n\nT1. second rule.",
        "- `T1` `test` `some/file.rs` `present_test` — x",
    );
    let sources = [("some/file.rs", "fn present_test() {}")];

    assert_eq!(
        validate(&document, &document, &sources),
        Err(ThresholdError::DuplicateProseThreshold {
            identifier: "T1".to_owned(),
        }),
        "a threshold stated twice must be reported"
    );
}

#[test]
fn a_prose_threshold_without_a_register_entry_is_reported() {
    let document = fixture(
        "T1. first rule.\n\nT2. second rule.",
        "- `T1` `test` `some/file.rs` `present_test` — x",
    );
    let sources = [("some/file.rs", "fn present_test() {}")];

    assert_eq!(
        validate(&document, &document, &sources),
        Err(ThresholdError::ProseThresholdWithoutEntry {
            identifier: "T2".to_owned(),
        }),
        "a prose threshold with no register entry must be reported"
    );
}

#[test]
fn a_register_entry_without_a_prose_threshold_is_reported() {
    let document = fixture(
        "T1. first rule.",
        "- `T1` `test` `some/file.rs` `present_test` — x\n- `T2` `procedure` `Comparison \
         protocol` — y",
    );
    let sources = [("some/file.rs", "fn present_test() {}")];

    assert_eq!(
        validate(&document, &document, &sources),
        Err(ThresholdError::EntryWithoutProseThreshold {
            identifier: "T2".to_owned(),
        }),
        "a register entry with no prose threshold must be reported"
    );
}

#[test]
fn an_unknown_kind_is_reported() {
    let document = fixture("T1. rule.", "- `T1` `bogus` `some/file.rs` — x");

    assert_eq!(
        validate(&document, &document, &[]),
        Err(ThresholdError::UnknownKind {
            identifier: "T1".to_owned(),
            kind: "bogus".to_owned(),
        }),
        "an unknown kind must be named"
    );
}

#[test]
fn a_test_entry_without_names_is_reported() {
    let document = fixture("T1. rule.", "- `T1` `test` `some/file.rs` — x");
    let sources = [("some/file.rs", "fn present_test() {}")];

    assert_eq!(
        validate(&document, &document, &sources),
        Err(ThresholdError::TestWithoutNames {
            identifier: "T1".to_owned(),
        }),
        "a test entry must name at least one test"
    );
}

#[test]
fn a_test_entry_without_a_file_is_reported() {
    let document = fixture("T1. rule.", "- `T1` `test` — x");

    assert_eq!(
        validate(&document, &document, &[]),
        Err(ThresholdError::MissingFile {
            identifier: "T1".to_owned(),
        }),
        "a test entry must name a file"
    );
}

#[test]
fn a_missing_kind_is_reported() {
    let document = fixture("T1. rule.", "- `T1` — x");

    assert_eq!(
        validate(&document, &document, &[]),
        Err(ThresholdError::MissingKind {
            identifier: "T1".to_owned(),
        }),
        "an entry must name a kind"
    );
}

#[test]
fn a_procedure_entry_without_a_heading_is_reported() {
    let document = fixture("T1. rule.", "- `T1` `procedure` `Absent heading` — x");

    assert_eq!(
        validate(&document, &document, &[]),
        Err(ThresholdError::MissingHeading {
            heading: "Absent heading".to_owned(),
        }),
        "a procedure entry must name an existing heading"
    );
}

#[test]
fn a_procedure_with_extra_spans_is_reported() {
    let document = fixture(
        "T1. rule.",
        "- `T1` `procedure` `Comparison protocol` `extra` — x",
    );

    assert_eq!(
        validate(&document, &document, &[]),
        Err(ThresholdError::ProcedureWithExtraSpans {
            identifier: "T1".to_owned(),
        }),
        "a procedure entry must name exactly one heading"
    );
}

#[test]
fn a_duplicate_procedure_is_reported() {
    let document = fixture(
        "T1. rule.",
        "- `T1` `procedure` `Comparison protocol` — first\n- `T1` `procedure` `Pipeline \
         allocations` — second",
    );

    assert_eq!(
        validate(&document, &document, &[]),
        Err(ThresholdError::DuplicateProcedure {
            identifier: "T1".to_owned(),
        }),
        "a threshold must not name two procedures"
    );
}

#[test]
fn a_missing_prose_section_is_reported() {
    let document = "<!-- threshold-register:start -->\n- `T1` `procedure` `Comparison protocol` — \
                    x\n<!-- threshold-register:end -->\n\n### Comparison protocol\n"
        .to_owned();

    assert_eq!(
        validate(&document, &document, &[]),
        Err(ThresholdError::MissingSection {
            heading: THRESHOLDS_HEADING.to_owned(),
        }),
        "a document without the threshold section must be reported"
    );
}

#[test]
fn a_missing_register_marker_is_reported() {
    let document = "## Acceptance thresholds\n\nT1. rule.\n\n## Justified exceptions\n";

    assert_eq!(
        validate(document, document, &[]),
        Err(ThresholdError::Register(
            RegisterError::MissingStartMarker {
                marker: "<!-- threshold-register:start -->".to_owned(),
            }
        )),
        "a register without markers must be reported through the shared parser"
    );
}

#[test]
fn an_unregistered_allocation_check_is_reported() {
    let document = fixture(
        "T1. rule.",
        "- `T1` `test` `wireframe_testing/tests/pipeline_allocation_invariants/checks/sample.rs` \
         `unregistered_check` — x",
    );
    let sources = [(
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/sample.rs",
        "fn unregistered_check() {}",
    )];

    assert_eq!(
        validate(&document, &document, &sources),
        Err(ThresholdError::UnregisteredCheck {
            test: "unregistered_check".to_owned(),
        }),
        "a check in the harness-free binary must also be registered there"
    );
}

#[test]
fn backticked_prose_after_the_dash_is_not_a_test_name() {
    let document = fixture(
        "T1. rule.",
        "- `T1` `test` `some/file.rs` `present_test` — see `nonsense`",
    );
    let sources = [("some/file.rs", "fn present_test() {}")];

    assert_eq!(
        validate(&document, &document, &sources),
        Ok(()),
        "backticked prose must not be required to name a test"
    );
}
