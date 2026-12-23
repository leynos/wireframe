"""Exercise the pinned mutation runner and summary empty-inventory verdicts.

Scheduled mutation runs should skip in detection when no in-scope path
changed, but an executed run that enumerates no mutants must still fail
under the caller's ``allow-no-mutants: false`` policy (#1132). These tests
run the pinned shared runner and summary scripts against scratch directories
outside the checkout, including a completely empty manual dispatch whose
root shards all enumerate nothing.
"""

from __future__ import annotations

import dataclasses
import json
import os
import shlex
import stat
import subprocess
from pathlib import Path

from mutation_shared_scripts import caller_settings, pinned_scripts, run_script

RUNNER_ERROR = (
    "no mutants were found, so this run proved nothing; widen the filters, "
    "or set allow-no-mutants: true if an empty run is expected here"
)
SUMMARY_ERROR = (
    "no mutants were found in any shard, so this run proved nothing; widen "
    "the filters, or set allow-no-mutants: true if an empty run is expected "
    "here"
)
OPT_IN_NOTICE = "which this caller has declared expected"
DISPATCH_SHARDS = 8
COMPANION_SLUG = "wireframe_testing"


def _write_shard(report_root: Path, name: str, *, mutants: int = 0) -> None:
    """Write one downloaded shard artefact with the given mutant count."""
    directory = report_root / name
    directory.mkdir(parents=True, exist_ok=True)
    inventory = [{"function": f"fixture_{index}"} for index in range(mutants)]
    (directory / "mutants.json").write_text(
        json.dumps(inventory), encoding="utf-8"
    )
    (directory / "outcomes.json").write_text(
        json.dumps({"outcomes": []}), encoding="utf-8"
    )


def _install_stub_cargo(bin_dir: Path, record: Path) -> None:
    """Install a cargo stand-in that exits 0 after writing an empty inventory."""
    bin_dir.mkdir(parents=True, exist_ok=True)
    cargo = bin_dir / "cargo"
    cargo.write_text(
        "#!/bin/sh\n"
        f"printf '%s\\n' \"$@\" > {shlex.quote(str(record))}\n"
        "mkdir -p mutants.out\n"
        "printf '[]\\n' > mutants.out/mutants.json\n"
        "exit 0\n",
        encoding="utf-8",
    )
    cargo.chmod(cargo.stat().st_mode | stat.S_IXUSR)


@dataclasses.dataclass(frozen=True)
class RunnerRequest:
    """Inputs for one pinned-runner invocation."""

    files: str = ""
    shard_count: int = 1
    allow_no_mutants: bool = False


def _run_runner(
    script: Path,
    tmp_path: Path,
    request: RunnerRequest,
) -> subprocess.CompletedProcess[str]:
    """Run the pinned runner in a scratch crate with a stub ``cargo``."""
    run_dir = tmp_path / "crate"
    run_dir.mkdir(parents=True)
    bin_dir = tmp_path / "bin"
    record = tmp_path / "cargo-arguments.txt"
    _install_stub_cargo(bin_dir, record)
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


def _run_summary(
    script: Path,
    tmp_path: Path,
    report_root: Path,
    *,
    allow_no_mutants: bool = False,
) -> tuple[subprocess.CompletedProcess[str], str]:
    """Run the pinned summary over ``report_root`` and return the job summary."""
    summary_path = tmp_path / "summary.md"
    summary_path.touch()
    completed = run_script(
        script,
        cwd=tmp_path,
        overrides={
            "INPUT_REPORT_ROOT": str(report_root),
            "INPUT_ALLOW_NO_MUTANTS": "true" if allow_no_mutants else "false",
            "GITHUB_STEP_SUMMARY": str(summary_path),
        },
    )
    return completed, summary_path.read_text(encoding="utf-8")


def _dispatch_report_root(tmp_path: Path) -> Path:
    """Create a report root shaped like an all-empty manual dispatch."""
    report_root = tmp_path / "reports"
    for shard in range(DISPATCH_SHARDS):
        _write_shard(report_root, f"mutation-report-root-{shard}")
    _write_shard(report_root, f"mutation-report-{COMPANION_SLUG}-0")
    return report_root


def _run_empty_runner(
    pinned_scripts: dict[str, Path], tmp_path: Path, request: RunnerRequest
) -> tuple[int, str]:
    """Run the pinned runner and return its exit code and combined output."""
    completed = _run_runner(
        pinned_scripts["mutation_run_cargo.py"], tmp_path, request
    )
    return completed.returncode, completed.stdout + completed.stderr


def test_scoped_empty_inventory_fails_strict_runner(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """A scoped scheduled run that enumerates nothing fails the step."""
    code, output = _run_empty_runner(
        pinned_scripts,
        tmp_path,
        RunnerRequest(files="examples/packet_enum_impl/preflight.rs"),
    )
    assert code == 1, output
    assert "::error title=Mutation testing::" in output, output
    assert RUNNER_ERROR in output, output


def test_sharded_empty_shard_passes_strict_runner(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """One empty root shard is ordinary; the summary sees the whole run."""
    code, output = _run_empty_runner(
        pinned_scripts,
        tmp_path,
        RunnerRequest(shard_count=DISPATCH_SHARDS),
    )
    assert code == 0, output
    assert "mutation_cargo_outcome=no mutants found in this shard" in output, output


def test_opted_in_empty_run_passes_with_a_notice(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """The shared opt-out changes the verdict but still announces the empty run."""
    code, output = _run_empty_runner(
        pinned_scripts,
        tmp_path,
        RunnerRequest(allow_no_mutants=True),
    )
    assert code == 0, output
    assert "::notice title=Mutation testing::" in output, output
    assert OPT_IN_NOTICE in output, output


def test_completely_empty_manual_dispatch_fails_strict_summary(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """Every shard reporting an empty inventory fails despite sharded runner passes."""
    report_root = _dispatch_report_root(tmp_path)
    completed, summary = _run_summary(
        pinned_scripts["mutation_summarize_cargo.py"], tmp_path, report_root
    )
    output = completed.stdout + completed.stderr
    assert completed.returncode == 1, output
    assert "::error title=Mutation testing::" in output, output
    assert SUMMARY_ERROR in output, output
    assert "## Mutation testing results" in summary, summary


def test_summary_passes_when_any_shard_enumerated_a_mutant(
    pinned_scripts: dict[str, Path], tmp_path: Path
) -> None:
    """A populated shard keeps the run from being an all-empty dispatch."""
    report_root = _dispatch_report_root(tmp_path)
    _write_shard(
        report_root, f"mutation-report-{COMPANION_SLUG}-0", mutants=1
    )
    completed, _summary = _run_summary(
        pinned_scripts["mutation_summarize_cargo.py"], tmp_path, report_root
    )
    output = completed.stdout + completed.stderr
    assert completed.returncode == 0, output
    assert "mutation_summary_mutants=1" in output, output
