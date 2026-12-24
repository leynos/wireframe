.PHONY: help all clean test prepare-nested-builds prepare-compile-error prepare-connector-ui prepare-loom-api-surface test-doc test-documentation-contracts test-wireframe-testing test-ui test-feature-gate test-pool-no-metrics unsafe-boundary bless-ui test-workflow-contracts test-loom doctest-benchmark
.PHONY: lint-python-docs
.PHONY: bench-codec bench-runtime-ownership bench build dev-build dev-test release lint fmt check-fmt markdownlint nixie typecheck
.PHONY: spelling
.PHONY: test-msrv package-crates publish-check test-release-scripts
.PHONY: install-lading publish-crates
# Kept off the build/test line above so that unrelated edits to that long line
# cannot collide with the lint targets during a stack restack.
.PHONY: lint-doc lint-clippy lint-whitaker
.PHONY: install-whitaker
.PHONY: install-kani check-kani-version install-verus run-verus test-verification kani \
	kani-full verus formal-pr formal-nightly formal

CRATE ?= wireframe
CARGO ?= cargo
BUILD_JOBS ?=
DEV_FAST_CONFIG := tools/dev-fast/config.toml
DEV_FAST := --config $(DEV_FAST_CONFIG)
# `mold` is a native Linux linker, so select it only when both the host and
# effective Cargo target are Linux. Make carries the flag in RUSTFLAGS rather
# than leaving it to the dev-fast fragment because Cargo compares a
# `[target.<cfg>]` table against the compilation target, not the host; only
# Make can tell whether the machine doing the build actually has `mold`.
# `host-tuple` names the host's own triple, so it takes the host's OS. Standard
# Rust target triples encode Linux as `-unknown-linux-`; callers using
# a custom or non-standard target, or a `build.target` set in Cargo's own
# configuration (which Make cannot read), can name the target's OS with
# CARGO_BUILD_TARGET_OS, which wins whether or not CARGO_BUILD_TARGET is set.
CARGO_BUILD_TARGET_OS ?=
# The machine doing the build; overridable so a contract can read the recipes a
# non-Linux host would run.
BUILD_HOST_OS ?= $(shell uname -s)
DEV_EFFECTIVE_TARGET_OS = $(or $(CARGO_BUILD_TARGET_OS),$(if $(filter-out host-tuple,$(CARGO_BUILD_TARGET)),$(if $(findstring -unknown-linux-,$(CARGO_BUILD_TARGET)),Linux),$(BUILD_HOST_OS)))
DEV_LINUX_LINK_ARG := $(if $(filter Linux,$(BUILD_HOST_OS)),$(if $(filter Linux,$(DEV_EFFECTIVE_TARGET_OS)),-Clink-arg=-fuse-ld=mold))
# The build standard's parallel frontend. `.cargo/config.toml` carries it and
# `mold` in its `rustflags` sources, but an assigned `RUSTFLAGS` replaces those
# sources, so every development recipe below restates both.
DEV_THREADS_FLAG ?= -Zthreads=8
DEV_STANDARD_FLAGS = $(DEV_THREADS_FLAG) $(DEV_LINUX_LINK_ARG)
DEV_WARNING_FLAGS = $(strip $(RUSTFLAGS) -D warnings $(DEV_STANDARD_FLAGS))
DEV_BUILD_FLAGS = $(strip $(RUSTFLAGS) $(DEV_STANDARD_FLAGS))
# Release builds take neither flag: assigning `RUSTFLAGS`, even to an empty
# inherited value, displaces every `rustflags` source in the configuration.
RELEASE_BUILD_ENV = RUSTFLAGS="$${RUSTFLAGS-}"
DEV_BUILD_ENV = RUSTFLAGS="$(DEV_BUILD_FLAGS)"
# The documentation contract launches these examples as applications.
BUILD_DOCUMENTATION_EXAMPLES = RUSTFLAGS="$(DEV_WARNING_FLAGS)" $(CARGO) $(DEV_FAST) \
	build --example echo --example client_echo_login --all-features $(BUILD_JOBS)
CLIPPY_FLAGS ?= --workspace --all-targets --all-features -- -D warnings
DOC_FLAGS ?= --workspace --all-features --no-deps
RUSTDOC_FLAGS ?= --cfg docsrs -D warnings
MDLINT ?= $(shell command -v markdownlint-cli2 2>/dev/null || printf '%s' "$$HOME/.bun/bin/markdownlint-cli2")
# `make fmt` and `make check-fmt` call mdtablefix directly. `--git` selects the
# Markdown files Git tracks and `--include-untracked` adds the untracked files
# Git does not ignore, so a new document is formatted before it is staged.
# Both modes need mdtablefix 0.6.0 or later; CI pins the version at the
# install-mdtablefix step.
MDTABLEFIX ?= mdtablefix
MDTABLEFIX_SELECT = --git --include-untracked
MDTABLEFIX_RULES = --wrap --renumber --breaks --ellipsis --fences
WHITAKER ?= whitaker
# Whitaker pin
#
# Every component of the lint suite that `make install-whitaker` installs is
# pinned here, in one place, so a reviewed bump is a single edit. CI does not
# read these pins: it installs through the shared action and takes the rolling
# suite. `WHITAKER_SUITE_REV` is a full commit on
# `leynos/whitaker`'s default branch rather than a floating release tag: the
# rolling tag moves, and a moving suite would change a contributor's lint
# results without a reviewed diff. A pinned suite is built from source, so the
# installer also needs the suite's own `rust-toolchain.toml` components, which
# it installs through rustup.
#
# `cargo-dylint` and `dylint-link` are pinned to exactly 6.3.0 because that is
# the Dylint release the pinned Whitaker suite builds against
# (`installer/dependency-binaries.toml`). A different major or minor can reject
# libraries compiled by the suite or fail to find its driver.
WHITAKER_INSTALLER ?= whitaker-installer
WHITAKER_INSTALLER_VERSION ?= 0.2.11
CARGO_DYLINT_VERSION ?= 6.3.0
DYLINT_LINK_VERSION ?= 6.3.0
WHITAKER_SUITE_REV ?= 487ad61b047ca7e93eba0cd1d5b1a5de3a8b29a6
# `--all` selects every discovered lint library. The arguments after `--` are
# forwarded to the `cargo check` that Whitaker drives, so they widen package,
# target and feature coverage there rather than being read as lint options.
WHITAKER_FLAGS ?= --all -- --workspace --all-targets --all-features
NIXIE_VERSION ?= 1.1.0
UV ?= uv
UV_ENV = UV_CACHE_DIR=.uv-cache UV_TOOL_DIR=.uv-tools
# lading is pinned once, in `tools/lading`, whose lock hashes it and everything
# it imports. `--locked` refuses a lock that no longer matches the project.
LADING ?= $(UV_ENV) $(UV) run --python 3.14 --project tools/lading --locked lading
LADING_INSTALLED ?= $(UV_ENV) $(UV) run --python 3.14 --project tools/lading --no-sync lading
# The crates published to crates.io, in `lading.toml` order.
PUBLISHED_CRATES ?= wireframe wireframe_testing
# A non-empty blank value displaces the `rustflags` in `.cargo/config.toml`, which
# name a linker that a release runner does not install. Archive bytes do not
# depend on it.
RELEASE_RUSTFLAGS ?= $(empty) $(empty)
# A `sha256sum`-format list of the archives a release may upload, written by
# `release_workspace_cli.py digests` for lading's staged archive checks.
EXPECTED_DIGESTS ?=

# The CV-005 CodeScene contracts live in shared-actions and run from a full
# commit, so a fix is a pin bump. `.github/cv005.toml` holds this repository's
# only parameters.
CV005_CONTRACTS_REF ?= f84a7def5646a6fc7ba77c1f486906f66a0fed96
CV005_CONTRACTS = $(UV_ENV) $(UV) tool run --python 3.13 \
	--from 'git+https://github.com/leynos/shared-actions@$(CV005_CONTRACTS_REF)\#subdirectory=packages/cv005-contracts' \
	cv005-contracts

NIXIE = $(UV_ENV) $(UV) tool run --python 3.14 \
	--from nixie-cli@$(NIXIE_VERSION) nixie
TYPOS_CONFIG_BUILDER_VERSION ?= v0.1.3
TYPOS_CONFIG_BUILDER = $(UV_ENV) $(UV) tool run --python 3.14 --from \
	"git+https://github.com/leynos/typos-config-builder.git@$(TYPOS_CONFIG_BUILDER_VERSION)" \
	typos-config-builder
PYTHON_NO_BYTECODE_ENV := PYTHONDONTWRITEBYTECODE=1
PROVER_TOOLS_REF_FILE ?= tools/rust-prover-tools/REF
PROVER_TOOLS_REF ?= $(shell awk '/^ref:/ { print $$2 }' $(PROVER_TOOLS_REF_FILE))
PROVER_TOOLS_SOURCE ?= git+https://github.com/leynos/rust-prover-tools.git@$(PROVER_TOOLS_REF)
PROVER_TOOLS ?= uv tool run --python 3.14 --from "$(PROVER_TOOLS_SOURCE)" prover-tools
# The tool's prebuilt Kani route covers Linux x86_64 only; any other host asks
# for the compile fallback.
KANI_INSTALL_FLAGS ?= $(if $(and $(filter Linux,$(shell uname -s)),$(filter x86_64,$(shell uname -m))),,--compile)
VERUS_PROOF_FILES ?= verus/native_settlement.rs
VERIFICATION_CRATE ?= wireframe-verification
# Fully qualified Kani harness names for the native settlement ledger.
KANI_HARNESSES ?= \
	adapter::ledger::kani::verify_issue_preserves_invariant \
	adapter::ledger::kani::verify_settle_preserves_invariant \
	adapter::ledger::kani::verify_close_preserves_invariant \
	adapter::ledger::kani::verify_failed_operation_is_identity
# The Loom models live in their own package so a `--cfg loom` build never
# compiles the TCP test harness. The preemption bound keeps each model's
# exploration finite; raising it is a decision, not a tuning knob.
LOOM_CRATE ?= wireframe-loom
LOOM_MAX_PREEMPTIONS ?= 3
FORMAL_STUB ?= ./scripts/formal-stub.sh
FORMAL_STRICT ?=
export FORMAL_STRICT

build: target/debug/lib$(CRATE).rlib ## Build debug binary
dev-build: ## Build with the explicit development backend
	$(DEV_BUILD_ENV) $(CARGO) $(DEV_FAST) build $(BUILD_JOBS) --lib
dev-test: test ## Test with the explicit development backend
release: target/release/lib$(CRATE).rlib ## Build release binary

all: release ## Default target builds release binary

clean: ## Remove build artefacts
	$(CARGO) clean

test-bdd: ## Run rstest-bdd tests only
	RUSTFLAGS="$(DEV_WARNING_FLAGS)" $(CARGO) $(DEV_FAST) test --test bdd --all-features $(BUILD_JOBS)

test: ## Run all tests (bdd + unit/integration)
	$(CARGO) fetch --locked --target "$${CARGO_BUILD_TARGET:-host-tuple}"
	$(BUILD_DOCUMENTATION_EXAMPLES)
	RUSTFLAGS="$(DEV_WARNING_FLAGS)" $(CARGO) $(DEV_FAST) test --workspace --all-targets --all-features $(BUILD_JOBS)

# Pay for the nested builds that three test binaries start inside their own timed
# bodies, with no wall-clock cap: on a saturated host the wait for a compile
# slot can outlast any fixed allowance, and a kill timer on that wait cancels a
# nextest run with no test executed. The nextest setup scripts in
# `.config/nextest.toml` delegate here before any test starts. `make test` runs
# plain `cargo test`, which has no setup scripts and no per-test timers, so it
# does not depend on these targets. All take the caller's environment (flags,
# `CARGO_TARGET_DIR`, and for loom `CARGO_ENCODED_RUSTFLAGS`), so the warm-up
# builds under exactly the flags the nextest run uses, and all build `--frozen`
# (locked and offline): fetch first.
prepare-compile-error: ## Warm the trybuild fixtures that compile_tests builds
	$(CARGO) test --frozen --all-features --test compile_error $(BUILD_JOBS) -- --exact compile_tests

prepare-connector-ui: ## Warm the connector UI trybuild fixtures
	$(CARGO) test --frozen --all-features -p wireframe_testing --test connector_ui $(BUILD_JOBS) -- --exact connector_contracts

prepare-loom-api-surface: ## Warm the loom API-surface check (needs --cfg loom in the caller's flags)
	$(CARGO) test --frozen -p wireframe_testing --test loom_api_surface --features runtime-benchmarks $(BUILD_JOBS)

prepare-nested-builds: prepare-compile-error ## Warm the compile_tests build (not the other compile_error fixtures)

test-wireframe-testing: ## Run the wireframe_testing companion crate's tests
	RUSTFLAGS="$(DEV_WARNING_FLAGS)" $(CARGO) $(DEV_FAST) test -p wireframe_testing --all-targets --all-features $(BUILD_JOBS)

# Serial: xdist on ubicloud-standard-2 was slower (75 s against 55 to 64 s;
# https://github.com/leynos/wireframe/pull/1039), because the suite's cost is a
# few real-Cargo contracts that contend for the runner's two vCPUs.
test-workflow-contracts: ## Validate workflow invocation contracts
	$(CV005_CONTRACTS) check --repository .
	$(PYTHON_NO_BYTECODE_ENV) uv run --with 'pytest>=8' --with 'pyyaml>=6' --with 'hypothesis>=6' pytest tests/workflow_contracts -q

test-loom: ## Run Loom models and test-support API checks under --cfg loom
	LOOM_MAX_PREEMPTIONS=$(LOOM_MAX_PREEMPTIONS) RUSTFLAGS="--cfg loom" $(CARGO) test -p $(LOOM_CRATE) $(BUILD_JOBS)
	CARGO_ENCODED_RUSTFLAGS="--cfg=loom" $(CARGO) test -p wireframe_testing --test loom_api_surface --features runtime-benchmarks $(BUILD_JOBS)

# The scheduled Loom lane builds the library with warnings denied, and its
# failure mode is silent: a diagnostic stops the build before a model runs.
# This target reproduces that configuration in the blocking lane, with metrics
# both on and off, because the two configurations dead-code different items.
# Both flags travel through CARGO_ENCODED_RUSTFLAGS, joined by the ASCII unit
# separator, so the check runs under exactly the configuration the lane uses.
.PHONY: check-loom-warnings
check-loom-warnings: ## Check the Loom library builds with warnings denied
	CARGO_ENCODED_RUSTFLAGS="$$(printf '%s\037%s' '--cfg=loom' '-Dwarnings')" $(CARGO) check -p wireframe --lib --features pool,test-support $(BUILD_JOBS)
	CARGO_ENCODED_RUSTFLAGS="$$(printf '%s\037%s' '--cfg=loom' '-Dwarnings')" $(CARGO) check -p wireframe --lib --no-default-features --features pool,test-support,serializer-bincode $(BUILD_JOBS)

test-doc: ## Run doctests across all features
	RUSTFLAGS="$(DEV_WARNING_FLAGS)" $(CARGO) $(DEV_FAST) test --workspace --doc --all-features $(BUILD_JOBS)

# Examples are built first because the suite runs the documented example pair.
test-documentation-contracts: ## Validate documented examples, commands and links
	$(BUILD_DOCUMENTATION_EXAMPLES)
	RUSTFLAGS="$(DEV_WARNING_FLAGS)" $(CARGO) $(DEV_FAST) test --test documentation_examples --test documentation_examples_tests --all-features $(BUILD_JOBS)

test-ui: ## Run trybuild compile-time API tests
	$(CARGO) test --test compile_error
	$(CARGO) test -p wireframe_testing --test connector_ui
	CARGO_ENCODED_RUSTFLAGS="--cfg=loom" $(CARGO) test -p wireframe_testing --test loom_api_surface --features runtime-benchmarks

# Trybuild forwards the harness features to its fixture, and this workspace's
# `wireframe_testing` dev-dependency enables `wireframe/test-support`, so no
# trybuild case can observe a feature-gated API as absent. A standalone consumer
# with its own lock file is the only way to check that direction.
test-feature-gate: ## Verify feature-gated APIs are actually absent when disabled
	./scripts/check-feature-gate.sh

# Installs and uses the declared minimum toolchain, not the pinned nightly.
test-msrv: ## Check the workspace and a fresh consumer on the minimum Rust version
	./scripts/check-msrv.sh

# Cargo resolves the sibling crate from the packages built here rather than from
# crates.io, so this works whether or not the workspace version is published.
package-crates: ## Package and verify every published crate from a clean checkout
	RUSTFLAGS="$(RELEASE_RUSTFLAGS)" $(CARGO) package --locked $(addprefix -p ,$(PUBLISHED_CRATES))

install-lading: ## Install the locked release tool without running it
	$(UV_ENV) $(UV) sync --python 3.14 --project tools/lading --locked

# For `release.yml`, which has already tested the commit and obtained a
# short-lived token. `--no-sync` keeps uv from syncing Lading's environment.
# Cargo can fetch dependencies and run build scripts while the token is
# present. An upload without the candidate digests is refused before Lading
# starts.
publish-crates: ## Publish the workspace to crates.io (release workflow only)
	$(if $(strip $(EXPECTED_DIGESTS)),,$(error publish-crates needs EXPECTED_DIGESTS, the candidate's archive digests))
	RUSTFLAGS="$(RELEASE_RUSTFLAGS)" $(LADING_INSTALLED) publish --workspace-root . --live --forbid-dirty --skip-preflight --expect-digests "$(EXPECTED_DIGESTS)"

# Python 3.14 matches the release workflow. Doctests run too, so each module's
# examples stay true. Serial: the suite is 266 quick tests (about 4 s
# in CI), so xdist's worker start-up would cost more than it saves.
test-release-scripts: ## Test the scripts that authorize and verify a release
	$(PYTHON_NO_BYTECODE_ENV) PYTHONPATH=scripts/release:scripts/release/tests \
		$(UV) run --no-project --python 3.14 --with 'pytest>=8' --with 'hypothesis>=6' \
		pytest -q -p no:cacheprovider --doctest-modules scripts/release

# Resolves the sibling crate from crates.io, as a release does, so it needs a
# workspace version that is not published yet. See docs/releasing-crates.md.
publish-check: ## Rehearse the release with lading, without uploading anything
	RUSTFLAGS="$(RELEASE_RUSTFLAGS)" $(LADING) publish --workspace-root .$(if $(strip $(EXPECTED_DIGESTS)), --expect-digests "$(EXPECTED_DIGESTS)")

test-pool-no-metrics: ## Check the pool builds without metrics
	RUSTFLAGS="$(DEV_WARNING_FLAGS)" $(CARGO) $(DEV_FAST) check --lib --no-default-features --features pool,serializer-bincode $(BUILD_JOBS)

# The contract test reads sources as text, so it can only show that the
# prohibition is present. These probes compile deliberate unsafe code and show
# that it is actually rejected, by both the crate attribute and the manifest
# table.
unsafe-boundary: ## Prove the unsafe_code prohibition rejects unsafe Rust
	./scripts/check-unsafe-boundary.sh

# Developer-only: review every changed snapshot; this target must not run in CI.
bless-ui: ## Refresh trybuild snapshots for deliberate fixture changes
	TRYBUILD=overwrite $(CARGO) test --test compile_error
	CARGO_ENCODED_RUSTFLAGS="--cfg=loom" TRYBUILD=overwrite $(CARGO) test -p wireframe_testing --test loom_api_surface --features runtime-benchmarks

doctest-benchmark: ## Check runnable/no_run doctest ratios
	./scripts/doctest-benchmark.sh

bench-codec: ## Run codec and pipeline performance benchmarks
	RUSTFLAGS="-D warnings" $(CARGO) bench --bench codec_performance --bench codec_performance_alloc --bench pipeline_performance --bench pipeline_performance_alloc --features test-support,benchmark-counters $(BUILD_JOBS)

bench-runtime-ownership: ## Run runtime-ownership baseline benchmarks
	RUSTFLAGS="-D warnings" $(CARGO) bench --bench runtime_ownership_baselines --bench runtime_ownership_baselines_alloc --features test-support,pool $(BUILD_JOBS)

bench: bench-codec bench-runtime-ownership ## Run all benchmark suites

typecheck: ## Run a workspace typecheck
	RUSTFLAGS="$(DEV_WARNING_FLAGS)" $(CARGO) $(DEV_FAST) check --workspace --all-targets --all-features $(BUILD_JOBS)

# will match target/debug/libmy_library.rlib and target/release/libmy_library.rlib
target/%/lib$(CRATE).rlib: ## Build library in debug or release
	$(if $(findstring release,$(@)),$(RELEASE_BUILD_ENV),$(DEV_BUILD_ENV)) $(CARGO) $(if $(findstring release,$(@)),,$(DEV_FAST)) build $(BUILD_JOBS) \
	  $(if $(findstring release,$(@)),--release)            \
	  --lib
	@# copy the .rlib into your own target tree
	install -Dm644                                           \
	  target/$(if $(findstring release,$(@)),release,debug)/lib$(CRATE).rlib \
	  $@

# `lint` is the one aggregate CI and contributor tooling invoke. Splitting it
# into named leaves keeps each stage runnable on its own while leaving the
# aggregate recipe-free, so the pipeline cannot drift between the two.
#
# Each leaf is one recipe line: a bare `make -j lint` would otherwise start the
# three linters together and interleave their diagnostics. Prerequisites of a
# single target run in parallel under `-j`, so ordering comes from
# `.NOTPARALLEL` and not from the order they are named.
.NOTPARALLEL: lint

lint: lint-doc lint-clippy lint-whitaker lint-python-docs yamllint actionlint ## Run rustdoc, Clippy, Whitaker and the Python docstring check

# Interrogate holds docstring presence for the repository's Python: the workflow
# contracts and the release scripts, whose syntax needs a 3.14 parser. Ruff-style
# docstring wording is not enforced here.
lint-python-docs: ## Require a docstring on every Python module, class and function
	$(PYTHON_NO_BYTECODE_ENV) uv run --no-project --python 3.14 --with 'interrogate>=1.7,<2' interrogate --fail-under 100 tests/workflow_contracts scripts/release

lint-doc: ## Build workspace rustdoc for every feature with warnings denied
	RUSTFLAGS="$(DEV_WARNING_FLAGS)" RUSTDOCFLAGS="$(RUSTDOC_FLAGS)" $(CARGO) $(DEV_FAST) doc $(DOC_FLAGS)

lint-clippy: ## Run Clippy over the whole workspace with warnings denied
	RUSTFLAGS="$(DEV_WARNING_FLAGS)" $(CARGO) $(DEV_FAST) clippy $(CLIPPY_FLAGS)

# Whitaker keeps its own installer-managed toolchain: no `DEV_FAST` config and
# no Make-owned development linker flag reach this line. `WHITAKER_FLAGS`
# carries the workspace, all-target and all-feature selection after `--`, so
# they reach the `cargo check` Whitaker drives rather than being read as lint
# options.
lint-whitaker: ## Run Whitaker over every workspace member
	RUSTFLAGS="-D warnings" $(WHITAKER) $(WHITAKER_FLAGS)

# Installation stays explicit rather than a `lint` prerequisite: a contributor
# with an existing installation should not pay for it on every run. This target
# is the contributor's route; CI installs through the shared `install-whitaker`
# action, which owns its installer version and takes the suite from the rolling
# release (it refuses a suite pin). The suite revision is resolved outside any
# Whitaker checkout so the installer clones its own copy.
install-whitaker: ## Install the pinned Whitaker suite and Dylint tools
	$(CARGO) install --locked --version $(CARGO_DYLINT_VERSION) cargo-dylint
	$(CARGO) install --locked --version $(DYLINT_LINK_VERSION) dylint-link
	$(CARGO) install --locked --version $(WHITAKER_INSTALLER_VERSION) $(WHITAKER_INSTALLER)
	$(WHITAKER_INSTALLER) --suite-version $(WHITAKER_SUITE_REV)

fmt: ## Format Rust and Markdown sources
	$(CARGO) fmt --all
	$(MDTABLEFIX) --in-place $(MDTABLEFIX_SELECT) $(MDTABLEFIX_RULES)
	$(MDLINT) --fix "**/*.md"

check-fmt: ## Verify formatting
	$(CARGO) fmt --all -- --check
	$(MDTABLEFIX) --check $(MDTABLEFIX_SELECT) $(MDTABLEFIX_RULES)

markdownlint: spelling ## Lint Markdown and enforce en-GB-oxendict spelling
	$(MDLINT) "**/*.md"

spelling: ## Enforce en-GB-oxendict spelling
	$(TYPOS_CONFIG_BUILDER) gate --repository . --scope all

nixie: ## Validate Mermaid diagrams
	$(NIXIE) --no-sandbox

install-kani: ## Install the pinned Kani verifier
	$(PROVER_TOOLS) kani install --repo-root . $(KANI_INSTALL_FLAGS)

check-kani-version: ## Check the installed Kani verifier version
	$(PROVER_TOOLS) kani check-version --repo-root .

install-verus: ## Install the pinned Verus verifier
	$(PROVER_TOOLS) verus install --repo-root .

run-verus: ## Run the configured Verus proof entry points
	$(PROVER_TOOLS) verus run --repo-root . $(foreach proof,$(VERUS_PROOF_FILES),--proof-file "$(proof)")

test-verification: ## Run the Stateright verification crate tests
	RUSTFLAGS="-D warnings" $(CARGO) test -p $(VERIFICATION_CRATE) $(BUILD_JOBS)

kani: check-kani-version ## Run the native settlement Kani harnesses
	@set -eu; for harness in $(KANI_HARNESSES); do \
		$(CARGO) kani -p $(CRATE) --harness "$$harness" --exact; \
	done

kani-full: ## Run every Kani harness (stub until roadmap 15.3.x)
	@$(FORMAL_STUB) kani-full "roadmap 15.3.x adds the full Kani harness set"

verus: ## Run the configured Verus proof entry points
	$(PROVER_TOOLS) verus run --repo-root . $(foreach proof,$(VERUS_PROOF_FILES),--proof-file "$(proof)")

formal-pr: test-verification kani verus ## Fast pull-request formal gate

formal-nightly: test-verification kani-full verus ## Deeper scheduled formal gate

formal: formal-pr ## Default formal suite (alias for the PR gate)

help: ## Show available targets
	@grep -E '^[a-zA-Z_-]+:.*?##' $(MAKEFILE_LIST) | \
	awk 'BEGIN {FS=":"; printf "Available targets:\n"} {printf "  %-20s %s\n", $$1, $$2}'

YAMLLINT ?= yamllint
ACTIONLINT ?= actionlint

.PHONY: yamllint actionlint

# yamllint reads `.yamllint.yml`, which extends `.yamllint-estate.yml`, and
# resolves that path against the current directory, so run it from the root.
yamllint: SHELL := bash
yamllint: .SHELLFLAGS := -eo pipefail -c
yamllint: ## Lint every tracked YAML file strictly
	git ls-files -z '*.yml' '*.yaml' | xargs -0 -r $(YAMLLINT) --strict --

actionlint: ## Lint the GitHub Actions workflows (and their shell scripts when ShellCheck is on PATH)
	$(ACTIONLINT)
