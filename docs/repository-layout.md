# Repository layout

The repository is a Rust workspace with a root library, a Loom model crate, a
verification crate, and shared test support. Its main areas are:

- `src/` contains the published `wireframe` library.
- `crates/wireframe-loom/` contains Loom models of the synchronization the
  connection actor shares with its producers. The package holds no library code
  of its own: its integration tests compile only under `--cfg loom`, so an
  ordinary `cargo test` skips them, and `make test-loom` runs them. See
  [Loom models](developers-guide.md#loom-models).
- `crates/wireframe-verification/` contains verification support.
- `crates/wireframe-toys/` is the unpublished workspace member holding the
  Modbus TCP and Hotline toy adapters, their hand-authored fixtures and their
  runnable binaries. Protocol-specific parsing stays here; `src/` keeps no
  protocol branches.
- `verus/` holds standalone Verus proof files; `make verus` runs the list in
  `VERUS_PROOF_FILES` through `prover-tools verus run`.
- `wireframe_testing/` contains shared test fixtures and helpers.
- `tests/` contains integration and behaviour-driven tests. An
  integration-test root laid out as `tests/<name>/mod.rs` needs an explicit
  `[[test]]` entry in `Cargo.toml`, because Cargo auto-discovers `tests/*.rs`
  and `tests/<name>/main.rs` but not `tests/<name>/mod.rs`. Without the entry
  the root is silently not built or run.
- `tests/feature_gate/` is a standalone Cargo package, not a workspace member,
  that depends on `wireframe` alone. It is the only place a feature-gated API
  can be observed as absent: trybuild forwards the harness features to its
  fixture and the workspace's `wireframe_testing` dev-dependency enables
  `test-support` for every fixture. `make test-feature-gate` drives it. Because
  it declares its own `[workspace]`, it cannot inherit `[workspace.lints]` and
  hand-copies the tables it needs, including `unsafe_code = "forbid"`. See
  [unsafe-code boundary verification](rust-boundary-verification.md).
- `scripts/` contains the repository checks that need a shell or a second
  compile: `check-feature-gate.sh`, `check-unsafe-boundary.sh`, and
  `doctest-benchmark.sh`. `make unsafe-boundary` runs the second of these.
- `tools/dev-fast/config.toml` is the explicitly selected development Cargo
  configuration. The
  [development builds](developers-guide.md#development-builds) section
  documents Make targets and toolchain requirements.
- `scripts/release/` records a release candidate and verifies what was
  published. See [its README](../scripts/release/README.md);
  `make test-release-scripts` runs its tests.
- `lading.toml` and `tools/lading/` configure and pin the release tool. The
  [release guide](releasing-crates.md) documents the procedure.
- `docs/` contains design documents, decisions, guides, and reference material.
- `.github/` contains CI workflows and repository automation.
