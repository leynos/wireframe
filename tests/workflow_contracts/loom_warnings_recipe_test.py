"""Pin ``make check-loom-warnings`` to the checks the scheduled lane needs.

The scheduled Advanced Tests lane builds the library under ``--cfg loom`` with
warnings denied, and one diagnostic stops it before a model runs. The blocking
lane runs ``make check-loom-warnings`` from ``ci.yml`` to catch that regression
per change, so the recipe is part of the contract.

Reading the recipe as commands rather than text matters here for the same
reasons as in ``makefile_recipe_test``: an ``@echo``, a rule inside an inactive
conditional, a duplicated rule, a command chained through a shell operator, or
a flag moved off one command all keep the words a text search looks for while
the check does nothing. The ``test-ui`` recipe is pinned in
``makefile_recipe_test``; the reading machinery lives in
``makefile_recipe_reader``.
"""

from __future__ import annotations

import shlex

import pytest

from makefile_recipe_reader import (
    executable_recipe_lines,
    has_make_conditional,
    recipe_for,
)
from runner_placement_reader import REPO_ROOT

TARGET = "check-loom-warnings"
LOOM_FLAG = "--cfg=loom"
WARNING_DENIAL = "-Dwarnings"
FEATURE_SELECTORS = frozenset({"--features", "-F"})
SHELL_OPERATORS = frozenset({"|", "||", "&&", ";", "&"})


def _tokens(command: str) -> list[str]:
    """Split one recipe command into shell words, operators kept apart.

    Parameters
    ----------
    command
        One executable recipe line, with Make variables still unexpanded.

    Returns
    -------
    list[str]
        The command's words, with ``|``, ``;`` and friends as own tokens.
    """
    lexer = shlex.shlex(command, posix=True, punctuation_chars="|&;")
    lexer.whitespace_split = True
    return list(lexer)


def _feature_values(tokens: list[str]) -> list[str]:
    """Return every feature value one cargo command names.

    Cargo accepts ``--features VALUE``, ``--features=VALUE``, ``-F VALUE`` and
    ``-FVALUE``, and combines repeated selectors. Every form is read, because a
    selector the contract does not see could re-enable metrics on the
    "disabled" check.

    Parameters
    ----------
    tokens
        A tokenized cargo command.

    Returns
    -------
    list[str]
        Each comma-separated feature value, in command order.
    """
    values: list[str] = []
    index = 0
    while index < len(tokens):
        token = tokens[index]
        if token in FEATURE_SELECTORS:
            assert index + 1 < len(tokens), f"{token} must carry a value"
            values.append(tokens[index + 1])
            index += 2
            continue
        if token.startswith("--features="):
            values.append(token.partition("=")[2])
        elif token.startswith("-F") and token != "-F":
            values.append(token[2:])
        index += 1
    return values


def _features(tokens: list[str]) -> set[str]:
    """Return every feature one cargo command selects.

    Parameters
    ----------
    tokens
        A tokenized cargo command.

    Returns
    -------
    set[str]
        The union of the comma-separated feature names, empty when none are
        named.
    """
    features: set[str] = set()
    for value in _feature_values(tokens):
        features.update(value.split(","))
    return features


def _encoded_flags(value: str) -> list[str]:
    """Return the quoted operands of the ``printf`` that builds the flags.

    The Makefile writes ``$$(printf '%s\\037%s' '--cfg=loom' '-Dwarnings')``.
    The quotes are part of the inner command's syntax: outside them the shell
    removes the backslash in ``\\037`` and the unit separator becomes the
    literal text ``037``. Comparing the whole quoted operands therefore refuses
    an unquoted format as well as a suffixed flag.

    Parameters
    ----------
    value
        The right-hand side of the command's ``CARGO_ENCODED_RUSTFLAGS``
        assignment.

    Returns
    -------
    list[str]
        The printf format followed by its flag operands, quotes preserved.
    """
    prefix, suffix = "$$(printf ", ")"
    assert value.startswith(prefix) and value.endswith(suffix), (
        f"the encoded flags must come from a printf substitution; got {value!r}"
    )
    return value[len(prefix) : -len(suffix)].split()


def _assert_encoded_flags(value: str) -> None:
    """Require the exact quoted unit-separated Loom flags for one check."""
    operands = _encoded_flags(value)
    expected = ["'%s\\037%s'", f"'{LOOM_FLAG}'", f"'{WARNING_DENIAL}'"]
    assert operands == expected, (
        f"each check must pass exactly {LOOM_FLAG} and {WARNING_DENIAL} "
        f"through a quoted unit-separated printf; got {operands!r}"
    )


def _commands(makefile: str) -> list[str]:
    """Return the commands a ``check-loom-warnings`` rule would run.

    Parameters
    ----------
    makefile
        The Makefile text to read.

    Returns
    -------
    list[str]
        Executable recipe lines, with narration removed.

    Raises
    ------
    AssertionError
        If the rule is missing, duplicated, or carries a Make conditional.
    """
    recipe = recipe_for(makefile, TARGET)
    assert not has_make_conditional(recipe), (
        f"{TARGET} must not gate a check behind a Make conditional"
    )
    return executable_recipe_lines(recipe)


def assert_loom_warnings_commands(commands: list[str]) -> None:
    """Require two warnings-denied Loom library checks, metrics on and off.

    Parameters
    ----------
    commands
        The executable lines of the ``check-loom-warnings`` recipe.

    Raises
    ------
    AssertionError
        If a command is chained through a shell operator, omits either encoded
        flag, checks something other than the library, or selects the wrong
        feature set.
    """
    assert len(commands) == 2, (
        f"{TARGET} must run exactly two library checks; found {len(commands)}"
    )
    parsed = [_tokens(command) for command in commands]
    for tokens in parsed:
        assert not SHELL_OPERATORS.intersection(tokens), (
            f"{TARGET} must run each check directly, not through a shell "
            f"operator: {tokens!r}"
        )
        assert len(tokens) >= 2, (
            f"each check must set an environment variable and name a program; "
            f"got {tokens!r}"
        )
        assignment, program, *arguments = tokens
        name, _, value = assignment.partition("=")
        assert name == "CARGO_ENCODED_RUSTFLAGS", (
            f"each check must set CARGO_ENCODED_RUSTFLAGS; got {name!r}"
        )
        _assert_encoded_flags(value)
        assert "--all-features" not in tokens, (
            "each check must pin its feature list, not enable all features"
        )
        assert program == "$(CARGO)", f"each check must run Cargo; got {program!r}"
        assert arguments[:4] == ["check", "-p", "wireframe", "--lib"], (
            f"each check must compile the wireframe library; got {arguments!r}"
        )
    with_metrics, without_metrics = parsed
    assert "--no-default-features" not in with_metrics, (
        "the metrics-enabled check must build the default feature set"
    )
    assert _features(with_metrics) == {"pool", "test-support"}, (
        "the metrics-enabled check must enable pool and test-support; "
        f"got {_features(with_metrics)!r}"
    )
    assert "--no-default-features" in without_metrics, (
        "the metrics-disabled check must drop the default features"
    )
    assert _features(without_metrics) == {
        "pool",
        "test-support",
        "serializer-bincode",
    }, (
        "the metrics-disabled check must enable exactly pool, test-support and "
        f"serializer-bincode; got {_features(without_metrics)!r}"
    )


def test_loom_warnings_target_runs_both_strict_checks() -> None:
    """The blocking gate compiles the Loom library with warnings denied."""
    commands = _commands((REPO_ROOT / "Makefile").read_text())
    assert_loom_warnings_commands(commands)


@pytest.mark.parametrize(
    "rule",
    [f"{TARGET}:", f" {TARGET}:"],
    ids=["column-zero", "leading-space"],
)
def test_loom_warnings_target_requires_one_unambiguous_rule(rule: str) -> None:
    """A duplicated target would let Make run a recipe this check never reads."""
    makefile = (REPO_ROOT / "Makefile").read_text()
    duplicated = f"{makefile}\n{rule}\n\t@true\n"
    with pytest.raises(AssertionError, match="exactly one"):
        _commands(duplicated)


def test_loom_warnings_target_rejects_an_inactive_conditional() -> None:
    """A rule skipped by Make never checks anything, however clean it reads."""
    makefile = (REPO_ROOT / "Makefile").read_text()
    rule = f"{TARGET}: ## Check the Loom library builds with warnings denied\n"
    commands = _commands(makefile)
    mutated = makefile.replace(rule, f"ifeq (0,1)\n{rule}", 1)
    mutated = mutated.replace(f"\t{commands[-1]}\n", f"\t{commands[-1]}\nendif\n", 1)
    with pytest.raises(AssertionError, match="inside a Make conditional"):
        _commands(mutated)


@pytest.mark.parametrize(
    "mutation",
    [
        "echoed",
        "missing-denial",
        "missing-cfg",
        "suffixed-cfg",
        "default-features",
        "metrics-enabled-again",
        "second-features",
        "equals-features",
        "dash-f-features",
        "attached-dash-f",
        "all-features",
        "unquoted-format",
        "wrong-package",
        "shell-operator",
    ],
)
def test_loom_warnings_contract_rejects_an_ineffective_recipe(
    mutation: str,
) -> None:
    """Each way of weakening a check is refused rather than read as passing."""
    makefile = (REPO_ROOT / "Makefile").read_text()
    commands = _commands(makefile)
    first, second = commands
    replacements = {
        "echoed": (first, f"@echo {first}"),
        "missing-denial": (first, first.replace(WARNING_DENIAL, "-Cdebuginfo=0")),
        "missing-cfg": (first, first.replace(LOOM_FLAG, "--cfg=docsrs")),
        "suffixed-cfg": (first, first.replace(LOOM_FLAG, f"{LOOM_FLAG}_disabled")),
        "default-features": (
            second,
            second.replace("--no-default-features ", ""),
        ),
        "metrics-enabled-again": (
            second,
            second.replace(
                "pool,test-support,serializer-bincode",
                "pool,test-support,serializer-bincode,metrics",
            ),
        ),
        "second-features": (second, f"{second} --features metrics"),
        "equals-features": (second, f"{second} --features=metrics"),
        "dash-f-features": (second, f"{second} -F metrics"),
        "attached-dash-f": (second, f"{second} -Fmetrics"),
        "all-features": (second, f"{second} --all-features"),
        "unquoted-format": (first, first.replace("'%s\\037%s'", "%s\\037%s")),
        "wrong-package": (first, first.replace("-p wireframe", "-p wireframe_testing")),
        "shell-operator": (first, f"{first} | tee /dev/null"),
    }
    original, replacement = replacements[mutation]
    mutated = makefile.replace(original, replacement, 1)
    assert mutated != makefile, "the mutation must change the recipe"
    with pytest.raises(AssertionError):
        assert_loom_warnings_commands(_commands(mutated))