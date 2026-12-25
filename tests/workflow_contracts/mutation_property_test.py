"""Drive mutation scope and empty-inventory verdicts across generated inputs.

The named workflow contract tests pin representative paths, counts, and shard
layouts. These property cases draw changed-path sets, mutant counts, and shard
populations, then run the real pinned shared scripts so a rule that holds only
for the examples fails here. All disposable repositories and reports live
outside the checkout (#1132).
"""

from __future__ import annotations

import dataclasses
from pathlib import Path, PurePosixPath

import pytest
from hypothesis import HealthCheck, given, settings
from hypothesis import strategies as st

from mutation_shared_scripts import caller_settings, pinned_scripts
from mutation_test_support import (
    DetectorRequest,
    RunnerRequest,
    SummaryRequest,
    commit_files,
    init_repo,
    run_detector,
    run_runner,
    run_summary,
    write_shard,
)

PROPERTY_SETTINGS = settings(
    max_examples=15,
    deadline=None,
    suppress_health_check=[HealthCheck.too_slow],
)


@dataclasses.dataclass(frozen=True)
class RunnerCase:
    """Generated runner inputs and the expected strict-run verdict.

    Attributes
    ----------
    mutants : int
        Number of mutants the stub ``cargo`` reports.
    shard_count : int
        Root shard count passed to the runner; only ``1`` is unsharded.
    allow_no_mutants : bool
        Caller policy for whether an empty inventory is accepted.
    """

    mutants: int
    shard_count: int
    allow_no_mutants: bool


@dataclasses.dataclass(frozen=True)
class SummaryCase:
    """Generated shard report layout and strictness for one summary run.

    Attributes
    ----------
    root_shards : int
        Number of root shard report directories to write.
    companion_shards : int
        Number of companion shard report directories to write.
    populated : frozenset[int]
        Flat shard indices whose ``mutants.json`` reports at least one mutant.
    allow_no_mutants : bool
        Caller policy for whether an empty run is accepted.
    """

    root_shards: int
    companion_shards: int
    populated: frozenset[int]
    allow_no_mutants: bool


PATH_CATEGORIES = st.sampled_from([
    "root",
    "companion",
    "example",
    "bench",
    "root_test_suffix",
    "root_tests_dir",
    "companion_test_suffix",
    "other_rs",
    "docs_md",
])
FILE_STEM = st.from_regex(r"[a-z][a-z0-9_]{0,8}", fullmatch=True)
ROOT_SCOPE = PurePosixPath("src")
COMPANION_SCOPE = PurePosixPath("wireframe_testing/src")
TEST_SUFFIXES = ("_test.rs", "_tests.rs")


def _relative_path(category: str, stem: str) -> str:
    """Return a repo-relative fixture path for ``category`` and ``stem``."""
    match category:
        case "root":
            return f"src/{stem}.rs"
        case "companion":
            return f"wireframe_testing/src/{stem}.rs"
        case "example":
            return f"examples/{stem}.rs"
        case "bench":
            return f"benches/{stem}.rs"
        case "root_test_suffix":
            return f"src/{stem}_test.rs"
        case "root_tests_dir":
            return f"src/tests/{stem}.rs"
        case "companion_test_suffix":
            return f"wireframe_testing/src/{stem}_test.rs"
        case "other_rs":
            return f"docs/{stem}.rs"
        case _:
            return f"docs/{stem}.md"


def _expected_bucket(path: str) -> str | None:
    """Return the expected mutation target for ``path``, or ``None``."""
    pure = PurePosixPath(path)
    if pure.suffix != ".rs":
        return None
    if pure.name.endswith(TEST_SUFFIXES) or "tests" in pure.parent.parts:
        return None
    if pure.is_relative_to(COMPANION_SCOPE):
        return "companion"
    if pure.is_relative_to(ROOT_SCOPE):
        return "root"
    return None


@st.composite
def _changed_path_sets(draw: st.DrawFn) -> list[str]:
    """Draw a distinct sorted set of changed repo-relative paths."""
    entries = draw(st.lists(st.tuples(PATH_CATEGORIES, FILE_STEM), max_size=6))
    return sorted({
        _relative_path(category, stem) for category, stem in entries
    })


def _expected_matrix(paths: list[str]) -> list[dict[str, object]]:
    """Return the expected scoped matrix for ``paths``."""
    root = sorted(path for path in paths if _expected_bucket(path) == "root")
    companion = sorted(
        str(PurePosixPath(path).relative_to("wireframe_testing"))
        for path in paths
        if _expected_bucket(path) == "companion"
    )
    entries: list[dict[str, object]] = []
    if root:
        entries.append({
            "dir": ".",
            "slug": "root",
            "files": " ".join(root),
            "shard": 0,
            "shard_count": 1,
        })
    if companion:
        entries.append({
            "dir": "wireframe_testing",
            "slug": "wireframe_testing",
            "files": " ".join(companion),
            "shard": 0,
            "shard_count": 1,
        })
    return entries


@PROPERTY_SETTINGS
@given(paths=_changed_path_sets())
def test_detector_dispatches_exactly_in_scope_changed_paths(
    pinned_scripts: dict[str, Path],
    tmp_path_factory: pytest.TempPathFactory,
    paths: list[str],
) -> None:
    """The pinned detector dispatches iff a changed path is mutable and in scope."""
    case_dir = tmp_path_factory.mktemp("detector-property")
    repo = init_repo(case_dir)
    if paths:
        commit_files(
            repo,
            {path: "pub fn changed() {}\n" for path in paths},
            message="property change",
        )
    settings = caller_settings()
    run = run_detector(
        pinned_scripts,
        case_dir,
        repo,
        DetectorRequest(
            run_name="scope",
            paths=str(settings["paths"]),
            extra_crate_dirs=str(settings["extra-crate-dirs"]),
        ),
    )
    expected = _expected_matrix(paths)
    expected_has_changes = "true" if expected else "false"
    assert run.outputs["has_changes"] == expected_has_changes, (
        f"paths={paths!r}\nexpected has_changes={expected_has_changes!r}\n"
        f"{run.stdout}\n{run.summary}"
    )
    root = sorted(path for path in paths if _expected_bucket(path) == "root")
    expected_root_files = " ".join(root)
    assert run.outputs["root_files"] == expected_root_files, (
        f"paths={paths!r}\nexpected root_files={expected_root_files!r}\n"
        f"{run.stdout}"
    )
    assert run.matrix == expected, (
        f"paths={paths!r}\nexpected matrix={expected!r}\n{run.stdout}"
    )


RUNNER_CASES = st.builds(
    RunnerCase,
    mutants=st.integers(min_value=0, max_value=6),
    shard_count=st.sampled_from([1, 8]),
    allow_no_mutants=st.booleans(),
)


@PROPERTY_SETTINGS
@given(case=RUNNER_CASES)
def test_runner_fails_exactly_on_an_empty_strict_run(
    pinned_scripts: dict[str, Path],
    tmp_path_factory: pytest.TempPathFactory,
    case: RunnerCase,
) -> None:
    """The pinned runner fails iff an unsharded strict run enumerates nothing."""
    case_dir = tmp_path_factory.mktemp("runner-property")
    completed = run_runner(
        pinned_scripts["mutation_run_cargo.py"],
        case_dir,
        RunnerRequest(
            shard_count=case.shard_count,
            allow_no_mutants=case.allow_no_mutants,
            mutants=case.mutants,
        ),
    )
    output = completed.stdout + completed.stderr
    expected_failure = (
        case.mutants == 0 and not case.allow_no_mutants and case.shard_count == 1
    )
    expected_code = 1 if expected_failure else 0
    assert completed.returncode == expected_code, (
        f"case={case!r}\nexpected exit={expected_code}\n{output}"
    )


@st.composite
def _summary_cases(draw: st.DrawFn) -> SummaryCase:
    """Draw shard counts, populated indices, and strictness for one summary."""
    root_shards = draw(st.integers(min_value=1, max_value=10))
    companion_shards = draw(st.integers(min_value=1, max_value=2))
    total = root_shards + companion_shards
    populated = draw(st.sets(st.integers(min_value=0, max_value=total - 1)))
    return SummaryCase(
        root_shards=root_shards,
        companion_shards=companion_shards,
        populated=frozenset(populated),
        allow_no_mutants=draw(st.booleans()),
    )


@PROPERTY_SETTINGS
@given(case=_summary_cases())
def test_summary_fails_only_when_every_shard_is_empty(
    pinned_scripts: dict[str, Path],
    tmp_path_factory: pytest.TempPathFactory,
    case: SummaryCase,
) -> None:
    """The pinned summary fails iff no shard enumerated a mutant and strict."""
    case_dir = tmp_path_factory.mktemp("summary-property")
    report_root = case_dir / "reports"
    for index in range(case.root_shards):
        write_shard(
            report_root,
            f"mutation-report-root-{index}",
            mutants=1 if index in case.populated else 0,
        )
    for index in range(case.companion_shards):
        flat = case.root_shards + index
        write_shard(
            report_root,
            f"mutation-report-wireframe_testing-{index}",
            mutants=1 if flat in case.populated else 0,
        )
    completed, _summary = run_summary(
        pinned_scripts["mutation_summarize_cargo.py"],
        case_dir,
        SummaryRequest(
            report_root=report_root,
            allow_no_mutants=case.allow_no_mutants,
        ),
    )
    output = completed.stdout + completed.stderr
    expected_failure = not case.populated and not case.allow_no_mutants
    expected_code = 1 if expected_failure else 0
    assert completed.returncode == expected_code, (
        f"case={case!r}\nexpected exit={expected_code}\n{output}"
    )
