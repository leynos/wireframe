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
    """Inputs for one pinned-detector invocation.

    Attributes
    ----------
    run_name : str
        Subdirectory under ``runs`` that receives this invocation's outputs.
    paths : str
        Value for ``INPUT_PATHS`` describing the root mutation scope.
    event_name : str
        GitHub event name supplied as ``INPUT_EVENT_NAME``.
    extra_crate_dirs : str
        Value for ``INPUT_EXTRA_CRATE_DIRS`` naming companion crate roots.
    shard_count : str
        Value for ``INPUT_SHARD_COUNT`` used for manual dispatch shards.
    """

    run_name: str
    paths: str
    event_name: str = "schedule"
    extra_crate_dirs: str = "wireframe_testing"
    shard_count: str = "8"


@dataclasses.dataclass(frozen=True)
class DetectorRun:
    """Captured step outputs and summary from one detector invocation.

    Attributes
    ----------
    outputs : dict[str, str]
        Parsed ``GITHUB_OUTPUT`` step outputs written by the detector.
    summary : str
        Markdown written to ``GITHUB_STEP_SUMMARY``.
    stdout : str
        Standard output captured from the detector run.
    """

    outputs: dict[str, str]
    summary: str
    stdout: str

    @property
    def matrix(self) -> list[dict[str, object]]:
        """Return the parsed matrix entries.

        Returns
        -------
        list[dict[str, object]]
            The ``include`` entries of the detector's ``matrix`` output.
        """
        payload = json.loads(self.outputs["matrix"])
        assert isinstance(payload, dict), "matrix output must be an object"
        entries = payload.get("include")
        assert isinstance(entries, list), "matrix output must have an include list"
        return typ.cast("list[dict[str, object]]", entries)


def run_git(repo: Path, *arguments: str, commit_date: str | None = None) -> None:
    """Run Git in ``repo`` with deterministic identity and optional date.

    Parameters
    ----------
    repo : pathlib.Path
        Repository directory passed to ``git -C``.
    *arguments : str
        Git arguments to execute.
    commit_date : str | None, optional
        Timestamp assigned to both author and committer when set.

    Raises
    ------
    subprocess.CalledProcessError
        If Git exits with a non-zero status.
    """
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
    """Create a Git repository whose only commit predates the window.

    Parameters
    ----------
    root : pathlib.Path
        Scratch directory that receives the ``repo`` child directory.

    Returns
    -------
    pathlib.Path
        Path to the initialized repository.
    """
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
    """Write ``files``, stage them, and commit with the supplied date.

    Parameters
    ----------
    repo : pathlib.Path
        Repository directory that receives the committed files.
    files : dict[str, str]
        Mapping from repository-relative path to file content.
    commit_date : str | None, optional
        Timestamp assigned to the commit when set.
    message : str, optional
        Commit message used for the fixture commit.
    """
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
    """Run the real pinned detector against ``repo`` and capture its outputs.

    Parameters
    ----------
    scripts : dict[str, Path]
        Mapping of pinned script names to downloaded paths.
    work_dir : pathlib.Path
        Scratch directory that receives per-run output files.
    repo : pathlib.Path
        Disposable Git repository passed as the detector's working directory.
    request : DetectorRequest
        Detector inputs and output location name.

    Returns
    -------
    DetectorRun
        Captured step outputs, summary, and stdout.

    Raises
    ------
    AssertionError
        If the detector exits with a non-zero status.
    """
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
    """Inputs for one pinned-runner invocation.

    Attributes
    ----------
    files : str
        Space-separated changed files passed as ``INPUT_FILES``.
    shard_count : int
        Shard count supplied as ``INPUT_SHARD_COUNT``.
    allow_no_mutants : bool
        Whether an empty inventory is accepted by the caller policy.
    mutants : int
        Number of mutants the stub ``cargo`` reports in its inventory.
    """

    files: str = ""
    shard_count: int = 1
    allow_no_mutants: bool = False
    mutants: int = 0


@dataclasses.dataclass(frozen=True)
class SummaryRequest:
    """Inputs for one pinned-summary invocation.

    Attributes
    ----------
    report_root : pathlib.Path
        Report root containing ``mutation-report-*`` shard directories.
    allow_no_mutants : bool
        Whether an empty run is accepted by the caller policy.
    """

    report_root: Path
    allow_no_mutants: bool = False


def write_shard(report_root: Path, name: str, *, mutants: int = 0) -> None:
    """Write one downloaded shard artefact with the given mutant count.

    Parameters
    ----------
    report_root : pathlib.Path
        Report root that receives the shard directory.
    name : str
        Shard directory name, such as ``mutation-report-root-0``.
    mutants : int, optional
        Number of mutant inventory entries written to ``mutants.json``.
    """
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
    """Run the pinned runner in a scratch crate with a stub ``cargo``.

    Parameters
    ----------
    script : pathlib.Path
        Downloaded ``mutation_run_cargo.py`` script to execute.
    work_dir : pathlib.Path
        Scratch directory that receives the crate and stub ``cargo``.
    request : RunnerRequest
        Runner inputs and stub inventory size.

    Returns
    -------
    subprocess.CompletedProcess[str]
        Completed process from the pinned runner.
    """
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
    """Run the pinned summary over ``request.report_root``.

    Parameters
    ----------
    script : pathlib.Path
        Downloaded ``mutation_summarize_cargo.py`` script to execute.
    work_dir : pathlib.Path
        Scratch directory that receives the captured summary file.
    request : SummaryRequest
        Report root and strictness for the summary run.

    Returns
    -------
    tuple[subprocess.CompletedProcess[str], str]
        Completed process and the Markdown written to the summary file.
    """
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
