"""Drive ``ci_expressions`` both ways, so its verdicts discriminate.

The cache warm-up contract trusts this evaluator to say where an event is
routed. An evaluator that returned the default arm for everything would pass
every pull-request row there, so these cases pin GitHub's operand-returning
``&&`` and ``||``, its case-insensitive string equality, ``null`` for a
missing path, and the refusal of syntax outside the subset.

Run via ``make test-workflow-contracts``.
"""

from __future__ import annotations

import pytest
from ci_expressions import ExpressionError, evaluate, render

ROUTE = (
    "${{ (github.event_name == 'push' || github.event.pull_request.head.repo.fork) "
    "&& 'hosted' || 'paid' }}"
)


@pytest.mark.parametrize(
    ("context", "expected"),
    [
        ({"github.event_name": "push"}, "hosted"),
        ({"github.event_name": "PUSH"}, "hosted"),
        ({"github.event_name": "pull_request"}, "paid"),
        (
            {
                "github.event_name": "pull_request",
                "github.event.pull_request.head.repo.fork": True,
            },
            "hosted",
        ),
    ],
    ids=["push", "case-insensitive", "pull-request", "fork"],
)
def test_the_selector_idiom_picks_the_reviewed_arm(
    context: dict[str, object], expected: str
) -> None:
    """``cond && 'a' || 'b'`` yields an operand, not a boolean."""
    assert evaluate(ROUTE, context) == expected


def test_a_missing_path_is_null() -> None:
    """A push carries no pull request, so its fields read as ``null``."""
    assert evaluate("${{ github.event.pull_request.user.login }}", {}) is None


@pytest.mark.parametrize(
    ("value", "context", "expected"),
    [
        ("${{ github.event_name != 'push' }}", {"github.event_name": "push"}, "false"),
        ("${{ !(github.event_name == 'push') }}", {"github.event_name": "x"}, "true"),
        (True, {}, "true"),
        ("ubicloud-standard-2", {}, "ubicloud-standard-2"),
    ],
    ids=["comparison", "negation", "yaml-boolean", "literal"],
)
def test_render_matches_what_an_action_input_receives(
    value: object, context: dict[str, object], expected: str
) -> None:
    """Booleans render as ``true`` or ``false``; literals pass through."""
    assert render(value, context) == expected


@pytest.mark.parametrize(
    "expression",
    [
        "${{ contains(github.ref, 'main') }}",
        "${{ github.event_name == }}",
        "${{ (github.event_name == 'push' }}",
        "github.event_name == 'push'",
    ],
    ids=["function-call", "missing-operand", "unbalanced", "unwrapped"],
)
def test_syntax_outside_the_subset_is_refused(expression: str) -> None:
    """Refuse rather than guess, so a new construct fails loudly."""
    with pytest.raises(ExpressionError):
        evaluate(expression, {})
