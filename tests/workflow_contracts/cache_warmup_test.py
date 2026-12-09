"""Hold the post-merge split of ``ci.yml`` to its reviewed shape.

A push to ``main`` used to rerun the whole pull-request lane on a paid
Ubicloud runner. Only part of that work is worth paying for: the compilation
that writes the cache entries pull requests restore. Ubicloud runners keep
their own cache store, so an entry written on a GitHub-hosted runner is
invisible to the Ubicloud pull-request lane, and the warm-up has to stay
where its readers are. Everything else a push repeats, the pull request has
already passed, so it moves to the free hosted pool.

The contracts below check behaviour, by evaluating the workflow's expressions
against representative event contexts (``ci_expressions``). They pin no runner
label or placement:

- a push saves no Rust cache from ``build-test``: no cargo archive, whose
  hosted key ``coverage-upload`` already owns, and no sccache directory, which
  ``setup-rust`` saves on every hosted push to the default branch unless
  sccache is off;
- ``cache-warmup`` saves the same cache keys the pull-request lane restores:
  the same pinned ``setup-rust`` with the inputs that lane resolves, and the
  same environment and permissions;
- ``cache-warmup`` repeats every compiling step of ``build-test`` verbatim,
  in order, and leaves out only the reviewed steps that compile no Rust.

The last is what keeps the two jobs from drifting apart. A step added to
``build-test`` is mirrored by default; leaving it out means naming it in
``NON_COMPILING_STEPS`` with a command this module accepts as non-compiling.

Run via ``make test-workflow-contracts``.
"""

from __future__ import annotations

import re
import typing as typ

from ci_expressions import render
from workflow_loader import repository_workflows

SETUP_RUST_RE: typ.Final = re.compile(
    r"^leynos/shared-actions/\.github/actions/setup-rust@[0-9a-f]{40}$"
)

#: ``build-test`` steps the warm-up leaves out, each because it compiles no
#: Rust and so writes nothing a pull request restores. The coverage step does
#: compile, but it is pull-request-only, and ``coverage-main.yml``'s
#: ``coverage-warmup`` warms the instrumented build it reads.
NON_COMPILING_STEPS: typ.Final = frozenset({
    "Install mdtablefix",
    "Format",
    "Setup uv",
    "Install Nixie and Merman CLI",
    "Lint Markdown",
    "Enforce en-GB-oxendict spelling",
    "Validate Mermaid diagrams",
    "Workflow contract tests",
    "Release script tests",
    "Test and Measure Coverage",
})

#: Make targets that invoke no compiler: rustfmt, Markdown, spelling, Mermaid
#: and Python checks.
NON_COMPILING_TARGETS: typ.Final = frozenset({
    "check-fmt",
    "spelling",
    "nixie",
    "test-workflow-contracts",
    "test-release-scripts",
})

#: Actions an excluded step may use: installers of non-Rust tools, the
#: Markdown linter, and the pull-request-only coverage generator.
NON_COMPILING_ACTIONS: typ.Final = (
    "leynos/shared-actions/.github/actions/install-mdtablefix@",
    "leynos/shared-actions/.github/actions/install-nixie@",
    "leynos/shared-actions/.github/actions/generate-coverage@",
    "astral-sh/setup-uv@",
    "DavidAnson/markdownlint-cli2-action@",
)

_PULL_REQUEST: typ.Final = {
    "github.event_name": "pull_request",
    "github.event.pull_request.head.repo.fork": False,
    "github.event.pull_request.user.login": "leynos",
}

PUSH: typ.Final = {"github.event_name": "push"}


def _job(name: str) -> dict[str, typ.Any]:
    """Return one ``ci.yml`` job, failing clearly when it is absent."""
    jobs = typ.cast("dict[str, typ.Any]", repository_workflows()["ci.yml"]["jobs"])
    assert name in jobs, f"ci.yml must declare the {name} job"
    return jobs[name]


def _steps(name: str) -> list[dict[str, typ.Any]]:
    """Return one ``ci.yml`` job's steps."""
    return typ.cast("list[dict[str, typ.Any]]", _job(name)["steps"])


def _setup_rust(name: str) -> dict[str, typ.Any]:
    """Return the job's single ``setup-rust`` step."""
    matches = [
        step for step in _steps(name) if SETUP_RUST_RE.match(str(step.get("uses", "")))
    ]
    assert len(matches) == 1, f"{name} must set up Rust exactly once"
    return matches[0]


def _inputs(step: dict[str, typ.Any], context: dict[str, object]) -> dict[str, str]:
    """Resolve a step's ``with:`` inputs for one event."""
    inputs = step.get("with") or {}
    return {key: render(value, context) for key, value in inputs.items()}


def _without_inputs(step: dict[str, typ.Any]) -> dict[str, typ.Any]:
    """Return the step with its ``with:`` removed, for structural comparison."""
    return {key: value for key, value in step.items() if key != "with"}


def test_hosted_push_writes_no_rust_cache() -> None:
    """Scenario: ``build-test`` runs for a push on the hosted pool.

    Invariant: it neither saves the cargo archive nor runs sccache. The
    hosted archive key is ``coverage-upload``'s, and a key with two writers
    can end up written but unreadable. ``setup-rust`` saves its sccache
    directory on every hosted push to the default branch, up to 2 GiB of the
    repository's cache quota, and offers no input that keeps sccache but
    skips the save, so sccache is off.
    """
    inputs = _inputs(_setup_rust("build-test"), PUSH)
    assert inputs.get("save-cache") == "false", inputs
    assert inputs.get("use-sccache") == "false", inputs


def test_warmup_resolves_the_pull_request_setup() -> None:
    """Scenario: the warm-up writes cache entries a pull request will look up.

    Invariant: its ``setup-rust`` is the same pinned action with the inputs
    the pull-request lane resolves, and its job environment and permissions
    are that lane's. sccache keys hash the compiler's arguments and its
    ``CARGO_`` environment, so any difference here is a key no pull request
    asks for.
    """
    warmup = _setup_rust("cache-warmup")
    lane = _setup_rust("build-test")
    assert warmup["uses"] == lane["uses"]
    assert _inputs(warmup, PUSH) == _inputs(lane, _PULL_REQUEST)
    assert _job("cache-warmup").get("env") == _job("build-test").get("env")
    assert _job("cache-warmup").get("permissions") == (
        _job("build-test").get("permissions")
    )


def test_warmup_mirrors_every_compiling_step() -> None:
    """Scenario: a compiling step is added to, or changed in, ``build-test``.

    Invariant: the warm-up runs the same steps, verbatim and in order, less
    the reviewed non-compiling ones. Verbatim, because the same command is
    the only cheap proof of the same compile; ``setup-rust``'s inputs are
    compared by effect in the test above instead, since they differ by event.
    """
    expected = [
        _without_inputs(step)
        for step in _steps("build-test")
        if step.get("name") not in NON_COMPILING_STEPS
    ]
    actual = [_without_inputs(step) for step in _steps("cache-warmup")]
    assert actual == expected


def test_every_excluded_step_exists_and_compiles_nothing() -> None:
    """Scenario: a step is left out of the warm-up.

    Invariant: it names a real ``build-test`` step, and that step runs only
    non-compiling Make targets or uses only a non-compiling action. A stale
    name would exempt whatever later took it; an unchecked one could exempt
    a compile.
    """
    steps = {str(step.get("name")): step for step in _steps("build-test")}
    assert NON_COMPILING_STEPS <= set(steps), sorted(NON_COMPILING_STEPS - set(steps))
    for name in sorted(NON_COMPILING_STEPS):
        step = steps[name]
        if "run" in step:
            targets = set(re.findall(r"\bmake\s+(\S+)", str(step["run"])))
            assert targets, f"{name!r} runs no Make target this contract can read"
            assert targets <= NON_COMPILING_TARGETS, f"{name!r} runs {sorted(targets)}"
        else:
            assert str(step.get("uses", "")).startswith(NON_COMPILING_ACTIONS), name
