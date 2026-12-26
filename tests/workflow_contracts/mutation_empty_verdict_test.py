"""Exercise the pinned mutation runner and summary empty-inventory verdicts.

Scheduled mutation runs should skip in detection when no in-scope path
changed, but an executed run that enumerates no mutants must still fail
under the caller's ``allow-no-mutants: false`` policy (#1132). These tests
run the pinned shared runner and summary scripts against scratch directories
outside the checkout, including a completely empty manual dispatch whose
root shards all enumerate nothing.
"""

from __future__ import annotations

from pathlib import Path

from mutation_shared_scripts import pinned_scripts
from mutation_test_support import (
    RunnerRequest,
    SummaryRequest,
    run_runner,
    run_summary,
    write_shard,
)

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


def _dispatch_report_root(tmp_path: Path) -> Path:
    """Create a report root shaped like an all-empty manual dispatch."""
    report_root = tmp_path / "reports"
    for shard in range(DISPATCH_SHARDS):
        write_shard(report_root, f"mutation-report-root-{shard}")
    write_shard(report_root, f"mutation-report-{COMPANION_SLUG}-0")
    return report_root


def _run_empty_runner(
    pinned_scripts: dict[str, Path], tmp_path: Path, request: RunnerRequest
) -> tuple[int, str]:
    """Run the pinned runner and return its exit code and combined output."""
    completed = run_runner(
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
    completed, summary = run_summary(
        pinned_scripts["mutation_summarize_cargo.py"],
        tmp_path,
        SummaryRequest(report_root=report_root),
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
    write_shard(report_root, f"mutation-report-{COMPANION_SLUG}-0", mutants=1)
    completed, _summary = run_summary(
        pinned_scripts["mutation_summarize_cargo.py"],
        tmp_path,
        SummaryRequest(report_root=report_root),
    )
    output = completed.stdout + completed.stderr
    assert completed.returncode == 0, output
    assert "mutation_summary_mutants=1" in output, output
