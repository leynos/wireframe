"""Shared fixtures for exercising the pinned mutation-testing scripts.

The workflow contract tests run the pinned shared detector, runner, and
summary scripts against disposable repositories and report directories outside
the checkout. The named contract tests and the property tests share these
fixture builders so their setup stays identical and only the generated inputs
differ.
"""

from __future__ import annotations

import dataclasses
import json
import os
import shlex
import stat
import subprocess
import typing as typ
from pathlib import Path

from mutation_shared_scripts import (
    caller_settings,
    read_step_outputs,
    run_script,
)

OLD_COMMIT_DATE = "2000-01-01T00:00:00 +0000"


@dataclasses.dataclass(frozen=True)
class DetectorRequest:
    """Inputs for one pinned-detector invocation."""

    run_name: str
    paths: str
    event_name: str = "schedule"
    extra_crate_dirs: str = "wireframe_testing"
    shard_count: str = "8"


@dataclasses.dataclass(frozen=True)
class DetectorRun:
    """Captured step outputs and summary from one detector invocation."""

    outputs: dict[str, str]
    summary: str
    stdout: str

    @property
    def matrix(self) -> list[dict[str, object]]:
        """Return the parsed matrix entries."""
        payload = json.loads(self.outputs["matrix"])
        assert isinstance(payload, dict), "matrix output must be an object"
        entries = payload.get("include")
        assert isinstance(entries, list), "matrix output must have an include list"
        return typ.cast("list[dict[str, object]]", entries)


def run_git(repo: Path, *arguments: str, commit_date: str | None = None) -> None:
    """Run Git in ``repo`` with deterministic identity and optional date."""
    environment = os.environ.copy()
    environment.update(
        GIT_AUTHOR_NAME="Wireframe Contract",
        GIT_AUTHOR_EMAIL="contract@example.com",
        GIT_COMMITTER_NAME="Wireframe Contract",
        GIT_COMMITTER_EMAIL="contract@example.com",
    )
    if commit_date is not None:
        environment["GIT_AUTHOR_DATE"] = commit_date
        environment["GIT_COMMITTER_DATE"] = commit_date
    subprocess.run(
        ["git", "-C", str(repo), *arguments],
        env=environment,
        capture_output=True,
        text=True,
        check=True,
    )


def init_repo(root: Path) -> Path:
    """Create a Git repository whose only commit predates the window."""
    repo = root / "repo"
    repo.mkdir()
    run_git(repo, "init", "-q", "-b", "main")
    commit_files(repo, {"README.md": "contract fixture\n"}, commit_date=OLD_COMMIT_DATE)
    return repo


def commit_files(
    repo: Path,
    files: dict[str, str],
    *,
    commit_date: str | None = None,
    message: str = "commit fixture files",
) -> None:
    """Write ``files``, stage them, and commit with the supplied date."""
    for name, content in files.items():
        path = repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        run_git(repo, "add", name)
    run_git(repo, "commit", "-q", "-m", message, commit_date=commit_date)


def run_detector(
    scripts: dict[str, Path],
    work_dir: Path,
    repo: Path,
    request: DetectorRequest,
) -> DetectorRun:
    """Run the real pinned detector against ``repo`` and capture its outputs."""
    run_dir = work_dir / "runs" / request.run_name
    run_dir.mkdir(parents=True, exist_ok=True)
    output_path = run_dir / "github_output"
    summary_path = run_dir / "github_summary"
    output_path.write_text("", encoding="utf-8")
    summary_path.write_text("", encoding="utf-8")
    completed = run_script(
        scripts["mutation_detect_changes.py"],
        cwd=repo,
        overrides={
            "INPUT_EVENT_NAME": request.event_name,
            "INPUT_WINDOW_HOURS": "25",
            "INPUT_PATHS": request.paths,
            "INPUT_EXTRA_CRATE_DIRS": request.extra_crate_dirs,
            "INPUT_PATHSPEC": "*.rs",
            "INPUT_SHARD_COUNT": request.shard_count,
            "INPUT_BASE_REF": "main",
            "GITHUB_OUTPUT": str(output_path),
            "GITHUB_STEP_SUMMARY": str(summary_path),
        },
    )
    assert completed.returncode == 0, (
        f"detector failed ({completed.returncode}):\n"
        f"{completed.stdout}\n{completed.stderr}"
    )
    return DetectorRun(
        outputs=read_step_outputs(output_path),
        summary=summary_path.read_text(encoding="utf-8"),
        stdout=completed.stdout,
    )


@dataclasses.dataclass(frozen=True)
class RunnerRequest:
    """Inputs for one pinned-runner invocation."""

    files: str = ""
    shard_count: int = 1
    allow_no_mutants: bool = False
    mutants: int = 0


@dataclasses.dataclass(frozen=True)
class SummaryRequest:
    """Inputs for one pinned-summary invocation."""

    report_root: Path
    allow_no_mutants: bool = False


def write_shard(report_root: Path, name: str, *, mutants: int = 0) -> None:
    """Write one downloaded shard artefact with the given mutant count."""
    directory = report_root / name
    directory.mkdir(parents=True, exist_ok=True)
    inventory = [{"function": f"fixture_{index}"} for index in range(mutants)]
    (directory / "mutants.json").write_text(json.dumps(inventory), encoding="utf-8")
    (directory / "outcomes.json").write_text(
        json.dumps({"outcomes": []}), encoding="utf-8"
    )


def _install_stub_cargo(
    bin_dir: Path, record: Path, *, mutants: int = 0
) -> None:
    """Install a cargo stand-in that exits 0 with the requested inventory."""
    bin_dir.mkdir(parents=True, exist_ok=True)
    cargo = bin_dir / "cargo"
    inventory = json.dumps(
        [{"function": f"fixture_{index}"} for index in range(mutants)]
    )
    cargo.write_text(
        "#!/bin/sh\n"
        f"printf '%s\\n' \"$@\" > {shlex.quote(str(record))}\n"
        "mkdir -p mutants.out\n"
        f"printf '%s\\n' '{inventory}' > mutants.out/mutants.json\n"
        "exit 0\n",
        encoding="utf-8",
    )
    cargo.chmod(cargo.stat().st_mode | stat.S_IXUSR)


def run_runner(
    script: Path,
    work_dir: Path,
    request: RunnerRequest,
) -> subprocess.CompletedProcess[str]:
    """Run the pinned runner in a scratch crate with a stub ``cargo``."""
    run_dir = work_dir / "crate"
    run_dir.mkdir(parents=True, exist_ok=True)
    bin_dir = work_dir / "bin"
    record = work_dir / "cargo-arguments.txt"
    _install_stub_cargo(bin_dir, record, mutants=request.mutants)
    settings = caller_settings()
    completed = run_script(
        script,
        cwd=run_dir,
        overrides={
            "PATH": f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}",
            "INPUT_DIR": ".",
            "INPUT_FILES": request.files,
            "INPUT_SHARD": "0",
            "INPUT_SHARD_COUNT": str(request.shard_count),
            "INPUT_TIMEOUT_MULTIPLIER": "3",
            "INPUT_EXCLUDE_GLOBS": str(settings["exclude-globs"]),
            "INPUT_EXTRA_ARGS": str(settings["extra-args"]),
            "INPUT_ALLOW_NO_MUTANTS": (
                "true" if request.allow_no_mutants else "false"
            ),
        },
    )
    assert record.is_file(), "the stub cargo was not invoked"
    return completed


def run_summary(
    script: Path,
    work_dir: Path,
    request: SummaryRequest,
) -> tuple[subprocess.CompletedProcess[str], str]:
    """Run the pinned summary over ``request.report_root``."""
    summary_path = work_dir / "summary.md"
    summary_path.write_text("", encoding="utf-8")
    completed = run_script(
        script,
        cwd=work_dir,
        overrides={
            "INPUT_REPORT_ROOT": str(request.report_root),
            "INPUT_ALLOW_NO_MUTANTS": (
                "true" if request.allow_no_mutants else "false"
            ),
            "GITHUB_STEP_SUMMARY": str(summary_path),
        },
    )
    return completed, summary_path.read_text(encoding="utf-8")
