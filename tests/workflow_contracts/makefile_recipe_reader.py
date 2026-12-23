"""Read a Makefile recipe as the commands Make would run.

A recipe is not its text. GNU Make ignores blank and comment lines inside a
recipe, ends it at the first line that is neither, replaces an earlier rule
with a later one, and skips a rule inside an inactive conditional. A contract
that searched the Makefile for a command's name would accept all of those
shapes while the command never runs, so the reading here works on the parsed
rule: the recipe body, then the executable lines within it.

The two contract modules that use this reader want different assertions from
the same commands, so the reading is kept here and the opinions stay in
``makefile_recipe_test``.
"""

from __future__ import annotations

import re

#: Make directives that can make a recipe line conditional. A command behind
#: one of these may never run, so a recipe carrying one is refused outright.
_MAKE_CONDITIONAL: re.Pattern[str] = re.compile(
    r"^(?:ifeq|ifneq|ifdef|ifndef|else|endif)\b"
)

#: The directives that open and close a conditional block. A whole rule written
#: inside one is not conditional *in its recipe*: the recipe reads clean while
#: Make skips the rule entirely, so the enclosing block is checked separately.
_CONDITIONAL_OPEN: re.Pattern[str] = re.compile(r"^(?:ifeq|ifneq|ifdef|ifndef)\b")
_CONDITIONAL_CLOSE: re.Pattern[str] = re.compile(r"^endif\b")


def conditional_depth(makefile: str, limit: int) -> int:
    """Return how many Make conditionals enclose the line at ``limit``.

    GNU Make accepts leading spaces before a conditional directive, so they are
    removed before matching; only a tab makes the line recipe text, which Make
    hands to the shell rather than reading as a directive.

    Parameters
    ----------
    makefile
        The whole Makefile text.
    limit
        Character index in ``makefile`` to stop reading at.

    Returns
    -------
    int
        The nesting depth of the enclosing conditional blocks.
    """
    depth = 0
    for line in makefile[:limit].splitlines():
        if line.startswith("\t"):
            continue
        directive = line.lstrip(" ")
        if _CONDITIONAL_OPEN.match(directive):
            depth += 1
        elif _CONDITIONAL_CLOSE.match(directive):
            depth -= 1
    return depth


def recipe_body(remainder: str) -> str:
    """Return the tab-indented recipe lines at the start of ``remainder``.

    ``remainder`` begins part-way through the target line, so its first line is
    dropped. GNU Make ignores blank lines and comment lines inside a recipe, so
    those do not end it; the recipe ends at the first line that is neither blank,
    a comment, nor tab-indented. That line may be another target with no blank
    line in between, whose commands are not part of this recipe.

    Parameters
    ----------
    remainder
        Makefile text from the end of the target matcher onwards.

    Returns
    -------
    str
        The recipe lines, each keeping its leading tab and newline.
    """
    lines = remainder.splitlines(keepends=True)[1:]
    body: list[str] = []
    for line in lines:
        if line.startswith("\t"):
            body.append(line)
        elif line.strip() and not line.lstrip().startswith("#"):
            break
    return "".join(body)


def recipe_for(makefile: str, target: str) -> str:
    """Return the body of the single ``target`` recipe in ``makefile``.

    Parameters
    ----------
    makefile
        The whole Makefile text.
    target
        The target name, without its trailing colon.

    Returns
    -------
    str
        Recipe text from the target's rule up to the first line that is not a
        recipe line.

    Raises
    ------
    AssertionError
        If the Makefile declares no rule for ``target``, more than one, or a
        rule that sits inside a Make conditional. GNU Make replaces an earlier
        recipe with a later one, so reading the first rule would check a recipe
        the build does not run; a rule inside an inactive conditional never
        runs at all, however clean its recipe reads.
    """
    rule = re.compile(rf"^[ ]*{re.escape(target)}[ \t]*:", re.MULTILINE)
    rules = list(rule.finditer(makefile))
    assert len(rules) == 1, (
        f"the Makefile must declare exactly one {target} rule, found {len(rules)}"
    )
    assert conditional_depth(makefile, rules[0].start()) == 0, (
        f"the {target} rule must not sit inside a Make conditional"
    )
    return recipe_body(makefile[rules[0].end() :])


def executable_recipe_lines(recipe: str) -> list[str]:
    """Return the commands a Makefile recipe actually runs.

    Comments and ``echo`` lines document or narrate a command. Counting them
    would let an edit replace a command with an announcement of one and still
    satisfy the contract. The silent ``@`` is removed before the narration
    check, so ``@echo`` and ``@# note`` are both refused.

    Backslash continuations are refused rather than joined: Make folds the
    continuation into one shell command, so a narration line ending in ``\\``
    would otherwise hide the command on the following physical line.

    Parameters
    ----------
    recipe
        Recipe text, with one command per line.

    Returns
    -------
    list[str]
        Executable commands, with the leading ``@`` removed.
    """
    commands: list[str] = []
    for line in recipe.splitlines():
        stripped = line.strip()
        assert not stripped.endswith("\\"), (
            "recipe continuations are not supported by this contract; "
            f"join the command onto one line: {line!r}"
        )
        command = stripped.removeprefix("@")
        if not command or command.startswith(("#", "echo")):
            continue
        commands.append(command)
    return commands


def has_make_conditional(recipe: str) -> bool:
    """Return whether a recipe contains a Make conditional directive.

    Parameters
    ----------
    recipe
        Recipe text, with one line per recipe line.

    Returns
    -------
    bool
        ``True`` when any line is a Make conditional directive.
    """
    return any(
        _MAKE_CONDITIONAL.match(line.strip()) for line in recipe.splitlines()
    )