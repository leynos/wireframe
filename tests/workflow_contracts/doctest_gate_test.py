"""Require CI to run the documentation gates and propagate their failures.

``make test`` selects ``--all-targets``, which excludes doctests, and
cargo-nextest cannot run them, so one workflow step is all that stands between
a documented example and silent rot (#578). A workflow can keep that step and
still lose the gate through a job or step condition, ``continue-on-error``, or
a recipe that swallows the exit status. The documentation contract recipe must
propagate failures from both the example build and the test run.

The end-to-end check runs the workflow step's own command, extracted from
``ci.yml``, against a scratch crate whose doctest always fails. The scratch
``cargo`` delegates to the real toolchain, so the run fails because a doctest
failed, not because a stand-in was told to fail. Deleting the step, pointing it
elsewhere, or swallowing its exit status therefore fails the contract.

Run these contracts with ``make test-workflow-contracts``.
"""

from __future__ import annotations

import os
import shlex
import shutil
import stat
import subprocess
from pathlib import Path

import pytest
import yaml

REPOSITORY_ROOT = Path(__file__).resolve().parents[2]
WORKFLOW_PATH = REPOSITORY_ROOT / ".github" / "workflows" / "ci.yml"
DOCTEST_RUN = "make test-doc"
COMPANION_TEST_RUN = "make test-wireframe-testing"
DOCUMENTATION_CONTRACTS_RUN = "make test-documentation-contracts"
FAILING_EXIT_STATUS = 101
SCRATCH_MANIFEST = """\
[package]
name = "failing-doctest"
version = "0.0.0"
edition = "2021"
"""
SCRATCH_SOURCE = """\
//! Scratch crate carrying a doctest that always fails.

/// A documented function whose example cannot pass.
///
/// ```
/// assert_eq!(1 + 1, 3);
/// ```
pub fn documented_example() {}
"""


def _build_test_job() -> dict[str, object]:
    """Return the job that runs the documentation gates."""
    workflow = yaml.safe_load(WORKFLOW_PATH.read_text(encoding="utf-8"))
    return workflow["jobs"]["build-test"]


def _steps_running(command: str) -> list[dict[str, object]]:
    """Return every ``build-test`` step that runs ``command``."""
    steps = _build_test_job()["steps"]
    assert isinstance(steps, list), "build-test must define a list of steps"
    return [step for step in steps if step.get("run") == command]


def _stand_in_cargo(tmp_path: Path, failing_stage: str) -> tuple[Path, Path]:
    """Record each Cargo invocation and fail only the selected subcommand."""
    record = tmp_path / "cargo-arguments"
    cargo = tmp_path / "cargo"
    cargo.write_text(
        "#!/bin/sh\n"
        f"printf '%s\\n' \"$@\" >> {shlex.quote(str(record))}\n"
        "for argument do\n"
        f'    if [ "$argument" = {shlex.quote(failing_stage)} ]; then\n'
        f"        exit {FAILING_EXIT_STATUS}\n"
        "    fi\n"
        "done\n"
        "exit 0\n",
        encoding="utf-8",
    )
    cargo.chmod(cargo.stat().st_mode | stat.S_IXUSR)
    return cargo, record


def _run_recipe_with_failing_cargo(
    tmp_path: Path, target: str, failing_stage: str
) -> tuple[int, list[str]]:
    """Run the Make target and return its status and recorded Cargo arguments."""
    cargo, record = _stand_in_cargo(tmp_path, failing_stage)
    completed = subprocess.run(
        ["make", "--no-print-directory", target, f"CARGO={cargo}"],
        cwd=REPOSITORY_ROOT,
        env=os.environ.copy(),
        capture_output=True,
        text=True,
        check=False,
    )
    return completed.returncode, record.read_text(encoding="utf-8").splitlines()


def _failing_doctest_cargo(tmp_path: Path) -> Path:
    """Create a ``cargo`` that runs a scratch crate's genuinely failing doctest."""
    crate = tmp_path / "failing-doctest"
    (crate / "src").mkdir(parents=True)
    (crate / "Cargo.toml").write_text(SCRATCH_MANIFEST, encoding="utf-8")
    (crate / "src" / "lib.rs").write_text(SCRATCH_SOURCE, encoding="utf-8")

    real_cargo = shutil.which("cargo")
    assert real_cargo is not None, "the doctest contract needs cargo on PATH"
    manifest = crate / "Cargo.toml"
    target = tmp_path / "target"
    cargo = tmp_path / "cargo"
    cargo.write_text(
        "#!/bin/sh\n"
        f"exec {shlex.quote(real_cargo)} test --manifest-path {shlex.quote(str(manifest))} "
        f"--doc --target-dir {shlex.quote(str(target))}\n",
        encoding="utf-8",
    )
    cargo.chmod(cargo.stat().st_mode | stat.S_IXUSR)
    return cargo


def _run_workflow_step_with_failing_doctest(tmp_path: Path) -> tuple[int, str]:
    """Run the workflow's doctest step over a scratch crate that must fail."""
    steps = _steps_running(DOCTEST_RUN)
    assert len(steps) == 1, f"build-test must run `{DOCTEST_RUN}` exactly once"
    command = steps[0]["run"]
    assert isinstance(command, str) and command, "the doctest step must run a command"

    environment = os.environ.copy()
    environment["CARGO"] = str(_failing_doctest_cargo(tmp_path))
    # Cargo colours "error:" on a terminal-attached CI runner, which would hide
    # the marker the assertion looks for.
    environment["CARGO_TERM_COLOR"] = "never"
    completed = subprocess.run(
        ["bash", "-c", command],
        cwd=REPOSITORY_ROOT,
        env=environment,
        capture_output=True,
        text=True,
        check=False,
    )
    return completed.returncode, completed.stdout + completed.stderr


@pytest.mark.parametrize(
    "command", [DOCTEST_RUN, COMPANION_TEST_RUN, DOCUMENTATION_CONTRACTS_RUN]
)
def test_build_test_runs_each_gate_unconditionally(command: str) -> None:
    """Exactly one step runs each gate, and nothing lets it be skipped or ignored.

    The gates are the doctests, the companion crate's explicit
    ``--all-targets --all-features`` run (#578), and the feature-gated
    documentation contracts.
    """
    steps = _steps_running(command)
    assert len(steps) == 1, f"build-test must run `{command}` exactly once"
    step = steps[0]
    assert "if" not in step, f"`{command}` must run for every event"
    assert not step.get("continue-on-error"), f"a `{command}` failure must fail the job"


def test_build_test_job_is_unconditional() -> None:
    """Job settings must allow the gates to run and fail the workflow."""
    job = _build_test_job()
    assert "if" not in job, "build-test must run for every event"
    assert not job.get("continue-on-error"), "a build-test failure must fail the workflow"


@pytest.mark.parametrize(
    ("target", "test_args"),
    [
        ("test", "--workspace --all-targets --all-features"),
        ("test-documentation-contracts", "--test documentation_examples_tests --all-features"),
    ],
)
def test_documentation_contracts_build_the_examples_they_run(
    target: str, test_args: str
) -> None:
    """Both entry points build executable examples before launching the tests."""
    dry_run = subprocess.run(
        ["make", "--no-print-directory", "-n", target],
        cwd=REPOSITORY_ROOT,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    build = "build --example echo --example client_echo_login --all-features"
    assert build in dry_run
    assert test_args in dry_run
    assert dry_run.index(build) < dry_run.index(test_args)


@pytest.mark.parametrize(
    ("target", "failing_stage", "expected_stages"),
    [
        pytest.param("test-doc", "test", ["test"], id="doctests"),
        pytest.param(
            "test-documentation-contracts", "build", ["build"], id="example-build"
        ),
        pytest.param(
            "test-documentation-contracts",
            "test",
            ["build", "test"],
            id="documentation-contracts",
        ),
    ],
)
def test_a_failing_cargo_stage_fails_the_make_target(
    tmp_path: Path, target: str, failing_stage: str, expected_stages: list[str]
) -> None:
    """Make must reach the selected failing stage and stop there."""
    status, arguments = _run_recipe_with_failing_cargo(tmp_path, target, failing_stage)
    assert [argument for argument in arguments if argument in {"build", "test"}] == (
        expected_stages
    )
    assert status != 0, f"`make {target}` must fail when `cargo {failing_stage}` fails"


def test_a_real_failing_doctest_fails_the_workflow_step(tmp_path: Path) -> None:
    """A failing doctest, run through the workflow's own command, fails the step."""
    status, output = _run_workflow_step_with_failing_doctest(tmp_path)
    assert status != 0, "the workflow's doctest step must fail when a doctest fails"
    assert "error: doctest failed" in output, f"expected a doctest failure, saw:\n{output}"


def test_the_make_target_covers_every_workspace_doctest(tmp_path: Path) -> None:
    """The recipe selects doctests across the workspace with every feature on."""
    _, arguments = _run_recipe_with_failing_cargo(tmp_path, "test-doc", "test")
    for required in ("test", "--workspace", "--doc", "--all-features"):
        assert required in arguments, f"`make test-doc` must pass {required}"
    assert "--exclude" not in arguments, "no crate may be left out of the gate"
