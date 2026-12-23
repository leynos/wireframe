"""Contract tests for the mutation-testing caller workflow.

The executable logic lives in the ``leynos/shared-actions`` reusable
workflow, which carries its own unit and integration tests; wireframe's
caller is declarative configuration. These tests parse the caller with
PyYAML and pin the contract it must uphold, so drift (repointing the
reference at a branch, widening permissions, or losing the issue-571
configuration) fails CI on the pull request rather than surfacing in a
scheduled or manual run. The tests assert that the caller references the
correct reusable workflow at a commit SHA; Dependabot owns the SHA value,
so no specific SHA is asserted here.

Run via ``make test-workflow-contracts``.
"""

from __future__ import annotations

import re
from pathlib import Path

import yaml

WORKFLOW_PATH = (
    Path(__file__).resolve().parents[2] / ".github" / "workflows" / "mutation-testing.yml"
)
MUTATION_USES_RE = re.compile(
    r"^leynos/shared-actions/\.github/workflows/mutation-cargo\.yml@[0-9a-f]{40}$"
)

SCAFFOLDING_EXCLUDES = (
    "src/test_helpers.rs",
    # The module-root glob above matches only src/test_helpers.rs; the
    # directory glob covers the helper submodules (#599).
    "src/test_helpers/**",
    "src/connection/test_support.rs",
    "src/codec/examples.rs",
    # cfg(test)-only test modules split into companion files, which
    # cargo-mutants cannot detect as test code (#599).
    "src/**/tests.rs",
)


def _load() -> dict[str, object]:
    """Parse the workflow file."""
    return yaml.safe_load(WORKFLOW_PATH.read_text(encoding="utf-8"))


def _triggers(workflow: dict[str, object]) -> dict[str, object]:
    """Return the ``on:`` mapping (PyYAML parses the bare key as True)."""
    triggers = workflow.get("on", workflow.get(True))
    assert isinstance(triggers, dict), "the workflow must declare an on: mapping"
    return triggers


def _mutation_job(workflow: dict[str, object]) -> dict[str, object]:
    """Return the single calling job."""
    jobs = workflow.get("jobs")
    assert isinstance(jobs, dict), "the workflow must declare a jobs mapping"
    assert jobs, "the workflow must declare at least one job"
    assert list(jobs) == ["mutation"], (
        f"expected a single job named 'mutation', found {sorted(jobs)}"
    )
    return jobs["mutation"]


def test_uses_reference_has_the_expected_pinned_shape() -> None:
    """The job calls mutation-cargo.yml through an immutable full-SHA reference."""
    uses = _mutation_job(_load()).get("uses")
    assert isinstance(uses, str) and MUTATION_USES_RE.fullmatch(uses), (
        "jobs.mutation.uses must reference mutation-cargo.yml pinned to a "
        "40-character lowercase hex commit SHA, not a branch or tag"
    )


def test_job_permissions_are_exactly_least_privilege() -> None:
    """The job grants contents: read and id-token: write, nothing broader."""
    permissions = _mutation_job(_load()).get("permissions")
    assert permissions == {"contents": "read", "id-token": "write"}, (
        "jobs.mutation.permissions must be exactly "
        f"{{'contents': 'read', 'id-token': 'write'}}, got {permissions!r}"
    )


def test_workflow_default_permissions_are_empty() -> None:
    """The workflow-level default token scope is empty."""
    workflow = _load()
    assert workflow.get("permissions") == {}, (
        f"top-level permissions must be an empty mapping, got "
        f"{workflow.get('permissions')!r}"
    )


def test_concurrency_serializes_per_ref_without_cancelling() -> None:
    """Runs queue per ref instead of cancelling one another."""
    concurrency = _load().get("concurrency")
    assert isinstance(concurrency, dict), "the workflow must declare concurrency"
    assert concurrency.get("group") == "mutation-testing-${{ github.ref }}", (
        f"concurrency.group must key on the triggering ref, got "
        f"{concurrency.get('group')!r}"
    )
    assert concurrency.get("cancel-in-progress") is False, (
        f"concurrency.cancel-in-progress must be false, got "
        f"{concurrency.get('cancel-in-progress')!r}"
    )


def test_triggers_keep_schedule_and_plain_dispatch() -> None:
    """The daily schedule stays; dispatch has no legacy branch input."""
    triggers = _triggers(_load())
    schedule = triggers.get("schedule")
    assert schedule == [{"cron": "30 4 * * *"}], (
        f"on.schedule must be the daily 04:30 UTC cron, got {schedule!r}"
    )
    assert "workflow_dispatch" in triggers, "on.workflow_dispatch is missing"
    dispatch = triggers.get("workflow_dispatch") or {}
    inputs = dispatch.get("inputs") or {}
    assert "branch" not in inputs, (
        "on.workflow_dispatch must not declare a branch input; the Actions "
        "run-workflow control selects the ref"
    )


def test_with_block_carries_the_caller_configuration() -> None:
    """The caller passes the companion crate, excludes, and feature args."""
    with_block = _mutation_job(_load()).get("with")
    assert isinstance(with_block, dict), "jobs.mutation.with is missing"
    assert with_block.get("extra-crate-dirs") == "wireframe_testing", (
        f"with.extra-crate-dirs must keep the companion crate under mutation "
        f"(#578), got {with_block.get('extra-crate-dirs')!r}"
    )
    assert with_block.get("shard-count") == 8, (
        f"with.shard-count must be 8 (Stage E: six shards lost one leg "
        f"to the job ceiling), got {with_block.get('shard-count')!r}"
    )
    assert with_block.get("extra-args") == "--all-features", (
        f"with.extra-args must be '--all-features' so feature-gated tests run "
        f"(#571), got {with_block.get('extra-args')!r}"
    )
    excludes = with_block.get("exclude-globs")
    assert isinstance(excludes, str), "with.exclude-globs is missing"
    for scaffold in SCAFFOLDING_EXCLUDES:
        assert scaffold in excludes.split(","), (
            f"with.exclude-globs must cover {scaffold} (#571), got {excludes!r}"
        )


def test_scheduled_scope_is_exactly_root_src() -> None:
    """Scheduled detection watches root ``src/`` only, plus the companion crate.

    cargo-mutants 27.1.0 does not enumerate top-level examples or benches in
    this configuration, so including them would dispatch shards that can only
    enumerate zero mutants (#1132).
    """
    with_block = _mutation_job(_load()).get("with")
    assert isinstance(with_block, dict), "jobs.mutation.with is missing"
    assert with_block.get("paths") == "src/", (
        f"with.paths must be exactly 'src/' so example- and bench-only "
        f"changes skip instead of dispatching empty shards (#1132), got "
        f"{with_block.get('paths')!r}"
    )


def test_pinned_linker_is_enabled_with_the_string_true() -> None:
    """The shared workflow's ``install-mold`` input is the string ``'true'``."""
    with_block = _mutation_job(_load()).get("with")
    assert isinstance(with_block, dict), "jobs.mutation.with is missing"
    assert with_block.get("install-mold") == "true", (
        f"with.install-mold must be the string 'true' so the Ubuntu 26.04 "
        f"worker installs `mold` for `.cargo/config.toml` (#1040, #1132), got "
        f"{with_block.get('install-mold')!r}"
    )


def test_zero_mutant_policy_is_explicitly_false() -> None:
    """Executed empty runs keep the shared workflow's strict default."""
    with_block = _mutation_job(_load()).get("with")
    assert isinstance(with_block, dict), "jobs.mutation.with is missing"
    assert with_block.get("allow-no-mutants") is False, (
        f"with.allow-no-mutants must be the boolean false so an executed run "
        f"that proves nothing still fails (#1132), got "
        f"{with_block.get('allow-no-mutants')!r}"
    )
