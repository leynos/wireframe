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
#[path = "threshold_register/prose.rs"]
mod prose;

pub(crate) use self::prose::THRESHOLDS_HEADING;
use self::{error::ThresholdError, prose::has_heading};
use super::doc_register::{
    self,
    Doc,
    FunctionName,
    Heading,
    Identifier,
    LoadedSource,
    RegisterEntry,
};

/// Marker name for the threshold register.
const REGISTER_NAME: &str = "threshold-register";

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
/// The roadmap-coupling module.
const ROADMAP_COUPLING_SOURCE: &str = include_str!("roadmap_coupling.rs");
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
const SOURCES: [LoadedSource<'static>; 10] = [
    LoadedSource::new(
        "wireframe_testing/tests/copied_bytes.rs",
        COPIED_BYTES_SOURCE,
    ),
    LoadedSource::new(
        "wireframe_testing/tests/copied_bytes/inversion_register.rs",
        INVERSION_SOURCE,
    ),
    LoadedSource::new(
        "wireframe_testing/tests/copied_bytes/roadmap_coupling.rs",
        ROADMAP_COUPLING_SOURCE,
    ),
    LoadedSource::new(
        "wireframe_testing/tests/copied_bytes/properties.rs",
        PROPERTIES_SOURCE,
    ),
    LoadedSource::new(
        "wireframe_testing/tests/copied_bytes/shared_payload.rs",
        SHARED_TESTS_SOURCE,
    ),
    LoadedSource::new(
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/handoff.rs",
        HANDOFF_SOURCE,
    ),
    LoadedSource::new(
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/shared.rs",
        SHARED_CHECK_SOURCE,
    ),
    LoadedSource::new(
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/guards.rs",
        GUARDS_SOURCE,
    ),
    LoadedSource::new(
        "wireframe_testing/tests/pipeline_allocation_invariants/checks/stages.rs",
        STAGES_SOURCE,
    ),
    LoadedSource::new(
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
        heading: Heading,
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
    register_document: Doc<'_>,
    prose_document: Doc<'_>,
    sources: &[LoadedSource<'_>],
) -> Result<(), ThresholdError> {
    let entries = threshold_entries(register_document)?;
    let prose_ids = prose::prose_threshold_ids(prose_document)?;
    check_coverage(&entries, &prose_ids)?;
    check_entries(&entries, prose_document, sources)
}

/// The whole-document validation over the real baselines file.
///
/// # Errors
///
/// Returns [`ThresholdError`] when the live register and prose disagree.
pub(crate) fn validate_baselines(documents: Doc<'_>) -> Result<(), ThresholdError> {
    validate(documents, documents, &SOURCES)
}

/// Parses every threshold entry in the register.
fn threshold_entries(register: Doc<'_>) -> Result<Vec<ThresholdEntry>, ThresholdError> {
    doc_register::register_entries(register.text(), REGISTER_NAME)?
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
        "test" => read_test(identifier, spans),
        "procedure" => read_procedure(identifier, spans),
        other => Err(ThresholdError::UnknownKind {
            identifier,
            kind: other.to_owned(),
        }),
    }
}

/// Reads a `test` entry's file and one or more test names.
fn read_test(
    identifier: String,
    mut spans: std::vec::IntoIter<String>,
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

/// Reads a `procedure` entry's single heading.
fn read_procedure(
    identifier: String,
    mut spans: std::vec::IntoIter<String>,
) -> Result<ThresholdEntry, ThresholdError> {
    let Some(heading) = spans.next() else {
        return Err(ThresholdError::ProcedureWithoutHeading { identifier });
    };
    if spans.next().is_some() {
        return Err(ThresholdError::ProcedureWithExtraSpans { identifier });
    }
    Ok(ThresholdEntry {
        identifier,
        target: Target::Procedure {
            heading: Heading::owned(heading),
        },
    })
}

/// Checks that the prose and register identifier sets are equal.
fn check_coverage(
    entries: &[ThresholdEntry],
    prose_ids: &[Identifier],
) -> Result<(), ThresholdError> {
    let mut register_ids: Vec<String> = entries
        .iter()
        .map(|entry| entry.identifier.clone())
        .collect();
    register_ids.sort();
    register_ids.dedup();
    let prose_texts: Vec<&str> = prose_ids.iter().map(|id| id.0.as_str()).collect();
    if let Some(prose) = prose_texts
        .iter()
        .find(|prose| !register_ids.iter().any(|id| id == *prose))
    {
        return Err(ThresholdError::ProseThresholdWithoutEntry {
            identifier: (*prose).to_owned(),
        });
    }
    if let Some(register) = register_ids
        .iter()
        .find(|register| !prose_texts.contains(&register.as_str()))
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
    document: Doc<'_>,
    sources: &[LoadedSource<'_>],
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
                        heading: heading.as_str().to_owned(),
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
    sources: &[LoadedSource<'_>],
) -> Result<(), ThresholdError> {
    let source_file = super::doc_register::SourceFile(file.to_owned());
    let loaded: Vec<&LoadedSource<'_>> = sources
        .iter()
        .filter(|source| source.is_at(&source_file))
        .collect();
    if loaded.is_empty() {
        return Err(ThresholdError::FileNotLoaded {
            file: file.to_owned(),
        });
    }
    if let Some(problem) = tests
        .iter()
        .find_map(|test| test_problem(&source_file, test, &loaded))
    {
        return Err(problem);
    }
    Ok(())
}

/// Returns the first problem a named test has, or `None` when it is valid.
fn test_problem(
    file: &super::doc_register::SourceFile,
    test: &str,
    loaded: &[&LoadedSource<'_>],
) -> Option<ThresholdError> {
    let name = FunctionName::new(test);
    if !loaded.iter().any(|source| source.defines(&name)) {
        return Some(ThresholdError::MissingTest {
            test: test.to_owned(),
            file: file.0.clone(),
        });
    }
    if file.as_str().contains(ALLOCATION_TARGET) && !registered_check(CHECK_REGISTRY, test) {
        return Some(ThresholdError::UnregisteredCheck {
            test: test.to_owned(),
        });
    }
    None
}

/// Reports whether `test` is a member of the allocation binary's `CHECKS`.
///
/// Each `CHECKS` element pairs a display label with the check function. A plain
/// `contains` search over the whole file would also match the function's import
/// line, so removing a check from `CHECKS` while keeping its import would still
/// pass. This reads only the array body and matches the function identifier at
/// the end of a pairing line, a shape an import line never has.
fn registered_check(registry: &str, test: &str) -> bool {
    let Some((_, body)) = registry.split_once("const CHECKS") else {
        return false;
    };
    let Some((members, _)) = body.split_once("];") else {
        return false;
    };
    members.contains(&format!("\n        {test},\n"))
}

#[cfg(test)]
#[path = "threshold_register/tests.rs"]
mod tests;
