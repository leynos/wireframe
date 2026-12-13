//! Checks the inversion register against the tests it names.
//!
//! The register in `docs/zero-copy-benchmark-baselines.md` records which test
//! each roadmap item flips. A register that names a renamed or deleted test
//! would keep passing while enforcing nothing, so these tests parse the
//! register and look for every named function in the file it names. The parser
//! is also exercised against synthetic registers, because the real document
//! cannot express a malformed entry.
//!
//! This module also couples the shared-payload witness's `SERIALIZER_OUTPUT`
//! switch to the `11.1.2` checkbox in `docs/roadmap.md`. Ticking the roadmap
//! item while the switch still says `Materialized` fails `make test`.

use super::{
    doc_register::{
        self,
        Doc,
        FunctionName,
        LoadedSource,
        RegisterEntry,
        RegisterError,
        SourceFile,
    },
    witness::{SERIALIZER_OUTPUT, SerializerOutput},
};

/// Marker name for the inversion register.
const REGISTER_NAME: &str = "inversion-register";

/// Marker opening the machine-readable part of the inversion register.
const REGISTER_START: &str = "<!-- inversion-register:start -->";

/// Marker closing the machine-readable part of the inversion register.
const REGISTER_END: &str = "<!-- inversion-register:end -->";

/// The roadmap item that flips the shared-payload witness.
const ROADMAP_ITEM: &str = "11.1.2.";

/// One test the register expects to flip when a roadmap item lands.
#[derive(Debug, PartialEq, Eq)]
struct Inversion {
    /// Name of the test function.
    test: String,
    /// Repository-relative path of the file that defines it.
    file: String,
    /// Prose after the entry's em dash.
    prose: String,
}

/// Why the inversion register does not match its sources.
#[derive(Debug, PartialEq, Eq)]
enum InversionError {
    /// The shared register parser rejected the block.
    Parser(RegisterError),
    /// An item does not carry a test name and a file.
    MissingTestAndFile {
        /// The item text, used in the diagnostic.
        item: String,
    },
    /// A named file is not in the checker's source list.
    FileNotLoaded {
        /// The unloaded file.
        file: String,
    },
    /// A named test is absent from a loaded file.
    TestMissing {
        /// The test name.
        test: String,
        /// The file it was expected in.
        file: String,
    },
    /// An entry's prose names no roadmap item.
    NoRoadmapItem {
        /// The test name, used in the diagnostic.
        test: String,
    },
}

impl From<RegisterError> for InversionError {
    fn from(error: RegisterError) -> Self { Self::Parser(error) }
}

/// The register's own file, read at compile time so deleting it is a build
/// error rather than a silently skipped check.
const BASELINES_DOC: &str = include_str!("../../../docs/zero-copy-benchmark-baselines.md");

/// The copied-byte target's root.
const THIS_SOURCE: &str = include_str!("../copied_bytes.rs");
/// The generated-property module.
const PROPERTIES_SOURCE: &str = include_str!("properties.rs");
/// The shared-payload witness assertions.
const SHARED_TESTS_SOURCE: &str = include_str!("shared_payload.rs");
/// The witness helper module, included for completeness.
const WITNESS_SOURCE: &str = include_str!("../witness/shared_payload.rs");
/// The hand-off checks in the allocation binary.
const HANDOFF_SOURCE: &str = include_str!("../pipeline_allocation_invariants/checks/handoff.rs");
/// The shared-payload allocation check.
const SHARED_CHECK_SOURCE: &str =
    include_str!("../pipeline_allocation_invariants/checks/shared.rs");
/// The Bincode allocation guard.
const GUARDS_SOURCE: &str = include_str!("../pipeline_allocation_invariants/checks/guards.rs");

/// Sources a register entry may name.
const SOURCES: [LoadedSource<'static>; 7] = [
    LoadedSource::new("wireframe_testing/tests/copied_bytes.rs", THIS_SOURCE),
    LoadedSource::new("wireframe_testing/tests/copied_bytes.rs", PROPERTIES_SOURCE),
    LoadedSource::new(
        "wireframe_testing/tests/copied_bytes/shared_payload.rs",
        SHARED_TESTS_SOURCE,
    ),
    LoadedSource::new(
        "wireframe_testing/tests/witness/shared_payload.rs",
        WITNESS_SOURCE,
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
];

/// Extracts the register's entries.
fn inversion_entries(register: Doc<'_>) -> Result<Vec<Inversion>, InversionError> {
    doc_register::register_entries(register.text(), REGISTER_NAME)?
        .into_iter()
        .map(|entry| {
            let RegisterEntry { spans, prose } = entry;
            match (spans.first(), spans.get(1)) {
                (Some(test), Some(file)) => Ok(Inversion {
                    test: test.clone(),
                    file: file.clone(),
                    prose,
                }),
                _ => Err(InversionError::MissingTestAndFile {
                    item: format!("{spans:?}"),
                }),
            }
        })
        .collect()
}

/// Reports every entry that does not name a roadmap item and a real test.
///
/// The same path may appear more than once, because a target split into modules
/// still registers its tests under the target root. Every source at the named
/// path is searched, so a split does not silently drop an entry.
fn register_problems(
    register: Doc<'_>,
    sources: &[LoadedSource<'_>],
) -> Result<Vec<InversionError>, InversionError> {
    Ok(inversion_entries(register)?
        .into_iter()
        .filter_map(|entry| problem_for(entry, sources))
        .collect())
}

/// Returns the first problem an entry has, or `None` when it is valid.
fn problem_for(entry: Inversion, sources: &[LoadedSource<'_>]) -> Option<InversionError> {
    if !names_roadmap_item(&entry.prose) {
        return Some(InversionError::NoRoadmapItem { test: entry.test });
    }
    let file = SourceFile(entry.file);
    let loaded: Vec<&LoadedSource<'_>> = sources
        .iter()
        .filter(|source| source.is_at(&file))
        .collect();
    if loaded.is_empty() {
        return Some(InversionError::FileNotLoaded { file: file.0 });
    }
    let name = FunctionName::new(entry.test);
    if !loaded.iter().any(|source| source.defines(&name)) {
        return Some(InversionError::TestMissing {
            test: name.0,
            file: file.0,
        });
    }
    None
}

/// Reports whether the prose names a roadmap item such as `11.1.2`.
fn names_roadmap_item(prose: &str) -> bool {
    prose.split('`').skip(1).step_by(2).any(is_roadmap_item)
}

/// Reports whether a backticked span has a numeric dotted roadmap-item shape.
fn is_roadmap_item(span: &str) -> bool {
    let parts: Vec<&str> = span.split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

/// `docs/roadmap.md`, read at compile time so the coupling cannot be skipped.
const ROADMAP_DOC: &str = include_str!("../../../docs/roadmap.md");

/// Returns whether a roadmap item is ticked.
fn roadmap_item_is_ticked(roadmap: &str, item: &str) -> Result<bool, String> {
    let needle = format!("] {item}");
    let matching: Vec<&str> = roadmap
        .lines()
        .filter(|line| line.starts_with("- [") && line.contains(needle.as_str()))
        .collect();
    match matching.as_slice() {
        [line] => Ok(line.starts_with("- [x]")),
        [] => Err(format!("docs/roadmap.md has no item `{item}`")),
        _ => Err(format!("docs/roadmap.md has more than one item `{item}`")),
    }
}

/// Checks the witness switch against the roadmap checkbox.
fn switch_matches_roadmap(roadmap: &str, switch: SerializerOutput) -> Result<(), String> {
    let is_ticked = roadmap_item_is_ticked(roadmap, ROADMAP_ITEM)?;
    if is_ticked && switch != SerializerOutput::Shared {
        return Err(format!(
            "roadmap item `{ROADMAP_ITEM}` is ticked but SERIALIZER_OUTPUT is `{switch:?}`; set \
             it to `Shared` in the witness"
        ));
    }
    Ok(())
}

#[test]
fn inversion_register_names_real_tests() {
    let problems =
        register_problems(Doc(BASELINES_DOC), &SOURCES).expect("the register must parse");
    assert!(
        problems.is_empty(),
        "the inversion register has problems: {problems:?}"
    );

    let entries = inversion_entries(Doc(BASELINES_DOC)).expect("the register parses");
    assert!(
        entries
            .iter()
            .any(|entry| entry.test == "inbound_decode_copies_the_payload_once"),
        "the register must name the inbound decode assertion"
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry.test == "shared_payload_output_matches_the_switch"),
        "the register must name the shared-payload witness"
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry.test == "shared_payload_allocation_matches_the_switch"),
        "the register must name the shared-payload allocation check"
    );
}

#[test]
fn switch_tracks_roadmap_item_11_1_2() {
    switch_matches_roadmap(ROADMAP_DOC, SERIALIZER_OUTPUT)
        .expect("the witness switch must track roadmap item 11.1.2");
}

#[test]
fn a_ticked_item_with_a_materialized_switch_is_rejected() {
    let roadmap = "- [x] 11.1.2. Deliver shared serializer output\n";

    assert!(
        switch_matches_roadmap(roadmap, SerializerOutput::Materialized).is_err(),
        "a ticked 11.1.2 must reject a materialized switch"
    );
}

#[test]
fn a_missing_roadmap_item_is_rejected() {
    let roadmap = "- [ ] 11.1.1. Convert internal packet payload storage\n";

    assert!(
        switch_matches_roadmap(roadmap, SerializerOutput::Materialized).is_err(),
        "a roadmap without 11.1.2 must fail rather than pass silently"
    );
}

/// One malformed register that must produce a specific problem.
struct BadEntry {
    /// The register body between the markers.
    body: &'static str,
    /// The sources the checker searches.
    source_path: &'static str,
    /// The problem the entry must produce.
    expected: fn() -> InversionError,
}

#[test]
fn malformed_entries_are_reported() {
    let cases = [
        BadEntry {
            body: "- `absent_test` in `some/file.rs` — flips at item `11.1.2`",
            source_path: "some/file.rs",
            expected: || InversionError::TestMissing {
                test: "absent_test".to_owned(),
                file: "some/file.rs".to_owned(),
            },
        },
        BadEntry {
            body: "- `present_test` in `some/file.rs` — flips at item `11.1.2`",
            source_path: "other/file.rs",
            expected: || InversionError::FileNotLoaded {
                file: "some/file.rs".to_owned(),
            },
        },
        BadEntry {
            body: "- `present_test` in `some/file.rs` — flips eventually",
            source_path: "some/file.rs",
            expected: || InversionError::NoRoadmapItem {
                test: "present_test".to_owned(),
            },
        },
    ];

    for case in cases {
        let register = format!("{REGISTER_START}\n{}\n{REGISTER_END}\n", case.body);
        let sources = [LoadedSource::new(case.source_path, "fn present_test() {}")];
        let problems = register_problems(Doc(&register), &sources).expect("the register parses");

        assert_eq!(
            problems,
            vec![(case.expected)()],
            "the entry `{}` must report exactly its own problem",
            case.body
        );
    }
}

#[test]
fn a_wrapped_register_entry_is_parsed() {
    // The baseline document wraps each entry after `in`, so this is the format
    // the check actually has to read.
    let register = format!(
        "{REGISTER_START}\n- `present_test` in\n  `some/file.rs` — flips at item \
         `11.1.2`\n{REGISTER_END}\n"
    );
    let sources = [LoadedSource::new("some/file.rs", "fn present_test() {}")];

    assert!(
        register_problems(Doc(&register), &sources)
            .expect("the register parses")
            .is_empty(),
        "a wrapped entry must be joined before its spans are read"
    );
}

#[test]
fn a_register_without_markers_is_rejected() {
    assert!(
        matches!(
            inversion_entries(Doc("- `present_test` in `some/file.rs`")),
            Err(InversionError::Parser(
                RegisterError::MissingStartMarker { .. }
            ))
        ),
        "a register without markers must be an error, not an empty entry list"
    );
}

#[test]
fn an_entry_without_both_spans_is_rejected() {
    let register = format!("{REGISTER_START}\n- `present_test` only\n{REGISTER_END}\n");

    assert!(
        matches!(
            inversion_entries(Doc(&register)),
            Err(InversionError::MissingTestAndFile { .. })
        ),
        "an entry that does not name a test and a file must be reported"
    );
}
