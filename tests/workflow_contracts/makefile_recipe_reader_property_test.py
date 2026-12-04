"""Property checks for the Makefile recipe reader's text invariants.

The named tests pin the shapes the repository uses. These cases generate
arbitrary mixes of conditional directives, recipe lines, comments, narration
and terminators, then assert the reader's structural invariants over every
generated document. A reader that only special-cases the reviewed inputs fails
here.

Generated conditional documents are balanced by construction and record the
depth expected at each line start, so the depth assertions compare against an
independent count rather than re-running the reader.

Run via ``make test-workflow-contracts``.
"""

from __future__ import annotations

import dataclasses

from hypothesis import HealthCheck, given, settings
from hypothesis import strategies as st

from makefile_recipe_reader import (
    conditional_depth,
    executable_recipe_lines,
    recipe_body,
)

PROPERTY_SETTINGS = settings(
    max_examples=50, deadline=None, suppress_health_check=[HealthCheck.too_slow]
)


@dataclasses.dataclass(frozen=True)
class _DirectiveDocument:
    """A generated Makefile and the depth expected at each line start."""

    text: str
    depths: list[int]


_OPENERS = ("ifeq ($(X),1)", "ifdef X", "ifndef Y")
_PLAIN_LINES = ("# comment", "", "\t$(CARGO) check", "VAR := 1")


def _draw_indent(draw: st.DrawFn) -> str:
    """Draw zero to two leading spaces, which GNU Make accepts before a directive."""
    return " " * draw(st.integers(0, 2))


def _open_line(draw: st.DrawFn) -> str:
    """Draw an opening conditional directive with optional leading spaces."""
    return f"{_draw_indent(draw)}{draw(st.sampled_from(_OPENERS))}"


def _close_line(draw: st.DrawFn) -> str:
    """Draw a closing ``endif`` with optional leading spaces."""
    return f"{_draw_indent(draw)}endif"


def _plain_line(draw: st.DrawFn) -> str:
    """Draw a comment, blank, recipe or plain assignment line."""
    return draw(st.sampled_from(_PLAIN_LINES))


def _close_event(draw: st.DrawFn, lines: list[str], depth: int) -> tuple[int, bool]:
    """Apply a close event, dropping it when no block is open."""
    if depth == 0:
        return depth, False
    lines.append(_close_line(draw))
    return depth - 1, True


def _apply_event(
    draw: st.DrawFn, event: str, lines: list[str], depth: int
) -> tuple[int, bool]:
    """Apply one drawn event, reporting the new depth and whether a line landed."""
    if event == "open":
        lines.append(_open_line(draw))
        return depth + 1, True
    if event == "close":
        return _close_event(draw, lines, depth)
    lines.append(_plain_line(draw))
    return depth, True


@st.composite
def _directive_documents(draw: st.DrawFn) -> _DirectiveDocument:
    """Draw balanced conditional blocks mixed with plain and recipe lines.

    Every opening directive uses zero to two leading spaces, which GNU Make
    accepts. A close that would take the depth negative is dropped, and the
    document is closed out, so ``depths`` is non-negative throughout.
    """
    events = draw(st.lists(st.sampled_from(["open", "close", "plain"]), max_size=10))
    lines: list[str] = []
    depths: list[int] = [0]
    depth = 0
    for event in events:
        depth, appended = _apply_event(draw, event, lines, depth)
        if appended:
            depths.append(depth)
    while depth > 0:
        lines.append("endif")
        depth -= 1
        depths.append(depth)
    text = "\n".join(lines)
    return _DirectiveDocument(text=f"{text}\n" if lines else "", depths=depths)


def _line_starts(text: str) -> list[int]:
    """Return the character index at which each line of ``text`` starts."""
    starts = [0]
    for index, character in enumerate(text):
        if character == "\n" and index + 1 < len(text):
            starts.append(index + 1)
    return starts


@PROPERTY_SETTINGS
@given(document=_directive_documents())
def test_conditional_depth_matches_enclosing_blocks(
    document: _DirectiveDocument,
) -> None:
    """Every generated prefix has the depth its construction recorded."""
    for index, start in enumerate(_line_starts(document.text)):
        actual = conditional_depth(document.text, start)
        assert actual == document.depths[index], (
            f"depth at line {index} should be {document.depths[index]}, got {actual}"
        )
        assert actual >= 0, f"depth at line {index} must be non-negative"
    final = conditional_depth(document.text, len(document.text))
    assert final == document.depths[-1], (
        f"depth at end should be {document.depths[-1]}, got {final}"
    )
    assert final >= 0, "a closed document must not end at a negative depth"


_RECIPE_LINE = st.sampled_from(
    ["\t@echo built", "\t$(CARGO) test", "\t# shell comment", "\t"]
)
_SKIPPED_LINE = st.sampled_from(["", "   ", "# note"])
_TERMINATOR = st.sampled_from(["next-target:", "VAR := 1"])


@st.composite
def _recipe_bodies(draw: st.DrawFn) -> tuple[str, str]:
    """Draw a remainder after a target line and the body it should yield."""
    lines = draw(
        st.lists(
            st.one_of(_RECIPE_LINE, _SKIPPED_LINE, _TERMINATOR), max_size=8
        )
    )
    kept: list[str] = []
    ended = False
    for line in lines:
        if ended:
            continue
        if line.startswith("\t"):
            kept.append(line)
        elif line.strip() and not line.strip().startswith("#"):
            ended = True
    remainder = "target:\n" + "".join(f"{line}\n" for line in lines)
    expected = "".join(f"{line}\n" for line in kept)
    return remainder, expected


@PROPERTY_SETTINGS
@given(pair=_recipe_bodies())
def test_recipe_body_keeps_only_the_leading_tab_lines(
    pair: tuple[str, str],
) -> None:
    """The body keeps tab lines before the first terminator and drops the rest."""
    remainder, expected = pair
    assert recipe_body(remainder) == expected


_AT = st.sampled_from(["", "@"])
_BODY = st.sampled_from(
    ["echo announced", "# note", "cargo check", "$(CARGO) test", "", "  "]
)


@st.composite
def _recipe_line(draw: st.DrawFn) -> str:
    """Draw one recipe line with optional whitespace, ``@`` and narration."""
    lead = draw(st.sampled_from(["", " ", "\t", "  "]))
    trail = draw(st.sampled_from(["", " ", "\t"]))
    return f"{lead}{draw(_AT)}{draw(_BODY)}{trail}"


def _expected_commands(lines: list[str]) -> list[str]:
    """Return the commands the filter is specified to keep, in order."""
    commands: list[str] = []
    for line in lines:
        command = line.strip().removeprefix("@")
        if not command or command.startswith(("#", "echo")):
            continue
        commands.append(command)
    return commands


@PROPERTY_SETTINGS
@given(lines=st.lists(_recipe_line(), max_size=10))
def test_executable_recipe_lines_filters_narration(lines: list[str]) -> None:
    """Filtered output never carries comments, echoes, blanks or a leading ``@``."""
    recipe = "".join(f"{line}\n" for line in lines)
    commands = executable_recipe_lines(recipe)
    assert commands == _expected_commands(lines)
    for command in commands:
        assert command, "an empty command is not executable"
        assert not command.startswith("@"), f"{command!r} kept a leading @"
        assert not command.startswith("#"), f"{command!r} kept a comment"
        assert not command.startswith("echo"), f"{command!r} kept narration"
    assert executable_recipe_lines("\n".join(commands)) == commands, (
        "filtering an already filtered recipe must be a fixed point"
    )
