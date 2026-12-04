//! Executable contracts for the documents a new user reads first.
//!
//! The shared loader requires a marker on every fence, and Rust fences run as
//! doctests through `src/tested_documentation.rs`. This suite holds the README,
//! the users' guide, and the current migration guide to more than that: which
//! fences exist, that each language has a validator, that no Rust fence is
//! ignored or hides a line from its reader, that shell and manifest fences match
//! this repository, and that the links between the documents resolve.

#![forbid(unsafe_code)]

#[path = "documentation_examples_tests/example_validation.rs"]
mod example_validation;

#[path = "documentation_examples_tests/hostile_login_server.rs"]
mod hostile_login_server;

#[path = "documentation_examples_tests/links.rs"]
mod links;

#[path = "common/repo_access.rs"]
mod repo_access;

#[path = "documentation_examples_tests/shell_commands.rs"]
mod shell_commands;

#[path = "common/tested_examples.rs"]
mod tested_examples;

use std::collections::BTreeSet;

use repo_access::read_repo_file;
use tested_examples::{TestedExample, load_documents};

/// The documents a new user reads first, which this suite holds to its contracts.
const DOCUMENTS: &[&str] = &[
    "README.md",
    "docs/users-guide.md",
    "docs/v0-4-0-migration-guide.md",
];

/// The release these documents describe, which is the one this tree builds.
const DOCUMENTED_RELEASE: &str = env!("CARGO_PKG_VERSION");

const CARGO_MANIFEST: &str = include_str!("../Cargo.toml");

/// Every published example, so that adding or removing one is a deliberate act.
const EXPECTED_EXAMPLE_IDS: &[&str] = &[
    "guide-allocator",
    "guide-client-call-streaming",
    "guide-client-connect",
    "guide-client-correlation",
    "guide-client-error-mapping",
    "guide-client-fragmentation",
    "guide-client-frame-codec",
    "guide-client-hooks",
    "guide-client-lifecycle",
    "guide-client-multiplex",
    "guide-client-pool",
    "guide-client-preamble",
    "guide-client-preamble-greeting",
    "guide-client-receiving-pushes",
    "guide-client-send-streaming",
    "guide-client-streaming-header",
    "guide-client-supplied-transport",
    "guide-client-tracing",
    "guide-client-typed-with",
    "guide-close-after-reply",
    "guide-close-connection",
    "guide-connection-actor",
    "guide-connection-state",
    "guide-const-client",
    "guide-const-config",
    "guide-const-push-builder",
    "guide-custom-envelope",
    "guide-decode-eof",
    "guide-dependencies",
    "guide-fallback-route-example",
    "guide-first-server",
    "guide-fragmentation-config",
    "guide-fragmenter",
    "guide-frame-codec",
    "guide-inactivity-deadline",
    "guide-inactivity-protocol",
    "guide-lifecycle-hooks",
    "guide-max-concurrent-assemblies",
    "guide-memory-budgets",
    "guide-message-assembler",
    "guide-message-assembly-config",
    "guide-message-assembly-state",
    "guide-message-series",
    "guide-middleware-from-fn",
    "guide-middleware-transform",
    "guide-middleware-versions",
    "guide-prepared-app",
    "guide-prometheus-dependency",
    "guide-prometheus-recorder",
    "guide-protocol-hooks",
    "guide-push-queues",
    "guide-recovery-hook",
    "guide-request-body",
    "guide-request-journey",
    "guide-response-channel",
    "guide-response-follow-ups",
    "guide-response-route",
    "guide-response-route-stream",
    "guide-response-stream",
    "guide-routes",
    "guide-run-client-example",
    "guide-send-response",
    "guide-server-configuration",
    "guide-server-preamble",
    "guide-server-preamble-context",
    "guide-server-push",
// refused_by: statement_fold · collision: none (1 contested hunk(s), neither side deleted the other's lines)
    "guide-server-raw-handover",
    "guide-server-typed-preamble",
    "guide-session-registry",
    "guide-shared-state",
    "guide-state-max-concurrent-assemblies",
    "guide-stop-with-drain",
    "guide-streaming-request-handler",
    "guide-testing-dependencies",
    "guide-testing-connector",
    "guide-testing-fixtures",
    "guide-testing-observability",
    "guide-testing-pair",
    "guide-testing-partial-frames",
    "guide-testing-reassembly",
    "guide-testing-slow-io",
    "guide-tracing-subscriber",
    "guide-typed-protocol-error",
    "migration-assembly-error-match",
    "migration-before-send-order",
    "migration-client-error-match",
    "migration-client-hooks-after",
    "migration-client-hooks-before",
    "migration-client-preamble-opt-out",
    "migration-client-preamble-rejection",
    "migration-client-preamble-write",
    "migration-connection-view-after",
    "migration-connection-view-before",
    "migration-connection-view-named-function",
    "migration-copied-bytes-after",
    "migration-copied-bytes-before",
    "migration-dependencies",
    "migration-erased-protocol-error",
    "migration-extractors-after",
    "migration-extractors-before",
    "migration-fixed-header-example",
    "migration-fragmentation-config",
    "migration-max-concurrent-assemblies",
    "migration-message-assembler-after",
    "migration-message-assembler-before",
    "migration-message-assembly-config",
    "migration-observability-dependencies",
    "migration-per-connection-state",
    "migration-pool-closed",
    "migration-preamble-timeout",
    "migration-prepared-app",
    "migration-prepared-test-drivers",
    "migration-protocol-error",
    "migration-protocol-hooks-after",
    "migration-protocol-hooks-before",
    "migration-reassembler-new",
    "migration-response-close-after",
    "migration-response-follow-up-match",
    "migration-server-from-app",
    "migration-server-lifecycle-harness",
    "migration-state-max-concurrent-assemblies",
    "migration-streaming-request-route",
    "readme-dependencies",
    "readme-first-server",
    "readme-new-project",
    "readme-run-echo-client",
    "readme-run-echo-server",
    "readme-run-first-server",
];

/// Read one of [`DOCUMENTS`].
fn read_document(path: &str) -> String {
    read_repo_file(path).expect("a documented file should be readable")
}

/// Load every example in [`DOCUMENTS`].
fn load_documented_examples() -> Vec<TestedExample> {
    let contents: Vec<_> = DOCUMENTS
        .iter()
        .map(|path| (*path, read_document(path)))
        .collect();
    let documents: Vec<_> = contents
        .iter()
        .map(|(path, text)| (*path, text.as_str()))
        .collect();
    load_documents(&documents).expect("documents should load")
}

fn parsed_manifest() -> toml::Table {
    CARGO_MANIFEST
        .parse()
        .expect("Cargo.toml should parse as TOML")
}

#[test]
fn every_documented_fence_has_a_known_unique_identifier() {
    let examples = load_documented_examples();
    let actual: BTreeSet<_> = examples.iter().map(|example| example.id.as_str()).collect();
    let expected: BTreeSet<_> = EXPECTED_EXAMPLE_IDS.iter().copied().collect();
    assert_eq!(actual, expected, "documented example registry drifted");
}

#[test]
fn the_readme_links_the_badge_and_the_home_page_in_the_manifest() {
    let manifest = parsed_manifest();
    let homepage = manifest
        .get("package")
        .and_then(|package| package.get("homepage"))
        .and_then(toml::Value::as_str)
        .expect("Cargo.toml should declare a homepage");
    let readme = read_document("README.md");
    assert!(readme.contains(&format!("Website: <{homepage}>")));
    assert!(
        readme.contains(&format!("Wireframe v{DOCUMENTED_RELEASE}")),
        "the README should describe the release this tree builds"
    );
    assert!(readme.contains("https://img.shields.io/crates/v/wireframe"));
    assert!(readme.contains("https://crates.io/crates/wireframe"));
}
