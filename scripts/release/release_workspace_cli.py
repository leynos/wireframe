"""Record, check, survey, and verify a workspace release candidate.

- ``record`` describes the packaged archives, and retains them beside the record.
- ``check`` requires archives to match a record, before anything is published.
- ``survey`` asks crates.io about every crate and writes the workflow decision.
- ``verify`` downloads the published archives and compares their digests.
- ``digests`` writes the candidate's digests for lading.
- ``check-rehearsal`` requires an acceptable lading outcome for each crate.

No command takes a credential: lading publishes, in a step of its own.
Behavioural coverage lives in
``scripts/release/tests/test_release_workspace_cli.py``.
"""

import argparse
import collections.abc as cabc
import dataclasses
import http.client
import pathlib
import sys
import tempfile
import time

import crates_io_registry_http
import crates_io_transport_cli
import crates_io_transport_http
import rehearsal_report
import release_crates_io_adapter
import release_reconcile_crates
import release_registry_response
import verify_crates_io_bytes
import workspace_candidate
from release_reconcile_crates import RegistryState
from workspace_candidate import Candidate, CandidateError, CrateArchive, Expectation

EXIT_OK = 0
EXIT_REFUSED = 1

PUBLISH = "publish"
SKIP = "skip"


class SurveyError(RuntimeError):
    """Report a registry state that does not permit the release."""


@dataclasses.dataclass(frozen=True, slots=True)
class Registry:
    """Carry the network, delay, and clock boundaries the commands use.

    ``monotonic_clock_ns`` times each download against its budget, so a test
    can drive verification without reading the real clock.
    """

    opener: cabc.Callable[..., crates_io_registry_http.HttpResponse]
    sleeper: cabc.Callable[[float], None]
    monotonic_clock_ns: cabc.Callable[[], int]


def _live_registry() -> Registry:
    """Return the allowlisted opener, a real delay, and the monotonic clock."""
    return Registry(
        crates_io_registry_http.default_opener, time.sleep, time.monotonic_ns
    )


@dataclasses.dataclass(frozen=True, slots=True)
class CrateState:
    """Carry what crates.io holds for one crate, and why when it is unknown.

    ``reason`` is empty unless the registry could not be read; the command
    boundary reports it, so observation itself writes nothing.
    """

    state: RegistryState
    reason: str = ""


def observe_state(crate: CrateArchive, registry: Registry) -> CrateState:
    """Classify what crates.io holds for one crate.

    An unreachable registry and an unreadable answer are both indeterminate,
    never absent, so neither can be mistaken for permission to publish. The
    returned reason says which it was.
    """
    try:
        status, body = crates_io_transport_http.probe_response(
            registry.opener, crate.name, crate.version
        )
    except (OSError, http.client.HTTPException) as error:
        reason = f"the registry probe failed: {error}"
        return CrateState(RegistryState.INDETERMINATE, reason)
    try:
        observation = release_registry_response.observe_registry_response(
            status, body.decode("utf-8")
        )
    except (UnicodeError, release_registry_response.RegistryResponseError) as error:
        reason = f"unreadable registry answer: {error}"
        return CrateState(RegistryState.INDETERMINATE, reason)
    return CrateState(
        release_reconcile_crates.classify_registry_state(
            observation, version=crate.version, intended_sha256=crate.sha256
        )
    )


def plan_publication(states: cabc.Mapping[str, RegistryState]) -> str:
    """Return whether a workspace still has a crate to publish.

    Parameters
    ----------
    states
        Registry state of every crate, by name.

    Returns
    -------
    str
        ``publish`` when any crate is absent, so an interrupted release
        resumes, or ``skip`` when every crate is already published.

    Raises
    ------
    SurveyError
        If any crate conflicts, is yanked, or could not be observed.

    Examples
    --------
    >>> plan_publication({"a": RegistryState.IDENTICAL, "b": RegistryState.ABSENT})
    'publish'
    >>> plan_publication({"a": RegistryState.IDENTICAL})
    'skip'
    """
    refused = {
        name: state.value
        for name, state in states.items()
        if release_reconcile_crates.plan_crates_action(state) == "fail"
    }
    if refused:
        message = f"the registry does not permit this release: {refused}"
        raise SurveyError(message)
    return PUBLISH if RegistryState.ABSENT in states.values() else SKIP


def plan_rehearsal(states: cabc.Mapping[str, RegistryState]) -> str:
    """Return whether a release of this workspace can be rehearsed.

    A pull request usually carries the last published version with newer
    content, which is a conflict a release would refuse. There is no release to
    rehearse then. A known conflict or yanked version returns ``skip``.

    Raises
    ------
    SurveyError
        If the state of any crate could not be determined.

    Examples
    --------
    >>> plan_rehearsal({"a": RegistryState.CONFLICT, "b": RegistryState.CONFLICT})
    'skip'
    >>> plan_rehearsal({"a": RegistryState.ABSENT, "b": RegistryState.ABSENT})
    'publish'
    """
    observed = set(states.values())
    known_refusals = {RegistryState.CONFLICT, RegistryState.YANKED}
    if known_refusals & observed and RegistryState.INDETERMINATE not in observed:
        return SKIP
    return plan_publication(states)


def survey(candidate: Candidate, registry: Registry) -> dict[str, CrateState]:
    """Observe what crates.io holds for every crate in the candidate.

    Returns
    -------
    dict[str, CrateState]
        Each crate's state, and the reason for any that could not be read.
    """
    return {crate.name: observe_state(crate, registry) for crate in candidate.crates}


def verify_published(
    candidate: Candidate, registry: Registry, scratch: pathlib.Path
) -> cabc.Iterator[CrateArchive]:
    """Download each crate into scratch and verify its recorded digest.

    Yields
    ------
    CrateArchive
        Each verified crate, in candidate order.

    Raises
    ------
    verify_crates_io_bytes.VerificationError
        If a download fails or records no status, or an archive is absent,
        unavailable, or different.
    """
    for crate in candidate.crates:
        observation = _observe_download(crate, registry, scratch)
        verify_crates_io_bytes.verify_observation(
            observation=observation,
            crate=crate.name,
            version=crate.version,
            expected_sha256=crate.sha256,
        )
        yield crate

def _observe_download(
    crate: CrateArchive, registry: Registry, scratch: pathlib.Path
) -> verify_crates_io_bytes.DownloadObservation:
    """Download one archive into ``scratch`` and observe what arrived.

    Raises
    ------
    verify_crates_io_bytes.VerificationError
        If the download command fails, or leaves a status that is not a number.
    """
    archive = scratch / crate.filename
    status_path = scratch / f"{crate.filename}.status"
    result = crates_io_transport_cli.download(
        crates_io_transport_cli.DownloadRequest(
            crate=crate.name,
            version=crate.version,
            archive_path=archive,
            status_path=status_path,
            opener=registry.opener,
            sleeper=registry.sleeper,
            monotonic_clock_ns=registry.monotonic_clock_ns,
        )
    )
    if result != crates_io_transport_cli.EXIT_OK:
        message = f"{crate.filename}: the download failed with exit code {result}"
        raise verify_crates_io_bytes.VerificationError(message)
    try:
        status = int(status_path.read_text(encoding="ascii"))
    except ValueError as error:
        message = f"{crate.filename}: the download recorded no HTTP status"
        raise verify_crates_io_bytes.VerificationError(message) from error
    return release_crates_io_adapter.observe_download_file(status, archive)


def build_parser() -> argparse.ArgumentParser:
    """Build the parser for the workspace release commands."""
    parser = argparse.ArgumentParser(prog="release_workspace_cli")
    commands = parser.add_subparsers(dest="command", required=True)
    for name, summary in (
        ("record", "describe the packaged archives"),
        ("check", "require archives to match a record"),
        ("survey", "check crates.io and write the decision to --github-output"),
        ("verify", "compare the published archives with a record"),
        ("digests", "write a record's digests for lading's --expect-digests"),
        ("check-rehearsal", "check lading's archive summary against the candidate"),
    ):
        command = commands.add_parser(name, help=summary)
        command.add_argument("--candidate", required=True, type=pathlib.Path)
        if name in {"record", "check"}:
            command.add_argument(
                "--package-directory", required=True, type=pathlib.Path
            )
            command.add_argument("--commit", required=True)
            command.add_argument("--tag", default="")
        if name == "record":
            command.add_argument(
                "--workspace-root", default=pathlib.Path(), type=pathlib.Path
            )
        if name == "survey":
            command.add_argument("--github-output", required=True, type=pathlib.Path)
        if name == "digests":
            command.add_argument("--output", required=True, type=pathlib.Path)
        if name == "check-rehearsal":
            command.add_argument("--report", required=True, type=pathlib.Path)
    return parser


def _run(arguments: argparse.Namespace, registry: Registry) -> None:
    """Run one parsed command."""
    if arguments.command == "record":
        candidate = workspace_candidate.record_candidate(
            arguments.workspace_root,
            arguments.package_directory,
            Expectation(arguments.commit, arguments.tag),
        )
        workspace_candidate.retain_archives(
            candidate, arguments.package_directory, arguments.candidate.parent
        )
        workspace_candidate.write_candidate(candidate, arguments.candidate)
        return
    candidate = workspace_candidate.read_candidate(arguments.candidate)
    if arguments.command == "check":
        workspace_candidate.check_candidate(
            candidate,
            arguments.package_directory,
            Expectation(arguments.commit, arguments.tag),
        )
    elif arguments.command == "digests":
        text = workspace_candidate.expected_digests(candidate)
        arguments.output.write_text(text, encoding="utf-8")
    elif arguments.command == "check-rehearsal":
        report = arguments.report.read_text(encoding="utf-8")
        rehearsal_report.check_rehearsal_report(candidate, report)
    elif arguments.command == "survey":
        _run_survey(candidate, registry, arguments.github_output)
    else:
        with tempfile.TemporaryDirectory() as scratch:
            for crate in verify_published(candidate, registry, pathlib.Path(scratch)):
                print(f"{crate.filename}: published bytes match {crate.sha256}")


def _report_registry_failures(observed: cabc.Mapping[str, CrateState]) -> None:
    """Explain crates whose registry state could not be determined."""
    for name, crate_state in observed.items():
        if crate_state.reason:
            print(f"{name}: {crate_state.reason}", file=sys.stderr)


def _write_action_output(path: pathlib.Path, *, action: str, version: str) -> None:
    """Append the release decision to GitHub Actions' output file."""
    with path.open("a", encoding="utf-8") as output:
        output.write(f"action={action}\nversion={version}\n")


def _run_survey(
    candidate: Candidate, registry: Registry, github_output: pathlib.Path
) -> None:
    """Survey crates.io, report why any crate was unreadable, and plan the run.

    Raises
    ------
    SurveyError
        If observation fails or the registry refuses a tagged release.
    """
    observed = survey(candidate, registry)
    _report_registry_failures(observed)
    states = {name: crate_state.state for name, crate_state in observed.items()}
    plan = plan_publication if candidate.tag else plan_rehearsal
    action = plan(states)
    logged = {name: state.value for name, state in states.items()}
    print(f"registry states: {logged}; action: {action}")
    _write_action_output(github_output, action=action, version=candidate.version)


def main(argv: list[str] | None = None, *, registry: Registry | None = None) -> int:
    """Run one command and return its exit code.

    Parameters
    ----------
    argv
        Command-line arguments. Defaults to ``sys.argv[1:]``.
    registry
        Network boundary. Defaults to crates.io.

    Returns
    -------
    int
        ``EXIT_OK``, or ``EXIT_REFUSED`` with the reason on standard error.
    """
    arguments = build_parser().parse_args(argv)
    try:
        _run(arguments, registry or _live_registry())
    except (
        CandidateError,
        SurveyError,
        UnicodeError,
        verify_crates_io_bytes.VerificationError,
        OSError,
    ) as error:
        print(f"::error title=Release candidate::{error}", file=sys.stderr)
        return EXIT_REFUSED
    return EXIT_OK


if __name__ == "__main__":
    raise SystemExit(main())
