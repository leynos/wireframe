"""Helpers for exercising the pinned shared mutation-testing scripts.

The mutation caller in ``.github/workflows/mutation-testing.yml`` delegates
change detection, execution, and summary reporting to Python scripts in
``leynos/shared-actions`` at the workflow's pinned commit. These helpers
download those scripts from that exact revision into a temporary directory
outside the checkout and run them the same way the reusable workflow does:
through ``uv run --script`` with the ``INPUT_*`` environment variables.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import typing as typ
import urllib.request
from pathlib import Path

import pytest
import yaml

REPOSITORY_ROOT = Path(__file__).resolve().parents[2]
WORKFLOW_PATH = REPOSITORY_ROOT / ".github" / "workflows" / "mutation-testing.yml"
SHARED_ACTIONS_RAW_ROOT = "https://raw.githubusercontent.com/leynos/shared-actions"
USES_RE = re.compile(
    r"^leynos/shared-actions/\.github/workflows/mutation-cargo\.yml@(?P<sha>[0-9a-f]{40})$"
)
SHARED_SCRIPT_NAMES = (
    "mutation_detect_changes.py",
    "mutation_run_cargo.py",
    "mutation_summarize_cargo.py",
    "output.py",
)


def caller_workflow() -> dict[str, object]:
    """Parse the mutation-testing caller workflow."""
    workflow = yaml.safe_load(WORKFLOW_PATH.read_text(encoding="utf-8"))
    assert isinstance(workflow, dict), "the mutation caller must be a mapping"
    return workflow


def caller_job() -> dict[str, object]:
    """Return the caller's single ``mutation`` job."""
    jobs = caller_workflow().get("jobs")
    assert isinstance(jobs, dict), "the mutation caller must declare jobs"
    job = jobs.get("mutation")
    assert isinstance(job, dict), "the mutation caller must declare a mutation job"
    return job


def caller_settings() -> dict[str, object]:
    """Return the caller's ``with:`` block."""
    settings = caller_job().get("with")
    assert isinstance(settings, dict), "jobs.mutation.with must be a mapping"
    return settings


def pinned_shared_sha() -> str:
    """Return the shared-actions commit SHA pinned by the mutation caller."""
    uses = caller_job().get("uses")
    assert isinstance(uses, str), "jobs.mutation.uses must be a string"
    match = USES_RE.fullmatch(uses)
    assert match is not None, f"unexpected mutation caller reference: {uses!r}"
    return match["sha"]


def download_pinned_scripts(destination: Path) -> dict[str, Path]:
    """Download the pinned shared mutation scripts outside the checkout."""
    sha = pinned_shared_sha()
    destination.mkdir(parents=True, exist_ok=True)
    scripts: dict[str, Path] = {}
    for name in SHARED_SCRIPT_NAMES:
        url = f"{SHARED_ACTIONS_RAW_ROOT}/{sha}/workflow_scripts/{name}"
        with urllib.request.urlopen(url, timeout=30) as response:
            content = response.read()
        path = destination / name
        path.write_bytes(content)
        path.chmod(0o755)
        scripts[name] = path
    return scripts


@pytest.fixture(scope="session")
def pinned_scripts(tmp_path_factory: pytest.TempPathFactory) -> dict[str, Path]:
    """Provide the pinned shared mutation scripts in a temporary directory."""
    destination = tmp_path_factory.mktemp("mutation-shared-scripts")
    return download_pinned_scripts(destination)


def uv_executable() -> str:
    """Return ``uv``'s path, failing clearly when it is unavailable."""
    executable = shutil.which("uv")
    assert executable is not None, "the workflow contract tests require uv on PATH"
    return executable


def clean_environment(overrides: typ.Mapping[str, str]) -> dict[str, str]:
    """Build a child environment without inherited workflow inputs."""
    environment = os.environ.copy()
    for key in list(environment):
        if key.startswith("INPUT_") or key in {"GITHUB_OUTPUT", "GITHUB_STEP_SUMMARY"}:
            environment.pop(key)
    environment["PYTHONDONTWRITEBYTECODE"] = "1"
    environment.update(overrides)
    return environment


def run_script(
    script: Path,
    *,
    cwd: Path,
    overrides: typ.Mapping[str, str],
    timeout: int = 120,
) -> subprocess.CompletedProcess[str]:
    """Run one downloaded shared script through ``uv run --script``."""
    return subprocess.run(
        [uv_executable(), "run", "--script", str(script)],
        cwd=cwd,
        env=clean_environment(overrides),
        capture_output=True,
        text=True,
        check=False,
        timeout=timeout,
    )


def read_step_outputs(path: Path) -> dict[str, str]:
    """Parse a GitHub Actions step-output file into a mapping."""
    outputs: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        key, separator, value = line.partition("=")
        if separator:
            outputs[key] = value
    return outputs
