"""Evaluate the small subset of GitHub Actions expressions the CI lanes use.

The runner and cache contracts need to know what a workflow *does* for a
given event, not merely what its text says. Comparing an expression's text
pins its spelling; evaluating it against a representative context pins its
effect, which is what "pull requests are routed exactly as before" means.

The grammar is deliberately narrow: context paths such as
``github.event.pull_request.head.repo.fork``, single-quoted string literals,
``true``, ``false`` and ``null``, the comparisons ``==`` and ``!=``, the
logical ``!``, ``&&`` and ``||``, and parentheses. Anything else is refused
with ``ExpressionError`` rather than guessed at, so a lane that adopts a
function call or an index expression fails here loudly instead of being
evaluated wrongly.

Two of GitHub's semantics are reproduced because the lanes depend on them.
``&&`` and ``||`` return an operand rather than a boolean, which is how
``cond && 'a' || 'b'`` selects a runner label; and string equality ignores
case. A missing context path evaluates to ``null``, as a ``push`` event's
``github.event.pull_request`` does.
"""

from __future__ import annotations

import re
import typing as typ

#: The tokens this subset admits, tried in order at each position.
_TOKEN: typ.Final = re.compile(
    r"\s*(?:"
    r"(?P<string>'(?:[^']|'')*')"
    r"|(?P<operator>==|!=|&&|\|\||!|\(|\))"
    r"|(?P<path>[A-Za-z_][A-Za-z0-9_-]*(?:\.[A-Za-z_][A-Za-z0-9_-]*)*)"
    r")"
)
_WRAPPED: typ.Final = re.compile(r"^\$\{\{(?P<body>.*)\}\}$", re.DOTALL)
_LITERALS: typ.Final = {"true": True, "false": False, "null": None}

Context = typ.Mapping[str, object]


class ExpressionError(ValueError):
    """An expression outside the subset this module evaluates."""


def _tokens(source: str) -> list[tuple[str, str]]:
    """Split an expression body into ``(kind, text)`` tokens."""
    tokens: list[tuple[str, str]] = []
    position = 0
    while source[position:].strip():
        match = _TOKEN.match(source, position)
        if match is None or match.lastgroup is None:
            message = f"unsupported expression syntax at {source[position:]!r}"
            raise ExpressionError(message)
        tokens.append((match.lastgroup, match.group(match.lastgroup)))
        position = match.end()
    return tokens


def _truthy(value: object) -> bool:
    """Apply GitHub's coercion: null, false, 0 and the empty string are false."""
    return value not in (None, False, 0, "")


def _equal(left: object, right: object) -> bool:
    """Compare as GitHub does, ignoring case when both sides are strings."""
    if isinstance(left, str) and isinstance(right, str):
        return left.casefold() == right.casefold()
    return left == right


class _Parser:
    """Recursive descent over one tokenized expression, evaluating as it goes."""

    def __init__(self, tokens: list[tuple[str, str]], context: Context) -> None:
        """Hold the tokens to consume and the context paths resolve against."""
        self._tokens = tokens
        self._index = 0
        self._context = context

    def parse(self) -> object:
        """Evaluate the whole expression, refusing trailing tokens."""
        value = self._disjunction()
        if self._index != len(self._tokens):
            message = f"unexpected token {self._tokens[self._index][1]!r}"
            raise ExpressionError(message)
        return value

    def _accept(self, operator: str) -> bool:
        """Consume ``operator`` if it is the next token."""
        if self._index < len(self._tokens) and self._tokens[self._index] == (
            "operator",
            operator,
        ):
            self._index += 1
            return True
        return False

    def _disjunction(self) -> object:
        """Evaluate ``a || b``, which yields the first truthy operand."""
        value = self._conjunction()
        while self._accept("||"):
            right = self._conjunction()
            value = value if _truthy(value) else right
        return value

    def _conjunction(self) -> object:
        """Evaluate ``a && b``, which yields the first falsy operand."""
        value = self._comparison()
        while self._accept("&&"):
            right = self._comparison()
            value = right if _truthy(value) else value
        return value

    def _comparison(self) -> object:
        """Evaluate one optional ``==`` or ``!=`` between unary operands."""
        left = self._unary()
        if self._accept("=="):
            return _equal(left, self._unary())
        if self._accept("!="):
            return not _equal(left, self._unary())
        return left

    def _unary(self) -> object:
        """Evaluate a negation or a primary operand."""
        if self._accept("!"):
            return not _truthy(self._unary())
        return self._primary()

    def _primary(self) -> object:
        """Evaluate a literal, a context path or a parenthesized expression."""
        if self._accept("("):
            return self._parenthesized()
        kind, text = self._next_token()
        return self._operand(kind, text)

    def _parenthesized(self) -> object:
        """Evaluate the expression inside an already-opened parenthesis."""
        value = self._disjunction()
        if not self._accept(")"):
            message = "unbalanced parenthesis"
            raise ExpressionError(message)
        return value

    def _next_token(self) -> tuple[str, str]:
        """Consume and return the next token, which must exist."""
        if self._index >= len(self._tokens):
            message = "expression ends where an operand was expected"
            raise ExpressionError(message)
        token = self._tokens[self._index]
        self._index += 1
        return token

    def _operand(self, kind: str, text: str) -> object:
        """Return the value of a string or path token, refusing any other."""
        if kind == "string":
            return text[1:-1].replace("''", "'")
        if kind == "path":
            return _LITERALS[text] if text in _LITERALS else self._context.get(text)
        message = f"operator {text!r} where an operand was expected"
        raise ExpressionError(message)


def evaluate(expression: str, context: Context) -> object:
    """Evaluate one ``${{ ... }}`` expression against a flat context.

    Parameters
    ----------
    expression
        The whole expression, including its ``${{`` and ``}}`` delimiters.
    context
        Values keyed by their full dotted path. A path that is absent
        evaluates to ``None``, GitHub's ``null``.

    Returns
    -------
    object
        The value GitHub would compute: a string, a boolean or ``None``.

    Raises
    ------
    ExpressionError
        When the text is not one wrapped expression, or uses syntax outside
        this module's subset.

    Examples
    --------
    >>> evaluate("${{ github.event_name == 'push' && 'a' || 'b' }}",
    ...          {"github.event_name": "push"})
    'a'
    >>> evaluate("${{ github.event_name != 'push' }}", {})
    True
    """
    match = _WRAPPED.match(expression.strip())
    if match is None:
        message = f"not a single wrapped expression: {expression!r}"
        raise ExpressionError(message)
    return _Parser(_tokens(match["body"]), context).parse()


def render(value: object, context: Context) -> str:
    """Return the string a workflow field resolves to for ``context``.

    A field that is wholly one expression is evaluated, and a boolean result
    is rendered as GitHub renders it into an action input, ``true`` or
    ``false``. Any other value is taken literally.

    Parameters
    ----------
    value
        The parsed field, such as one ``with:`` input or a ``runs-on`` value.
    context
        Values keyed by their full dotted path.

    Returns
    -------
    str
        The resolved text.

    Examples
    --------
    >>> render("${{ github.event_name != 'push' }}", {"github.event_name": "push"})
    'false'
    >>> render("ubicloud-standard-2", {})
    'ubicloud-standard-2'
    """
    if isinstance(value, bool):
        return "true" if value else "false"
    text = str(value)
    if not _WRAPPED.match(text.strip()):
        return text
    result = evaluate(text, context)
    if isinstance(result, bool):
        return "true" if result else "false"
    return "" if result is None else str(result)
