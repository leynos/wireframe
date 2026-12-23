"""Exercise the pinned shared detector with Wireframe's caller settings.

The scheduled mutation workflow's scope lives in the caller's ``with:`` block
and in the shared detector script at the pinned shared-actions commit. These
tests run that real detector against disposable Git repositories outside the
checkout, using the caller's inputs, so an example-, bench-, or companion-only
change cannot regress into a shard that enumerates nothing (#1132).
"""

from __future__ import annotations

import dataclasses
import json
import os
import subprocess
import typing as typ
from pathlib import Path

from mutation_shared_scripts import (
    caller_settings,
    pinned_scripts,
    read_step_outputs,
    run_script,
)

OLD_COMMIT_DATE = "2000-01-01T00:00:00 +0000"
DEFAULT_PATHS = "src/,examples/,benches/"
EXAMPLE_PATH = "examples/packet_enum_impl/preflight.rs"
BENCH_PATH = "benches/codec_performance.rs"
ROOT_PATH = "src/lib.rs"
COMPANION_PATH = "wireframe_testing/src/echo_server.rs"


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


def _git(repo: Path, *arguments: str, commit_date: str | None = None) -> None:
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


def _init_repo(tmp_path: Path) -> Path:
    """Create a Git repository whose only commit predates the window."""
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-q", "-b", "main")
    _commit_files(repo, {"README.md": "contract fixture\n"}, commit_date=OLD_COMMIT_DATE)
    return repo


def _commit_files(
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
        _git(repo, "add", name)
    _git(repo, "commit", "-q", "-m", message, commit_date=commit_date)


def _run_detector(
    scripts: dict[str, Path],
    tmp_path: Path,
    repo: Path,
    request: DetectorRequest,
) -> DetectorRun:
    """Run the real pinned detector against ``repo`` and capture its outputs."""
    run_dir = tmp_path / "runs" / request.run_name
    run_dir.mkdir(parents=True, exist_ok=True)
    output_path = run_dir / "github_output"
    summary_path = run_dir / "github_summary"
    output_path.touch()
    summary_path.touch()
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


def _caller_paths() -> str:
    """Return the caller's configured root path scope."""
    return str(caller_settings()["paths"])


def _caller_companion() -> str:
    """Return the caller's configured extra crate directories."""
    return str(caller_settings()["extra-crate-dirs"])


def _caller_shards() -> str:
    """Return the caller's configured dispatch shard count."""
    return str(caller_settings()["shard-count"])


def test_example_doc_comment_change_skips_with_caller_scope(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """An example-only doc-comment change no longer dispatches a root shard."""
    repo = _init_repo(tmp_path)
    _commit_files(
        repo,
        {EXAMPLE_PATH: "/// Original prose.\nfn preflight() {}\n"},
        commit_date=OLD_COMMIT_DATE,
    )
    _commit_files(
        repo,
        {EXAMPLE_PATH: "/// Updated prose only.\nfn preflight() {}\n"},
        message="edit example doc comment",
    )

    fixed = _run_detector(
        pinned_scripts,
        tmp_path,
        repo,
        DetectorRequest(
            run_name="fixed",
            paths=_caller_paths(),
            extra_crate_dirs=_caller_companion(),
        ),
    )
    assert fixed.outputs["has_changes"] == "false", fixed.stdout
    assert fixed.matrix == [], fixed.stdout
    assert "Mutation testing skipped" in fixed.summary, fixed.summary

    previous = _run_detector(
        pinned_scripts,
        tmp_path,
        repo,
        DetectorRequest(
            run_name="previous",
            paths=DEFAULT_PATHS,
            extra_crate_dirs=_caller_companion(),
        ),
    )
    assert previous.outputs["has_changes"] == "true", previous.stdout
    assert [entry["files"] for entry in previous.matrix] == [EXAMPLE_PATH], (
        previous.stdout
    )


def test_bench_only_change_skips_with_caller_scope(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """A bench-only change also skips rather than dispatching an empty shard."""
    repo = _init_repo(tmp_path)
    _commit_files(
        repo,
        {BENCH_PATH: "fn bench_old() {}\n"},
        commit_date=OLD_COMMIT_DATE,
    )
    _commit_files(repo, {BENCH_PATH: "fn bench_new() {}\n"}, message="edit bench")

    fixed = _run_detector(
        pinned_scripts,
        tmp_path,
        repo,
        DetectorRequest(
            run_name="fixed",
            paths=_caller_paths(),
            extra_crate_dirs=_caller_companion(),
        ),
    )
    assert fixed.outputs["has_changes"] == "false", fixed.stdout
    assert fixed.matrix == [], fixed.stdout


def test_no_matching_changes_skips(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """A recent commit outside the Rust candidate paths changes nothing."""
    repo = _init_repo(tmp_path)
    _commit_files(repo, {"README.md": "updated prose only\n"}, message="docs edit")

    run = _run_detector(
        pinned_scripts,
        tmp_path,
        repo,
        DetectorRequest(
            run_name="no-match",
            paths=_caller_paths(),
            extra_crate_dirs=_caller_companion(),
        ),
    )
    assert run.outputs["has_changes"] == "false", run.stdout
    assert run.matrix == [], run.stdout


def test_mixed_example_bench_and_root_change_emits_only_root_file(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """When mixed paths change, only the mutable root source reaches the matrix."""
    repo = _init_repo(tmp_path)
    _commit_files(
        repo,
        {
            EXAMPLE_PATH: "fn preflight() {}\n",
            BENCH_PATH: "fn bench() {}\n",
            ROOT_PATH: "pub fn root() {}\n",
        },
        commit_date=OLD_COMMIT_DATE,
    )
    _commit_files(
        repo,
        {
            EXAMPLE_PATH: "fn preflight() { println!(\"changed\"); }\n",
            BENCH_PATH: "fn bench() { println!(\"changed\"); }\n",
            ROOT_PATH: "pub fn root() { let _ = 1; }\n",
        },
        message="mixed change",
    )

    run = _run_detector(
        pinned_scripts,
        tmp_path,
        repo,
        DetectorRequest(
            run_name="mixed",
            paths=_caller_paths(),
            extra_crate_dirs=_caller_companion(),
        ),
    )
    assert run.outputs["has_changes"] == "true", run.stdout
    assert len(run.matrix) == 1, run.stdout
    entry = run.matrix[0]
    assert entry["dir"] == ".", run.stdout
    assert entry["files"] == ROOT_PATH, run.stdout
    assert run.outputs["root_files"] == ROOT_PATH, run.stdout


def test_companion_only_change_emits_one_companion_shard(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """A companion-only change emits exactly one crate-relative shard."""
    repo = _init_repo(tmp_path)
    _commit_files(
        repo,
        {COMPANION_PATH: "pub fn old() {}\n"},
        commit_date=OLD_COMMIT_DATE,
    )
    _commit_files(
        repo,
        {COMPANION_PATH: "pub fn updated() {}\n"},
        message="companion change",
    )

    run = _run_detector(
        pinned_scripts,
        tmp_path,
        repo,
        DetectorRequest(
            run_name="companion",
            paths=_caller_paths(),
            extra_crate_dirs=_caller_companion(),
        ),
    )
    assert run.outputs["has_changes"] == "true", run.stdout
    assert run.outputs["root_files"] == "", run.stdout
    assert run.matrix == [
        {
            "dir": "wireframe_testing",
            "slug": "wireframe_testing",
            "files": "src/echo_server.rs",
            "shard": 0,
            "shard_count": 1,
        }
    ], run.stdout


def test_manual_dispatch_emits_eight_root_shards_and_one_companion_shard(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """Dispatch bypasses detection and fans out eight root shards plus companion."""
    repo = _init_repo(tmp_path)

    run = _run_detector(
        pinned_scripts,
        tmp_path,
        repo,
        DetectorRequest(
            run_name="dispatch",
            event_name="workflow_dispatch",
            paths=_caller_paths(),
            extra_crate_dirs=_caller_companion(),
            shard_count=_caller_shards(),
        ),
    )
    assert run.outputs["has_changes"] == "true", run.stdout
    assert run.outputs["root_files"] == "", run.stdout
    root = [entry for entry in run.matrix if entry["dir"] == "."]
    companion = [entry for entry in run.matrix if entry["dir"] == "wireframe_testing"]
    assert len(root) == 8, run.stdout
    assert [entry["shard"] for entry in root] == list(range(8)), run.stdout
    assert all(
        entry["shard_count"] == 8 and entry["files"] == "" for entry in root
    ), run.stdout
    assert companion == [
        {
            "dir": "wireframe_testing",
            "slug": "wireframe_testing",
            "files": "",
            "shard": 0,
            "shard_count": 1,
        }
    ], run.stdout
