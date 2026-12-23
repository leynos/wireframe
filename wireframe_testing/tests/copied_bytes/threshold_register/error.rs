//! Error type for the threshold register.
//!
//! Kept apart from the checker so the checker file stays within the
//! repository's 400-line limit. The variants are part of the checker's test
//! contract: each negative control asserts the specific variant its defect
//! produces.

use crate::doc_register::RegisterError;

/// Why the threshold register does not match the document.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ThresholdError {
    /// The shared register parser rejected the block.
    Register(RegisterError),
    /// An entry names a threshold but no kind.
    MissingKind {
        /// The entry's first span.
        identifier: String,
    },
    /// An entry names a kind this checker does not know.
    UnknownKind {
        /// The threshold identifier.
        identifier: String,
        /// The unrecognized kind.
        kind: String,
    },
    /// A `test` entry names no file.
    MissingFile {
        /// The threshold identifier.
        identifier: String,
    },
    /// A `test` entry names no test after its file.
    TestWithoutNames {
        /// The threshold identifier.
        identifier: String,
    },
    /// A `procedure` entry names no heading.
    ProcedureWithoutHeading {
        /// The threshold identifier.
        identifier: String,
    },
    /// A `procedure` entry names more than one heading.
    ProcedureWithExtraSpans {
        /// The threshold identifier.
        identifier: String,
    },
    /// The same threshold names the same file twice.
    DuplicateEntry {
        /// The threshold identifier.
        identifier: String,
        /// The repeated file.
        file: String,
    },
    /// A threshold has more than one procedure entry.
    DuplicateProcedure {
        /// The threshold identifier.
        identifier: String,
    },
    /// The prose states a threshold identifier twice.
    DuplicateProseThreshold {
        /// The repeated identifier.
        identifier: String,
    },
    /// The prose states a threshold the register does not cover.
    ProseThresholdWithoutEntry {
        /// The uncovered identifier.
        identifier: String,
    },
    /// The register covers a threshold the prose does not state.
    EntryWithoutProseThreshold {
        /// The unmatched identifier.
        identifier: String,
    },
    /// A named test is absent from a loaded file.
    MissingTest {
        /// The test name.
        test: String,
        /// The file it was expected in.
        file: String,
    },
    /// A named file is not in the checker's source list.
    FileNotLoaded {
        /// The unloaded file.
        file: String,
    },
    /// An allocation-binary check exists but is not registered.
    UnregisteredCheck {
        /// The unregistered check function.
        test: String,
    },
    /// A named procedure heading is absent from the document.
    MissingHeading {
        /// The absent heading.
        heading: String,
    },
    /// A required document section is absent.
    MissingSection {
        /// The absent heading.
        heading: String,
    },
    /// The prose section states no threshold.
    NoProseThresholds,
}

impl From<RegisterError> for ThresholdError {
    fn from(error: RegisterError) -> Self { Self::Register(error) }
}
