//! Checks that every acceptance threshold names its enforcing evidence.
//!
//! The threshold register in `docs/zero-copy-benchmark-baselines.md` is the
//! bridge between a written rule and the test or procedure that enforces it.
//! This module derives the identifier set from the prose, parses the register,
//! and fails when the two disagree or when a named test, file, heading, or
//! allocation-binary registration is missing. Adding a `T8` paragraph without a
//! register entry therefore fails `make test` instead of passing unnoticed.
//!
//! The parser is exercised against synthetic registers because the real
//! document cannot express a malformed entry.

#[path = "threshold_register/error.rs"]
mod error;

use self::error::ThresholdError;
use super::doc_register::{self, RegisterEntry};

/// Marker name for the threshold register.
const REGISTER_NAME: &str = "threshold-register";

/// Heading that opens the acceptance-threshold prose.
const THRESHOLDS_HEADING: &str = "## Acceptance thresholds";

/// Heading that closes the acceptance-threshold prose.
const SECTION_END: &str = "## Justified exceptions";

/// Path fragment that identifies the harness-free allocation binary.
const ALLOCATION_TARGET: &str = "pipeline_allocation_invariants";

/// The baselines document, read at compile time so deleting it is a build
/// error rather than a silently skipped check.
const BASELINES_DOC: &str = include_str!("../../../docs/zero-copy-benchmark-baselines.md");

/// The allocation binary's check registry.
const CHECK_REGISTRY: &str = include_str!("../pipeline_allocation_invariants/checks/mod.rs");

/// The copied-byte target's root.
const COPIED_BYTES_SOURCE: &str = include_str!("../copied_bytes.rs");
/// The inversion-register module.
const INVERSION_SOURCE: &str = include_str!("inversion_register.rs");
/// The generated-property module.
const PROPERTIES_SOURCE: &str = include_str!("properties.rs");
/// The shared-payload witness assertions.
const SHARED_TESTS_SOURCE: &str = include_str!("shared_payload.rs");
/// The hand-off checks in the allocation binary.
const HANDOFF_SOURCE: &str = include_str!("../pipeline_allocation_invariants/checks/handoff.rs");
/// The shared-payload allocation check.
const SHARED_CHECK_SOURCE: &str =
    include_str!("../pipeline_allocation_invariants/checks/shared.rs");
/// The Bincode allocation-operation guard.
const GUARDS_SOURCE: &str = include_str!("../pipeline_allocation_invariants/checks/guards.rs");
/// The pipeline-stage checks.
const STAGES_SOURCE: &str = include_str!("../pipeline_allocation_invariants/checks/stages.rs");
/// The allocation-window self-checks.
const WINDOWS_SOURCE: &str = include_str!("../pipeline_allocation_invariants/checks/windows.rs");

/// Sources a `test` entry may name.
const SOURCES: [(&str, &str); 9] = [
    (
        "wireframe_testing/tests/copied_bytes.rs",
        COPIED_BYTES_SOURCE,
    ),
    (
        "wireframe_testing/tests/copied_bytes/inversion_register.rs",
        INVERSION_SOURCE,
    ),
    (
        "wireframe_testing/tests/copied_bytes/properties.rs",
        PROPERTIES_SOURCE,
    ),
    (
        "wireframe_testing/tests/copied_bytes/shared_payload.rs",
        SHARED_TESTS_SOURCE,
    ),
    (
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/handoff.rs",
        HANDOFF_SOURCE,
    ),
    (
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/shared.rs",
        SHARED_CHECK_SOURCE,
    ),
    (
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/guards.rs",
        GUARDS_SOURCE,
    ),
    (
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/stages.rs",
        STAGES_SOURCE,
    ),
    (
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/windows.rs",
        WINDOWS_SOURCE,
    ),
];

/// Where a threshold draws its evidence.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// Tests in one loaded source file.
    Test {
        /// Repository-relative source path.
        file: String,
        /// Test function names.
        tests: Vec<String>,
    },
    /// A procedure described by one document heading.
    Procedure {
        /// Heading text without its leading hashes.
        heading: String,
    },
}

/// One threshold's register entry.
#[derive(Debug, PartialEq, Eq)]
struct ThresholdEntry {
    /// The threshold identifier, such as `T4`.
    identifier: String,
    /// The evidence this entry names.
    target: Target,
}

/// Validates the register against the prose and the sources it names.
///
/// # Errors
///
/// Returns [`ThresholdError`] when coverage, uniqueness, a test, a file, a
/// heading, or an allocation-binary registration does not hold.
pub(crate) fn validate(
    register_document: &str,
    prose_document: &str,
    sources: &[(&str, &str)],
) -> Result<(), ThresholdError> {
    let entries = threshold_entries(register_document)?;
    let prose_ids = prose_threshold_ids(prose_document)?;
    check_coverage(&entries, &prose_ids)?;
    check_entries(&entries, prose_document, sources)
}

/// Parses every threshold entry in the register.
fn threshold_entries(register: &str) -> Result<Vec<ThresholdEntry>, ThresholdError> {
    doc_register::register_entries(register, REGISTER_NAME)?
        .into_iter()
        .map(parse_threshold_entry)
        .collect()
}

/// Parses one shared register entry into its threshold meaning.
fn parse_threshold_entry(entry: RegisterEntry) -> Result<ThresholdEntry, ThresholdError> {
    let mut spans = entry.spans.into_iter();
    let Some(identifier) = spans.next() else {
        return Err(ThresholdError::MissingKind {
            identifier: String::new(),
        });
    };
    let Some(kind) = spans.next() else {
        return Err(ThresholdError::MissingKind { identifier });
    };
    match kind.as_str() {
        "test" => parse_test_entry(identifier, spans),
        "procedure" => parse_procedure_entry(identifier, spans),
        other => Err(ThresholdError::UnknownKind {
            identifier,
            kind: other.to_owned(),
        }),
    }
}

/// Parses a `test` entry: a file followed by one or more test names.
fn parse_test_entry(
    identifier: String,
    mut spans: impl Iterator<Item = String>,
) -> Result<ThresholdEntry, ThresholdError> {
    let Some(file) = spans.next() else {
        return Err(ThresholdError::MissingFile { identifier });
    };
    let tests: Vec<String> = spans.collect();
    if tests.is_empty() {
        return Err(ThresholdError::TestWithoutNames { identifier });
    }
    Ok(ThresholdEntry {
        identifier,
        target: Target::Test { file, tests },
    })
}

/// Parses a `procedure` entry: exactly one heading.
fn parse_procedure_entry(
    identifier: String,
    mut spans: impl Iterator<Item = String>,
) -> Result<ThresholdEntry, ThresholdError> {
    let Some(heading) = spans.next() else {
        return Err(ThresholdError::ProcedureWithoutHeading { identifier });
    };
    if spans.next().is_some() {
        return Err(ThresholdError::ProcedureWithExtraSpans { identifier });
    }
    Ok(ThresholdEntry {
        identifier,
        target: Target::Procedure { heading },
    })
}

/// Returns the sorted, duplicate-free threshold identifiers in the prose.
fn prose_threshold_ids(document: &str) -> Result<Vec<String>, ThresholdError> {
    let body = section_body(document, THRESHOLDS_HEADING, SECTION_END)?;
    let mut ids: Vec<String> = body.lines().filter_map(threshold_id).collect();
    if ids.is_empty() {
        return Err(ThresholdError::NoProseThresholds);
    }
    ids.sort();
    if let Some(duplicate) = ids.windows(2).find_map(|pair| {
        let (first, second) = (pair.first()?, pair.get(1)?);
        (first == second).then_some(first.clone())
    }) {
        return Err(ThresholdError::DuplicateProseThreshold {
            identifier: duplicate,
        });
    }
    Ok(ids)
}

/// Returns the text between two headings.
fn section_body<'a>(document: &'a str, start: &str, end: &str) -> Result<&'a str, ThresholdError> {
    let Some((_, after_start)) = document.split_once(start) else {
        return Err(ThresholdError::MissingSection {
            heading: start.to_owned(),
        });
    };
    let Some((body, _)) = after_start.split_once(end) else {
        return Err(ThresholdError::MissingSection {
            heading: end.to_owned(),
        });
    };
    Ok(body)
}

/// Reads a `T<digits>.` identifier from the start of a paragraph.
fn threshold_id(line: &str) -> Option<String> {
    let rest = line.strip_prefix('T')?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let after = rest.strip_prefix(digits.as_str())?;
    after.starts_with('.').then(|| format!("T{digits}"))
}

/// Checks that the prose and register identifier sets are equal.
fn check_coverage(entries: &[ThresholdEntry], prose_ids: &[String]) -> Result<(), ThresholdError> {
    let mut register_ids: Vec<String> = entries
        .iter()
        .map(|entry| entry.identifier.clone())
        .collect();
    register_ids.sort();
    register_ids.dedup();
    if let Some(prose) = prose_ids
        .iter()
        .find(|prose| !register_ids.contains(*prose))
    {
        return Err(ThresholdError::ProseThresholdWithoutEntry {
            identifier: prose.clone(),
        });
    }
    if let Some(register) = register_ids
        .iter()
        .find(|register| !prose_ids.contains(*register))
    {
        return Err(ThresholdError::EntryWithoutProseThreshold {
            identifier: register.clone(),
        });
    }
    Ok(())
}

/// Checks every entry's uniqueness and named evidence.
fn check_entries(
    entries: &[ThresholdEntry],
    document: &str,
    sources: &[(&str, &str)],
) -> Result<(), ThresholdError> {
    let mut seen_tests: Vec<(String, String)> = Vec::new();
    let mut seen_procedures: Vec<String> = Vec::new();
    for entry in entries {
        match &entry.target {
            Target::Test { file, tests } => {
                let key = (entry.identifier.clone(), file.clone());
                if seen_tests.contains(&key) {
                    return Err(ThresholdError::DuplicateEntry {
                        identifier: key.0,
                        file: key.1,
                    });
                }
                seen_tests.push(key);
                check_tests(file, tests, sources)?;
            }
            Target::Procedure { heading } => {
                if seen_procedures.contains(&entry.identifier) {
                    return Err(ThresholdError::DuplicateProcedure {
                        identifier: entry.identifier.clone(),
                    });
                }
                seen_procedures.push(entry.identifier.clone());
                if !has_heading(document, heading) {
                    return Err(ThresholdError::MissingHeading {
                        heading: heading.clone(),
                    });
                }
            }
        }
    }
    Ok(())
}

/// Checks that each named test exists and, in the allocation binary, runs.
fn check_tests(
    file: &str,
    tests: &[String],
    sources: &[(&str, &str)],
) -> Result<(), ThresholdError> {
    let loaded: Vec<&str> = sources
        .iter()
        .filter(|(path, _)| *path == file)
        .map(|(_, source)| *source)
        .collect();
    if loaded.is_empty() {
        return Err(ThresholdError::FileNotLoaded {
            file: file.to_owned(),
        });
    }
    if let Some(problem) = tests
        .iter()
        .find_map(|test| test_problem(file, test, &loaded))
    {
        return Err(problem);
    }
    Ok(())
}

/// Returns the first problem a named test has, or `None` when it is valid.
fn test_problem(file: &str, test: &str, loaded: &[&str]) -> Option<ThresholdError> {
    let needle = format!("fn {test}(");
    if !loaded.iter().any(|source| source.contains(&needle)) {
        return Some(ThresholdError::MissingTest {
            test: test.to_owned(),
            file: file.to_owned(),
        });
    }
    if file.contains(ALLOCATION_TARGET) && !CHECK_REGISTRY.contains(&format!("{test},")) {
        return Some(ThresholdError::UnregisteredCheck {
            test: test.to_owned(),
        });
    }
    None
}

/// Reports whether `document` has a heading with exactly `heading` as its text.
fn has_heading(document: &str, heading: &str) -> bool {
    document
        .lines()
        .filter_map(heading_text)
        .any(|text| text == heading)
}

/// Returns a heading line's text without its leading hashes.
fn heading_text(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('#')?;
    Some(rest.trim_start_matches('#').trim())
}

#[cfg(test)]
#[path = "threshold_register/tests.rs"]
mod tests;
