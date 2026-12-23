"""Pin the ``test-ui`` recipe to the compile-time harnesses it must run.

`make test-ui` is the only place CI runs the trybuild and Loom compile-time
suites, so the recipe itself is part of the contract. Matching the recipe text
is not enough: an `@echo` of a harness, a harness behind an inactive Make
conditional, a second `test-ui` rule that replaces the first, a harness moved
under a later target, or the Loom `--cfg=loom` flag moved onto the root command
all leave the text intact while the harness never runs. The checks here read the
recipe as commands and refuse each of those shapes.

The recipe-reading machinery lives in `makefile_recipe_reader`; the Loom
warning-denied recipe is pinned in `loom_warnings_recipe_test`.
"""

from __future__ import annotations

import pytest

from makefile_recipe_reader import (
    conditional_depth,
    executable_recipe_lines,
    has_make_conditional,
    recipe_for,
)
from runner_placement_reader import REPO_ROOT

ROOT_HARNESS_COMMAND = "$(CARGO) test --test compile_error"
LOOM_HARNESS_COMMAND = (
    'CARGO_ENCODED_RUSTFLAGS="--cfg=loom" $(CARGO) test -p wireframe_testing'
    " --test loom_api_surface --features runtime-benchmarks"
)


def ui_recipe(makefile: str) -> str:
    """Return the body of the single ``test-ui`` recipe in ``makefile``.

    Parameters
    ----------
    makefile
        The whole Makefile text.

    Returns
    -------
    str
        Recipe text from the ``test-ui:`` rule up to the first line that is not
        a recipe line.

    Raises
    ------
    AssertionError
        If the Makefile declares no ``test-ui`` rule, more than one, or a rule
        that sits inside a Make conditional.
    """
    return recipe_for(makefile, "test-ui")


def ui_target_body() -> str:
    """Return the body of the checked-in ``test-ui`` recipe.

    Returns
    -------
    str
        Recipe text from ``test-ui:`` up to the first line that is not a recipe
        line.
    """
    return ui_recipe((REPO_ROOT / "Makefile").read_text())


def assert_ui_target_keeps_harnesses(target: str) -> None:
    """Require the ``test-ui`` recipe to execute both compile-time suites.

    Parameters
    ----------
    target : str
        Recipe text to inspect.

    Raises
    ------
    AssertionError
        If the recipe is conditional, or either harness command is missing
        from its executable lines.
    """
    assert not has_make_conditional(target), (
        "test-ui must not gate its harnesses behind a Make conditional"
    )
    commands = executable_recipe_lines(target)
    assert ROOT_HARNESS_COMMAND in commands, (
        "test-ui must run the root compile-error harness"
    )
    assert LOOM_HARNESS_COMMAND in commands, (
        "test-ui must run the Loom harness with its cfg flag on that command"
    )


def test_ui_target_keeps_both_harnesses() -> None:
    """The non-instrumented gate runs root and Loom compile-time suites."""
    assert_ui_target_keeps_harnesses(ui_target_body())


@pytest.mark.parametrize(
    "makefile",
    [
        pytest.param("all:\n\t@true\n", id="missing"),
        pytest.param(
            "test-ui:\n\t@true\n\ntest-ui:\n\t@echo nothing to run\n",
            id="duplicate",
        ),
        pytest.param(
            "test-ui:\n\t@true\n\ntest-ui :\n\t@echo nothing to run\n",
            id="duplicate-spaced",
        ),
        pytest.param(
            "test-ui:\n\t@true\n\n test-ui:\n\t@echo nothing to run\n",
            id="duplicate-leading-space",
        ),
    ],
)
def test_ui_target_requires_one_unambiguous_rule(makefile: str) -> None:
    """A missing or repeated ``test-ui`` rule is refused, not guessed at."""
    with pytest.raises(AssertionError, match="exactly one"):
        ui_recipe(makefile)


def test_executable_recipe_lines_refuses_backslash_continuations() -> None:
    """A continued narration line cannot become a separate command.

    Make folds the two physical lines into one shell command, so filtering
    only the first would let ``@echo`` hide the check on the next line.
    """
    recipe = "@echo built \\\n    && $(CARGO) test\n"
    with pytest.raises(AssertionError, match="continuation"):
        executable_recipe_lines(recipe)


#: A ``test-ui`` rule whose harnesses sit under a later target, with no blank
#: line in between. Make ends the first recipe at the next target, so those
#: commands never run for ``make test-ui``.
_HARNESSES_UNDER_LATER_TARGET: str = (
    "test-ui:\n"
    "\t@echo announced\n"
    "test-feature-gate:\n"
    f"\t{ROOT_HARNESS_COMMAND}\n"
    f"\t{LOOM_HARNESS_COMMAND}\n"
)


def test_ui_recipe_stops_at_the_next_target() -> None:
    """A harness moved under a later target is not a ``test-ui`` command."""
    body = ui_recipe(_HARNESSES_UNDER_LATER_TARGET)
    assert body == "\t@echo announced\n", (
        "the recipe must end at the next target, not at the next blank line"
    )
    with pytest.raises(AssertionError):
        assert_ui_target_keeps_harnesses(body)


def test_ui_recipe_continues_past_blank_and_comment_lines() -> None:
    """Make ignores blank and comment lines inside a recipe, so the contract must."""
    makefile = (
        "test-ui:\n"
        f"\t{ROOT_HARNESS_COMMAND}\n"
        "\n"
        "# the Loom harness follows the root one\n"
        f"\t{LOOM_HARNESS_COMMAND}\n"
        "test-feature-gate:\n"
        "\t@true\n"
    )
    body = ui_recipe(makefile)
    assert body == f"\t{ROOT_HARNESS_COMMAND}\n\t{LOOM_HARNESS_COMMAND}\n", (
        "blank and comment lines must not end the recipe"
    )
    assert_ui_target_keeps_harnesses(body)


@pytest.mark.parametrize(
    ("original", "replacement"),
    [
        pytest.param(
            ROOT_HARNESS_COMMAND,
            f'@echo "{ROOT_HARNESS_COMMAND}"',
            id="echoed-root",
        ),
        pytest.param(
            LOOM_HARNESS_COMMAND,
            f'@echo "{LOOM_HARNESS_COMMAND}"',
            id="echoed-loom",
        ),
        pytest.param(
            ROOT_HARNESS_COMMAND,
            f"{LOOM_HARNESS_COMMAND.split(' ', 1)[0]} {ROOT_HARNESS_COMMAND}",
            id="loom-flag-moved",
        ),
    ],
)
def test_ui_target_rejects_ineffective_harness_commands(
    original: str, replacement: str
) -> None:
    """An announced or wrongly gated harness does not satisfy the UI contract."""
    target = ui_target_body()
    mutated = target.replace(f"\t{original}", f"\t{replacement}")
    assert mutated != target, "the mutation must change the recipe"
    with pytest.raises(AssertionError):
        assert_ui_target_keeps_harnesses(mutated)


def test_ui_target_rejects_conditional_harnesses() -> None:
    """A harness behind an inactive Make conditional never runs."""
    target = ui_target_body()
    mutated = target.replace(
        f"\t{ROOT_HARNESS_COMMAND}",
        f"\tifeq (0,1)\n\t{ROOT_HARNESS_COMMAND}",
    ).replace(
        f"\t{LOOM_HARNESS_COMMAND}",
        f"\t{LOOM_HARNESS_COMMAND}\n\tendif",
    )
    assert mutated != target, "the mutation must change the recipe"
    with pytest.raises(AssertionError):
        assert_ui_target_keeps_harnesses(mutated)


def test_conditional_depth_counts_only_enclosing_blocks() -> None:
    """A closed block and a tab-indented directive do not enclose the rule."""
    makefile = (
        "ifeq ($(CI),true)\n"
        "endif\n"
        "\tifeq (0,1)\n"
        "test-ui:\n"
        f"\t{ROOT_HARNESS_COMMAND}\n"
    )
    rule = makefile.index("test-ui:")
    assert conditional_depth(makefile, rule) == 0, (
        "a closed block and a recipe-text directive must not count"
    )


def test_conditional_depth_counts_space_indented_directives() -> None:
    """GNU Make accepts leading spaces before a conditional directive."""
    makefile = (
        " ifeq (0,1)\n"
        " test-ui:\n"
        f"\t{ROOT_HARNESS_COMMAND}\n"
        " endif\n"
    )
    rule = makefile.index("test-ui:")
    assert conditional_depth(makefile, rule) == 1, (
        "a space-indented conditional must enclose the rule"
    )


def test_ui_recipe_rejects_a_rule_inside_a_conditional() -> None:
    """A rule wrapped in an inactive conditional is refused, however clean its body."""
    makefile = (
        "ifeq (0,1)\n"
        "test-ui:\n"
        f"\t{ROOT_HARNESS_COMMAND}\n"
        f"\t{LOOM_HARNESS_COMMAND}\n"
        "endif\n"
    )
    with pytest.raises(AssertionError, match="inside a Make conditional"):
        ui_recipe(makefile)


def test_ui_target_rejects_an_inactive_conditional_around_the_rule() -> None:
    """The checked-in Makefile is refused once its rule is made conditional."""
    makefile = (REPO_ROOT / "Makefile").read_text()
    mutated = makefile.replace(
        "test-ui: ## Run trybuild compile-time API tests\n",
        "ifeq (0,1)\ntest-ui: ## Run trybuild compile-time API tests\n",
    ).replace(
        f"\t{LOOM_HARNESS_COMMAND}\n\n",
        f"\t{LOOM_HARNESS_COMMAND}\nendif\n\n",
    )
    assert mutated != makefile, "the mutation must wrap the rule"
    with pytest.raises(AssertionError, match="inside a Make conditional"):
        ui_recipe(mutated)