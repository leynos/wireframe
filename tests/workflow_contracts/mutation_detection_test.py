"""Exercise the pinned shared detector with Wireframe's caller settings.

The scheduled mutation workflow's scope lives in the caller's ``with:`` block
and in the shared detector script at the pinned shared-actions commit. These
tests run that real detector against disposable Git repositories outside the
checkout, using the caller's inputs, so an example- or bench-only change skips
instead of dispatching a shard that would enumerate nothing, and mixed or
companion-only changes emit the expected scoped matrix (#1132). The detector
fixture does not itself prove that cargo-mutants enumerates the companion
files a shard receives.
"""

from __future__ import annotations

from pathlib import Path

from mutation_shared_scripts import caller_settings, pinned_scripts
from mutation_test_support import (
    OLD_COMMIT_DATE,
    DetectorRequest,
    commit_files,
    init_repo,
    run_detector,
)

DEFAULT_PATHS = "src/,examples/,benches/"
EXAMPLE_PATH = "examples/packet_enum_impl/preflight.rs"
BENCH_PATH = "benches/codec_performance.rs"
ROOT_PATH = "src/lib.rs"
COMPANION_PATH = "wireframe_testing/src/echo_server.rs"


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
    repo = init_repo(tmp_path)
    commit_files(
        repo,
        {EXAMPLE_PATH: "/// Original prose.\nfn preflight() {}\n"},
        commit_date=OLD_COMMIT_DATE,
    )
    commit_files(
        repo,
        {EXAMPLE_PATH: "/// Updated prose only.\nfn preflight() {}\n"},
        message="edit example doc comment",
    )

    fixed = run_detector(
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

    previous = run_detector(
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
    repo = init_repo(tmp_path)
    commit_files(
        repo,
        {BENCH_PATH: "fn bench_old() {}\n"},
        commit_date=OLD_COMMIT_DATE,
    )
    commit_files(repo, {BENCH_PATH: "fn bench_new() {}\n"}, message="edit bench")

    fixed = run_detector(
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
    repo = init_repo(tmp_path)
    commit_files(repo, {"README.md": "updated prose only\n"}, message="docs edit")

    run = run_detector(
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
    repo = init_repo(tmp_path)
    commit_files(
        repo,
        {
            EXAMPLE_PATH: "fn preflight() {}\n",
            BENCH_PATH: "fn bench() {}\n",
            ROOT_PATH: "pub fn root() {}\n",
        },
        commit_date=OLD_COMMIT_DATE,
    )
    commit_files(
        repo,
        {
            EXAMPLE_PATH: "fn preflight() { println!(\"changed\"); }\n",
            BENCH_PATH: "fn bench() { println!(\"changed\"); }\n",
            ROOT_PATH: "pub fn root() { let _ = 1; }\n",
        },
        message="mixed change",
    )

    run = run_detector(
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
    repo = init_repo(tmp_path)
    commit_files(
        repo,
        {COMPANION_PATH: "pub fn old() {}\n"},
        commit_date=OLD_COMMIT_DATE,
    )
    commit_files(
        repo,
        {COMPANION_PATH: "pub fn updated() {}\n"},
        message="companion change",
    )

    run = run_detector(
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
    repo = init_repo(tmp_path)

    run = run_detector(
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
