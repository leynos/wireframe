"""Compile examples embedded inside the doctest guide's Markdown fences.

Rustdoc skips examples nested in a Markdown fence, so each marked Rust fence
with a doc-comment block becomes a scratch ``mycrate`` library root. Negative
and rewritten-fence fixtures prove the contract catches a broken example.
"""

from __future__ import annotations

from dataclasses import dataclass
import os
from pathlib import Path
import re
import shutil
import subprocess

import pytest

REPOSITORY_ROOT = Path(__file__).resolve().parents[2]
DOCTEST_GUIDE = REPOSITORY_ROOT / "docs" / "rust-doctest-dry-guide.md"
# The nested examples import `mycrate`; keeping the scratch target under the
# repository reuses serde artefacts and avoids `/tmp` build output.
NESTED_TARGET = REPOSITORY_ROOT / "target" / "nested-documentation-examples"

NESTED_MANIFEST = """\
[workspace]

[package]
name = "mycrate"
version = "0.0.0"
edition = "2024"

[lib]
path = "src/lib.rs"
doctest = true

[features]
serializer-serde = ["dep:serde", "dep:serde_json"]

[dependencies]
serde = { version = "1.0.219", features = ["derive"], optional = true }
serde_json = { version = "1.0.141", optional = true }
"""

NESTED_MODULE_DOC = """\
//! Scratch library root for one marked fence of the doctest guide.
//!
//! Rustdoc extracts the doc comments in this file as doctests, so compiling
//! the crate checks the examples the fence embeds.
"""

NESTED_NON_COMPILING_SOURCE = """\
/// A documented item whose example names an item the crate lacks.
///
/// ```
/// use mycrate::Missing;
/// ```
pub fn documented() {}
"""

DOC_EXAMPLE_SOURCE = """\
/// A documented item.
///
/// ```
/// let value = 1;
/// assert_eq!(value, 1);
/// ```
pub fn documented() {}
"""

_MARKER_PREFIX = "<!-- tested-example:"
_DOC_FENCE = re.compile(r"^\s*//[/!]\s*(?:```|~~~)")
_ATTRIBUTE_BLOCK_OPEN = re.compile(r"[{(]")
_RUST_ATTRIBUTES = frozenset(
    {
        "ignore",
        "no_run",
        "should_panic",
        "test_harness",
        "compile_fail",
        "standalone_crate",
    }
)


@dataclass(frozen=True)
class _OpeningFence:
    """The delimiter, length, indentation and info string of an opening fence."""

    marker: str
    length: int
    indent: int
    info: str


def _marker_identifier(line: str) -> str | None:
    """Return the tested-example identifier on ``line``, if it carries one."""
    stripped = line.strip()
    if not (stripped.startswith(_MARKER_PREFIX) and stripped.endswith("-->")):
        return None
    return stripped.removeprefix(_MARKER_PREFIX).removesuffix("-->").strip()


def _opening_fence(line: str) -> _OpeningFence | None:
    """Parse ``line`` as an opening Markdown fence, if it is one."""
    indented = line.lstrip(" ")
    indent = len(line) - len(indented)
    if indent > 3:
        return None
    if not indented:
        return None
    marker = indented[0]
    if marker not in "`~":
        return None
    length = len(indented) - len(indented.lstrip(marker))
    if length < 3:
        return None
    info = indented[length:].strip()
    if marker == "`" and "`" in info:
        return None
    return _OpeningFence(marker, length, indent, info)


def _closes_fence(line: str, opening: _OpeningFence) -> bool:
    """Return whether ``line`` closes the fence opened by ``opening``."""
    indented = line.lstrip(" ")
    if len(line) - len(indented) > 3:
        return False
    length = len(indented) - len(indented.lstrip(opening.marker))
    return length >= opening.length and not indented[length:].strip()


def _fence_content(lines: list[str], indent: int) -> str:
    """Return fence content with the opening fence's indentation removed."""
    if indent == 0:
        return "\n".join(lines)
    stripped = []
    for line in lines:
        leading = len(line) - len(line.lstrip(" "))
        stripped.append(line[min(indent, leading) :])
    return "\n".join(stripped)


def _marked_fences(markdown: str) -> list[tuple[str, str, str]]:
    """Return ``(identifier, info, source)`` for each marked fenced block."""
    lines = markdown.splitlines()
    fences: list[tuple[str, str, str]] = []
    index = 0
    while index < len(lines):
        identifier = _marker_identifier(lines[index])
        fence_index = index + 1 if identifier is not None else index
        opening = _opening_fence(lines[fence_index]) if fence_index < len(lines) else None
        if opening is None:
            index += 1
            continue
        start = fence_index + 1
        close = start
        while close < len(lines) and not _closes_fence(lines[close], opening):
            close += 1
        if identifier is not None:
            source = _fence_content(lines[start:close], opening.indent)
            fences.append((identifier, opening.info, source))
        index = close + 1
    return fences


def _next_attribute_block(info: str) -> tuple[str, str] | None:
    """Split ``info`` before its first brace or parenthesis block."""
    opening = _ATTRIBUTE_BLOCK_OPEN.search(info)
    if opening is None:
        return None
    closing = {"{": "}", "(": ")"}[opening.group()]
    end = info.find(closing, opening.end())
    if end == -1:
        return None
    return info[: opening.start()], info[end + 1 :]


def _strip_attribute_blocks(info: str) -> str:
    """Remove rustdoc brace and parenthesis blocks from fence metadata."""
    parts: list[str] = []
    rest = info
    while (block := _next_attribute_block(rest)) is not None:
        prefix, rest = block
        parts.append(prefix)
    parts.append(rest)
    return "".join(parts)


def _is_rust_info(info: str) -> bool:
    """Return whether ``info`` labels a Rust fence under rustdoc's rules."""
    tokens = [t for t in re.split(r"[, \t]+", _strip_attribute_blocks(info)) if t]
    if "custom" in tokens:
        return False
    if not tokens:
        return True
    if "rust" in tokens:
        return True
    return all(
        token in _RUST_ATTRIBUTES or token.startswith("edition") for token in tokens
    )


def _contains_doc_code_block(source: str) -> bool:
    """Return whether ``source`` carries a code fence in a doc comment."""
    return any(_DOC_FENCE.match(line) for line in source.splitlines())


def _nested_doc_fences(markdown: str) -> list[tuple[str, str]]:
    """Return marked Rust fences that embed documentation examples."""
    return [
        (identifier, source)
        for identifier, info, source in _marked_fences(markdown)
        if _is_rust_info(info) and _contains_doc_code_block(source)
    ]


def _run_library_doctests(
    root: Path, source: str, *, enable_serde: bool
) -> subprocess.CompletedProcess[str]:
    """Run rustdoc examples extracted from ``source`` as crate ``mycrate``."""
    (root / "src").mkdir(parents=True, exist_ok=True)
    (root / "Cargo.toml").write_text(NESTED_MANIFEST, encoding="utf-8")
    # The workspace lock resolves the optional serde crates offline.
    shutil.copyfile(REPOSITORY_ROOT / "Cargo.lock", root / "Cargo.lock")
    (root / "src" / "lib.rs").write_text(
        f"{NESTED_MODULE_DOC}{source}", encoding="utf-8"
    )
    cargo = shutil.which("cargo")
    assert cargo is not None, "the nested doctest contract needs cargo on PATH"
    environment = os.environ.copy()
    environment["CARGO_TERM_COLOR"] = "never"
    # The scratch library's demonstration main is unused, so this contract
    # checks compilation and execution rather than inherited lint denials.
    environment["RUSTFLAGS"] = ""
    environment["RUSTDOCFLAGS"] = ""
    environment.pop("CARGO_ENCODED_RUSTFLAGS", None)
    command = [cargo, "test", "--offline", "--doc", "--target-dir", str(NESTED_TARGET)]
    if enable_serde:
        command.extend(["--features", "serializer-serde"])
    return subprocess.run(
        command,
        cwd=root,
        env=environment,
        capture_output=True,
        text=True,
        check=False,
    )


def _assert_fence_doctests(
    root: Path,
    identifier: str,
    source: str,
    *,
    enable_serde_states: tuple[bool, ...],
) -> None:
    """Assert the fence's nested examples compile and run in each feature state."""
    for enable_serde in enable_serde_states:
        completed = _run_library_doctests(root, source, enable_serde=enable_serde)
        output = completed.stdout + completed.stderr
        feature_state = "enabled" if enable_serde else "disabled"
        assert completed.returncode == 0, (
            f"{identifier} nested examples must compile and pass with "
            f"serializer-serde {feature_state}:\n{output}"
        )
        ran = re.search(
            r"test result: ok\. [1-9]\d* passed; 0 failed; 0 ignored;",
            output,
        )
        assert ran is not None, (
            f"{identifier} should run at least one nested doctest with "
            f"serializer-serde {feature_state}, saw:\n{output}"
        )


def _assert_nested_doc_examples_compile(root: Path, markdown: str) -> None:
    """Assert that every marked Rust fence's embedded doc examples pass."""
    fences = _nested_doc_fences(markdown)
    assert fences, "the doctest guide should embed documentation examples"
    for identifier, source in fences:
        _assert_fence_doctests(
            root,
            identifier,
            source,
            enable_serde_states=("serializer-serde" in source,),
        )


def _fence_bounds(lines: list[str], identifier: str) -> tuple[int, _OpeningFence, int]:
    """Return the opener line index, opening fence and closer line index."""
    opener_index = next(
        index + 1
        for index, line in enumerate(lines)
        if _marker_identifier(line) == identifier
    )
    opening = _opening_fence(lines[opener_index])
    assert opening is not None, f"{identifier} should open a recognised fence"
    close_index = opener_index + 1
    while close_index < len(lines) and not _closes_fence(
        lines[close_index], opening
    ):
        close_index += 1
    assert close_index < len(lines), f"{identifier} should close its fence"
    return opener_index, opening, close_index


def _mutate_fence(
    markdown: str, identifier: str, removed_line: str
) -> str:
    """Switch the named fence to tildes and remove ``removed_line`` inside it."""
    lines = markdown.splitlines()
    opener_index, opening, close_index = _fence_bounds(lines, identifier)
    matches = [
        index
        for index in range(opener_index + 1, close_index)
        if lines[index] == removed_line
    ]
    assert len(matches) == 1, f"{identifier} should contain {removed_line!r} once"
    del lines[matches[0]]
    close_index -= 1
    indent = " " * opening.indent
    closing = lines[close_index]
    closing_indent = closing[: len(closing) - len(closing.lstrip(" "))]
    lines[opener_index] = f"{indent}~~~{opening.info}"
    lines[close_index] = f"{closing_indent}~~~"
    return "\n".join(lines) + ("\n" if markdown.endswith("\n") else "")


def _fence_document(opener: str) -> str:
    """Return a marked fence with ``opener`` embedding one doc example."""
    indented = opener.lstrip(" ")
    marker = indented[0]
    length = len(indented) - len(indented.lstrip(marker))
    return (
        f"<!-- tested-example: case -->\n"
        f"{opener}\n"
        f"{DOC_EXAMPLE_SOURCE}"
        f"{marker * length}\n"
    )


def test_the_guides_nested_doc_examples_compile(tmp_path: Path) -> None:
    """Each marked Rust fence's embedded doc examples compile and execute."""
    _assert_nested_doc_examples_compile(
        tmp_path, DOCTEST_GUIDE.read_text(encoding="utf-8")
    )


def test_the_feature_gated_example_compiles_with_and_without_the_feature(
    tmp_path: Path,
) -> None:
    """The feature-gated example compiles and runs in both feature states."""
    selected = dict(_nested_doc_fences(DOCTEST_GUIDE.read_text(encoding="utf-8")))
    assert "rust-doctest-dry-guide-005" in selected, (
        "the doctest guide should keep the feature-gated example"
    )
    _assert_fence_doctests(
        tmp_path,
        "rust-doctest-dry-guide-005",
        selected["rust-doctest-dry-guide-005"],
        enable_serde_states=(True, False),
    )


def test_a_broken_nested_example_fails_the_library_doctests(
    tmp_path: Path,
) -> None:
    """A nested example naming an absent item fails with a scope error."""
    completed = _run_library_doctests(
        tmp_path, NESTED_NON_COMPILING_SOURCE, enable_serde=False
    )
    output = completed.stdout + completed.stderr
    assert completed.returncode != 0, (
        f"a broken nested example must fail, saw:\n{output}"
    )
    assert "error[E0432]" in output or "unresolved import" in output, (
        f"expected an unresolved import error, saw:\n{output}"
    )


def test_a_rewritten_fence_without_its_nested_import_fails_the_contract(
    tmp_path: Path,
) -> None:
    """A tilde fence missing its nested import must still fail the contract."""
    markdown = DOCTEST_GUIDE.read_text(encoding="utf-8")
    mutated = _mutate_fence(
        markdown,
        "rust-doctest-dry-guide-001",
        "/// # use mycrate::MyConfig;",
    )
    selected = dict(_nested_doc_fences(mutated))
    assert "rust-doctest-dry-guide-001" in selected, (
        "the tilde fence should still be selected"
    )
    with pytest.raises(AssertionError, match="nested examples must compile"):
        _assert_nested_doc_examples_compile(tmp_path, mutated)


@pytest.mark.parametrize(
    ("opener", "is_selected"),
    [
        ("```rust", True),
        ("~~~rust", True),
        ("   ~~~~rust no_run", True),
        ("```rust\tignore", True),
        ("```rust,{.example},ignore", True),
        ("```rust,custom", False),
        ("    ```rust", False),
        ("```text ignore", False),
    ],
)
def test_nested_fence_discovery_follows_markdown_and_rustdoc_rules(
    opener: str, is_selected: bool
) -> None:
    """Marked nested fences are found only when Markdown and rustdoc accept them."""
    selected = _nested_doc_fences(_fence_document(opener))
    assert [identifier for identifier, _ in selected] == (
        ["case"] if is_selected else []
    ), f"{opener!r}: expected selection {is_selected}"
