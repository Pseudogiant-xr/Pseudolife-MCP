"""The ``audit`` cases, and the ``backup`` cases that guard a user's data, on
the real client.

Neither row replays from goldens as a whole (``rust/ci/parity_scope.py``
``UNREPLAYED_ROWS``). Until the Python client was deleted their cases compared
the two clients. They run in the w1c-connect parity shard, in a process of
their own.

No expected answer in the two tables comes from the client under test. An audit
case's comes from ``rows/audit.py`` (``Case.reference``), worked out from the
seeded bank or, where the table says so, stored from the deleted Python client.
A backup case's is worked out below from the files and rows the case set up.
The tables name what each answer was checked against; "guide" is
docs/guide/configuration.md, its audit log and backup sections.

The 41 audit cases of ``rust/ci/audit_golden_cases.json`` replay their
committed goldens here too. Those are recordings, most of the Python client,
some of the Rust one (``recorded_from_candidate`` in the golden).
"""
from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import stat
import subprocess
from pathlib import Path
from types import SimpleNamespace
from urllib.parse import quote

import pytest

from . import compare, core, normalize, rows, runner
from .rows import _bank, audit, backup

REPO = Path(__file__).resolve().parents[2]
RECORDED = json.loads((REPO / "rust/ci/audit_golden_cases.json").read_text(encoding="utf-8"))
IN_ACTIONS = os.environ.get("GITHUB_ACTIONS") == "true"

# How the reference finds each group's answer.
_REDACTED = ("the rules of `redact` applied to a second copy of the bank with SQL, and every table of both "
             "copies compared; guide: it blanks the send row's body and salt, blanks the live copy, ends its "
             "delivery and appends a chained redact row")
_EXPORTED = "the bank's stored rows, one JSON object per line in seq order"
# audit_oracle.py is the Python client's own chain walk, kept by the harness:
# not the client under test, but no check of the old client's answers either.
_INTACT = "guide: an intact chain is exit 0 with the events, the head and the cut it starts from"
_VERIFIED = "the Python client's chain walk (audit_oracle.py) over the stored rows; " + _INTACT
# The Python client gave these before it was deleted (rows/audit.file.<system>.json,
# rows/audit.stats.references.json). Each that names a source here was checked
# against it once, on 23 December 2026. None was wrong, except that the main
# help still names the retired lite tier, as the client does today. The usage
# lines and error sentences in them have no other source, and neither do the
# sentences of the redaction refusals and notes, which rows/audit.py transcribes.
_STORED = "the Python client's stored answer; "
_WALK = _STORED + _INTACT
_NO_SOURCE = _STORED + "no source but the old client"
_EXIT_2 = "; that a failed export is exit 2 has no source but the old client"

AUDIT = {
    # --- redact: a redaction that succeeds, judged by the stored rows
    "redact-removed": _REDACTED,
    "redact-prefix": _REDACTED + "; guide: --message-id takes a unique prefix of 8 or more characters",
    "redact-twin-prefix": _REDACTED + "; the prefix is the shortest that tells the seed's two twin ids apart",
    "redact-fanout-siblings": _REDACTED + "; guide: redacting one copy leaves the others, and the result lists them",
    "redact-kept-v45": _REDACTED + "; guide: a pre-v46 audit copy stays, the live copy is blanked, audit_copy kept",
    "redact-gone": _REDACTED + "; guide: with the send row pruned it still blanks the mailbox row, audit_copy gone",
    "redact-future-expiry": _REDACTED + "; guide: it ends the message's delivery, so the expiry moves to now",
    "redact-stdout-closed":
        _REDACTED + "; exit 120 is what CPython gave for a closed stdout, and not 1, which would say refused",
    "redact-vacuum-warning": _REDACTED + "; guide: a clean-up step Postgres skips gives vacuumed false and its warning",
    "redact-surrogate-send": _REDACTED + "; the seed is checked to hold a lone surrogate in the send payload",
    "redact-nonfinite-fanout": _REDACTED + "; the seed is checked to hold a NaN in a fan-out send payload",
    # --- redact: a refusal, judged by the unchanged bank
    "redact-legacy-refused": "guide: body_in_hashed_payload, exit 1; every table equal to the seed",
    "redact-payload-domain": "guide: body_in_hashed_payload, exit 1; every table equal to the seed",
    "redact-ambiguous-prefix": "guide: an ambiguous prefix is refused naming the candidates; ids read from the seed",
    "redact-reason-secret": "guide: secret_like_body, exit 1; every table equal to the seed",
    # --- export
    "export-all": _EXPORTED,
    "export-task": _EXPORTED + ", selected by the task column",
    "export-project-since": _EXPORTED + ", selected by the project and created_at columns",
    "export-until-fraction": _EXPORTED + ", selected by created_at before the bound",
    "export-agent-full": _EXPORTED + "; guide: --agent selects the acting agent or a message's recipient",
    "export-agent-prefix": _EXPORTED + "; guide: --agent takes a unique prefix of 8 or more characters",
    "export-agent-twin": _EXPORTED + "; the prefix is the shortest that tells the seed's two twin agents apart",
    "export-out": _EXPORTED + "; guide: --out writes a new, owner-only archive",
    "export-out-filtered": _EXPORTED + ", selected by the task column; guide: --out writes a new, owner-only archive",
    "export-pruned": _EXPORTED + ", the retention cut's own row included",
    "export-legacy": _EXPORTED + ", pre-v46 bodies inside their payloads",
    "export-prev46": _EXPORTED + "; guide: body and body_salt are null where the log has none",
    "export-payload-domain": _EXPORTED + ", with NaN, deep nesting and lone surrogates in payloads",
    "export-surrogate-send": _EXPORTED + ", with a lone surrogate in a send payload",
    # --- verify, on a bank
    "bank-verify-rich": _VERIFIED,
    "bank-verify-expect-head": _VERIFIED + "; the expected head is the last stored row's",
    "bank-verify-pruned": _VERIFIED + "; guide: start_cut is the cut a pruned log starts from",
    "bank-verify-legacy": _VERIFIED + "; guide: a pre-v46 log still verifies",
    "bank-verify-prev46": _VERIFIED + "; guide: a pre-v46 log still verifies",
    "bank-verify-payload-domain": _VERIFIED,
    "bank-verify-surrogate-send": _VERIFIED,
    # --- verify --input, on an export file
    "input-duplicate": _STORED + "guide: a line that repeats a key is refused; the line named is the one the case edits",
    "audit-reserved-number-key-duplicates-escaped":
        _STORED + "guide: a line that repeats a key is refused; an escape does not make it another key (RFC 8259, 8.3)",
    "audit-reserved-number-key-single":
        _STORED + "guide: exit 0 and ok for an intact chain; the head is the file's one row",
    "input-payload-domain": _STORED + "guide: exit 2 when it could not check, never ok",
    "input-unknown-option": _NO_SOURCE,
    "input-unrecognized": _NO_SOURCE,
    # --- the rest of the row
    "input-wide-object": _STORED + "guide: exit 2 when it could not check",
    "input-surrogate-before-link":
        _STORED + "guide: broken_link; row 1 names a row before it, and its payload holds a lone surrogate",
    "root-delimiter": _STORED + "help: the usage line shows an action from the list as required",
    "short-help-joined-tail": _STORED + "the options and their meaning agree with the guide",
    "input-head-nondecimal-digit": _STORED + "help: --expect-head takes SEQ:HASH",
    "input-head-digit-limit": _STORED + "help: --expect-head takes SEQ:HASH",
    "input-rich": _WALK,
    "input-rich-expect-head": _WALK,
    "input-expect-head-first": _WALK,
    "input-head-mismatch":
        _STORED + "guide: head_mismatch; the archive is whole, and the hash --expect-head names is another",
    "input-head-missing":
        _STORED + "guide: head_missing; the archive is whole, and the number is the one --expect-head names",
    "input-head-19-digits":
        _STORED + "guide: head_missing; the archive is whole, and the number is the one --expect-head names",
    "input-head-i64-max":
        _STORED + "guide: head_missing; the archive is whole, and the number is the one --expect-head names",
    "input-head-19-digits-matches": _WALK + "; guide: start_cut",
    "input-head-earlier": _WALK,
    "input-rich-crlf": _WALK,
    "input-broken-before-decode":
        _STORED + "guide: hash_mismatch; row 1 gets another task, long before a byte that is not UTF-8",
    "input-decode-before-broken": _STORED + "guide: exit 2 when it could not check",
    "input-rich-cr-blank": _WALK,
    "input-pruned-start-cut": _WALK + "; guide: start_cut",
    "input-pruned-head-pruned":
        _STORED + "guide: head_pruned; the pruned archive is whole, and --expect-head names a row it cut",
    "input-legacy-v45": _WALK + "; guide: a pre-v46 export still verifies",
    "input-stripped":
        _STORED + "guide: body_not_exported; every row loses its body fields, and 8 is the first v46 send",
    "input-blanked": _STORED + "guide: body_missing; row 39, the send to be redacted, loses body and salt",
    "input-edited-body": _STORED + "guide: body_mismatch; row 39, the send to be redacted, gets another body",
    "input-resalted": _STORED + "guide: body_mismatch; row 39, the send to be redacted, gets another salt",
    "input-salt-only":
        _STORED + "guide: body_mismatch; row 39, the send to be redacted, loses its body and keeps the salt",
    "input-wrong-type": _STORED + "guide: exit 2 when it could not check",
    "input-wrong-type-cr": _STORED + "guide: exit 2 when it could not check",
    "input-seq-string": _STORED + "guide: exit 2 when it could not check",
    "audit-reserved-number-key-duplicates-exported":
        _STORED + "guide: exit 2 when it could not check, and a repeated key is refused",
    "input-payload-edit": _STORED + "guide: hash_mismatch; row 4 gets another payload",
    "input-late-garbage":
        _STORED + "guide: hash_mismatch; row 4 gets another payload, before a last line that is not JSON",
    "input-gap": _STORED + "guide: sequence_gap; row 6 is taken out, and 7 is the first after the gap",
    "input-link": _STORED + "guide: broken_link; the link of row 7 to the row before it is another",
    "input-genesis": _STORED + "guide: broken_link; row 1 names a row before it",
    "input-unanchored": _STORED + "guide: unanchored_start; rows 1 to 4 are taken out, and 5 is the first left",
    "input-redact-kept-body": _STORED + "guide: body_mismatch; row 32, the redacted send, gets its body back",
    "input-pathlib": _STORED + "guide: exit 2 when it could not check",
    "input-directory": _STORED + "guide: exit 2 when it could not check",
    "input-joined": _WALK,
    "input-abbreviated": _WALK + "; that --in means --input has no source but the old client",
    "input-repeated": _WALK + "; that the last --input counts has no source but the old client",
    "input-missing-value": _STORED + "help: --input takes a value",
    "input-negative-unicode": _STORED + "guide: exit 2 when it could not check",
    "input-unknown-with-space": _STORED + "guide: exit 2 when it could not check",
    "input-zero-padded-head":
        _STORED + "guide: head_missing, for an empty archive; that ٠٠١ means 1 has no source but the old client",
    "input-option-as-value": _STORED + "help: --input takes a value",
    "input-bad-head": _STORED + "help: --expect-head takes SEQ:HASH",
    "redact-required": _STORED + "help: the usage line shows both options as required",
    "export-bad-time": _STORED + "help: --since takes epoch seconds or ISO 8601, and this is neither",
    "export-bad-numeric-inf": _STORED + "help: --since takes epoch seconds or ISO 8601, and this is neither",
    "export-bad-numeric-negative-inf": _STORED + "help: --since takes epoch seconds or ISO 8601, and this is neither",
    "export-bad-numeric-overflow": _STORED + "help: --since takes epoch seconds or ISO 8601, and this is neither",
    "export-invalid-nonnumeric": _STORED + "help: --since takes epoch seconds or ISO 8601, and this is neither",
    "audit-missing-action": _STORED + "help: the usage line shows an action from the list as required",
    "audit-invalid-action": _STORED + "help: the usage line shows an action from the list as required",
    "audit-root-unknown": _NO_SOURCE,
    "audit-root-help":
        _STORED + "the four actions agree with the guide; it still names the lite tier, which is retired",
    "export-help": _STORED + "the options and their meaning agree with the guide",
    "redact-help": _STORED + "the options and their meaning agree with the guide",
    "help-explicit-value": _NO_SOURCE,
    "verify-help": _STORED + "the options and their meaning agree with the guide",
    "input-not-utf8": _STORED + "guide: exit 2 when it could not check",
    "input-partial-utf8-after-cr": _STORED + "guide: exit 2 when it could not check",
    "input-split-utf8": _STORED + "guide: exit 2 when it could not check",
    "input-not-json": _STORED + "guide: exit 2 when it could not check",
    "input-duplicate-nested-then-long-int":
        _STORED + "guide: exit 2 when it could not check, and a repeated key is refused",
    "input-duplicate-truncated": _STORED + "guide: exit 2 when it could not check",
    "input-duplicate-then-long-int": _STORED + "guide: exit 2 when it could not check",
    "export-iso-week-date": _EXPORTED + ", from the time on; guide: --since takes ISO 8601",
    "export-iso-week-datetime": _EXPORTED + ", from the time on; guide: --since takes ISO 8601",
    "export-iso-hour": _EXPORTED + ", from the time on; guide: --since takes ISO 8601",
    "export-iso-compact-offset": _EXPORTED + ", from the time on; guide: --since takes ISO 8601",
    "export-iso-hour-offset": _EXPORTED + ", from the time on; guide: --since takes ISO 8601",
    "export-iso-comma-fraction": _EXPORTED + ", from the time on; guide: --since takes ISO 8601",
    "export-iso-compact-hour": _EXPORTED + ", from the time on; guide: --since takes ISO 8601",
    "export-iso-second-offset": _EXPORTED + ", from the time on; guide: --since takes ISO 8601",
    "export-repeated-abbreviated":
        _EXPORTED + ", of the last task named; that the last one counts, and --ta, have no source but the old client",
    "export-negative-time": _EXPORTED + ", from the time on; guide: --since takes epoch seconds",
    "export-underscore-time": _EXPORTED + ", from the time on; guide: --since takes epoch seconds",
    "export-since-iso": _EXPORTED + ", between the two times; guide: --since and --until take ISO 8601",
    "export-since-iso-fraction": _EXPORTED + ", between the two times; guide: --since and --until take ISO 8601",
    "export-since-iso-long-fraction": _EXPORTED + ", from the time on; guide: --since takes ISO 8601",
    "export-until-iso-epoch-boundary": _EXPORTED + ", before the time; guide: --until takes ISO 8601",
    "export-joined-option": _EXPORTED + ", of the task named",
    "export-float-spelling": _EXPORTED + ", from the time on; guide: --since takes epoch seconds",
    "redact-abbreviated": "guide: message_not_found, exit 1; every table equal to the seed",
    "redact-already": "guide: already_redacted, exit 1; every table equal to the seed",
    "redact-unknown": "guide: message_not_found, exit 1; every table equal to the seed",
    "redact-unknown-prefix": "guide: message_not_found, exit 1; every table equal to the seed",
    "redact-invalid-id": _NO_SOURCE + " (the guide does not list invalid_message_id); every table equal to the seed",
    "redact-reason-control": "guide: invalid_reason, exit 1; every table equal to the seed",
    "redact-reason-long": "guide: invalid_reason, exit 1; every table equal to the seed",
    "redact-reason-blank": "guide: invalid_reason, exit 1; every table equal to the seed",
    "redact-busy": "guide: a busy board is exit 2 with nothing changed; every table equal to the seed",
    "redact-prev46": "guide: a bank whose log predates v46 is exit 2; every table equal to the seed",
    "stats-help": _STORED + "the options and their meaning agree with the guide",
    "stats-invalid-option": _NO_SOURCE,
    "stats-export-metrics": _STORED + "every figure recomputed from the events and the guide's definitions",
    "stats-out-and-append": _STORED + "every figure recomputed from the events and the guide's definitions",
    "stats-out-exists": _STORED + "guide: --out is never replaced",
    "stats-stdout-closed": _NO_SOURCE,
    "stats-out-missing-parent": _NO_SOURCE,
    "stats-append-missing-parent": _NO_SOURCE,
    "stats-input-malformed": _NO_SOURCE,
    "stats-input-duplicate": _STORED + "guide: verify refuses a line that repeats a key, and stats reads the same files",
    "stats-input-utf8": _NO_SOURCE,
    "stats-empty-default-window": _STORED + "guide: the default window is the last 24 hours",
    "stats-bank-precision": _STORED + "every figure recomputed from the events and the guide's definitions",
    "stats-bank-rich": _STORED + "events by kind, sends, latency and session hours recomputed from the bank's rows",
    "stats-bank-no-wakes": _STORED + "as stats-bank-rich, and without the wakes table no ring is counted",
    "stats-bank-nolog": _STORED + "guide: schema v42 adds the audit log, so an older bank has none",
    "stats-local-ny-fold": _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    "stats-durations-ny-fold":
        _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    "stats-local-ny-gap": _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    "stats-durations-ny-gap": _NO_SOURCE,
    "stats-local-lord-howe-fold":
        _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    "stats-durations-lord-howe-fold":
        _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    "stats-local-lord-howe-gap":
        _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    "stats-durations-lord-howe-gap": _NO_SOURCE,
    "stats-local-apia-gap":
        _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    "stats-durations-apia-gap": _NO_SOURCE,
    "stats-local-date-only":
        _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    "stats-durations-date-only":
        _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    "stats-local-system-zone":
        _STORED + "guide: a time without an offset is local; recomputed with the time zone database",
    # --- a refusal the Rust client words in its own way (see REWORDED)
    "export-output-loop": "the link --out names, every other file and every table are as they were" + _EXIT_2,
    "export-invalid-payload-prefix": "the one good row before the bad one, as stored; every table as it was" + _EXIT_2,
    "export-out-missing-dir-before-agent": "no file made; every table as it was" + _EXIT_2,
}
# Their expected answers carry the Python client's sentence. Of the Rust
# client's own, only the words that name the cause the case set up must stand.
REWORDED = {
    "export-output-loop": b"already exists",
    "export-invalid-payload-prefix": b"audit payload",
    "export-out-missing-dir-before-agent": b"parent directory does not exist",
}
LINUX_ONLY = {"export-output-loop", *(name for name in AUDIT if name.startswith(("stats-local-", "stats-durations-"))
                                      and name != "stats-local-system-zone"), "file-mode-keep-zero"}
# Not here: input-long-line (a 17 s speed test), export-local-minute-no-bank
# and export-iso-overwritten (nothing but a sentence the Rust client words
# differently), and the row's seven Windows-only cases.

_ROTATION = "help: --keep-days rotates this tool's own backups older than N days (default 7)"
_REFUSED = "every file as it was before the run; the sentence and exit 2 have no source but #2567"
_DUMP_FIRST = "guide: a database URL means pg_dump and the data directory; no dump, no backup"

BACKUP = {
    "file-mode": "the source tree, read before the run; " + _ROTATION,
    "file-mode-env-data-dir": "the source tree; guide: without --data-dir, PSEUDOLIFE_MCP_DATA_DIR",
    "file-mode-cwd-data": "the source tree; guide: without either, ./data",
    "file-mode-out-direct-child": "the source tree without the output directory, or the archive would hold itself",
    "file-mode-data-dir-dot": "the source tree; --data-dir . is the directory the command runs in",
    "file-mode-out-dot": "the source tree without its own backups directory; --out . is where the command runs",
    "file-mode-out-relative": "the source tree; a relative --out counts from where the command runs",
    "file-mode-out-absolute-keep-half-day": "the source tree; " + _ROTATION + ", half a day here",
    "file-mode-keep-one-minute": "the source tree; " + _ROTATION + ", a minute here, so the fresh archive stays",
    "file-mode-empty-data-dir": "an empty data directory gives an empty archive, not a failure",
    "file-mode-stdout-closed":
        "the source tree; exit 120 is what CPython gave for a closed stdout, and not 1, which would say failed",
    "file-mode-keep-zero":
        "the source tree; guide: 0 keeps only the new backup, and a run without a database leaves dumps alone",
    "file-mode-keep-negative": "guide: a negative number is refused before anything is written; " + _REFUSED,
    "file-mode-keep-nan": _REFUSED + ", and neither has the refusal itself",
    "file-mode-keep-infinity": _ROTATION + "; nothing is older than that",
    "member-kinds-roundtrip": "the source tree, against the archive as Python's tarfile extracts it",
    "dsn-path": "the dump restored with psql into a second bank and every table compared; " + _DUMP_FIRST,
    "dsn-pg0-bundle": "as dsn-path; guide: the bundled pg_dump under ~/.pg0/installation comes first",
    "dsn-pg-dump-missing": _DUMP_FIRST + ": exit 1, no new file, nothing rotated",
    "dsn-pg-dump-fails": _DUMP_FIRST + ": exit 1 with pg_dump's reason, no new file, nothing rotated",
    "dsn-pg-dump-relative-path-skipped": "guide: pg_dump comes from PATH's absolute directories only; " + _DUMP_FIRST,
}

NEWLINE = "\r\n" if core.WINDOWS else "\n"


@pytest.fixture(scope="module")
def candidate():
    value = os.environ.get("PSEUDOLIFE_RUST_BINARY") or os.environ.get("R1_PAIR_CANDIDATE")
    if value and Path(value).is_file():
        return core.rust_target(Path(value).resolve())
    message = "PSEUDOLIFE_RUST_BINARY names no client binary"
    pytest.fail(message) if IN_ACTIONS else pytest.skip(message)


@pytest.fixture(scope="module")
def audit_cases():
    return {case.id: case for case in rows.load("audit")}


@pytest.fixture(scope="module")
def backup_cases():
    if not backup._have_pg0():
        message = "the backup cases need the PostgreSQL programs under ~/.pg0/installation"
        pytest.fail(message) if IN_ACTIONS else pytest.skip(message)
    return {case.id: case for case in rows.load("backup")}


@pytest.fixture(autouse=True)
def umask():
    previous = core.pin_umask()
    yield
    if previous is not None:
        os.umask(previous)


def home() -> Path:
    return core._home_root() / "h"


def observe(case, candidate) -> dict:
    """Run a case on the client. No failure here may show the test login's
    password: it names the case and the stream instead.

    Known limit, accepted by the maintainer on 24 December 2026: a timeout's
    message quotes stderr as bytes, so a password with a non-ASCII character
    would pass unseen if the client printed it and then timed out. `test-login
    create` makes ASCII passwords only; one set by hand can hold such a
    character."""
    password = _bank._login()[1]
    forms = {password, quote(password, safe=""), repr(password)[1:-1]}
    observed, stopped = None, None
    try:
        observed = core.run_arm(case, candidate, home())
    except RuntimeError as error:  # a timeout's message quotes stderr
        stopped = error
    texts = ({"the message of a run that did not finish": str(stopped)} if observed is None else
             {field: core.decode(observed, field).decode("utf-8", "replace") for field in ("stdout", "stderr")})
    shown = [where for where, text in texts.items() if any(form in text for form in forms)]
    if shown:
        pytest.fail(f"{case.id}: the client printed the database password: {', '.join(shown)}", pytrace=False)
    if stopped is not None:
        raise stopped
    return observed


@pytest.mark.parametrize("way", ["raw", "encoded", "timeout"])
def test_a_printed_password_never_reaches_the_report(monkeypatch, way):
    password = "p@ss/w%rd"
    monkeypatch.setattr(_bank, "_login", lambda: ("user", password))

    def run_arm(case, candidate, home):
        if way == "timeout":
            raise RuntimeError(f"no exit within 30s; stderr={password!r}")
        said = password if way == "raw" else quote(password, safe="")
        return {"stdout": "", "stderr": base64.b64encode(f"cannot reach {said}".encode()).decode()}

    monkeypatch.setattr(core, "run_arm", run_arm)
    with pytest.raises(pytest.fail.Exception) as failure:
        observe(SimpleNamespace(id="some-case"), None)
    assert failure.value.__context__ is None  # pytest would print that error too
    assert "some-case" in str(failure.value)
    assert not {password, quote(password, safe="")} & set(str(failure.value).split())


def report(differences) -> None:
    if differences:
        pytest.fail("\n".join(differences), pytrace=False)


# --- audit ---------------------------------------------------------------------

@pytest.mark.parametrize("case_id", AUDIT)
def test_audit_case(candidate, audit_cases, case_id):
    case = audit_cases[case_id]
    expected = case.reference(home())
    observed = observe(case, candidate)
    if case_id in REWORDED:
        said = core.decode(observed, "stderr")
        assert said.startswith(b"board-audit: ") and REWORDED[case_id] in said, said
        expected["stderr"] = observed["stderr"]
    report(compare.diff(expected, observed, case.rules, labels=("expected", "client")))


@pytest.mark.parametrize("case_id", RECORDED)
def test_recorded_audit_case(candidate, audit_cases, case_id):
    golden = runner._golden_path("audit")
    recorded = json.loads(golden.read_text(encoding="utf-8"))["cases"][case_id]
    case = audit_cases[case_id]
    observed = observe(case, candidate)
    report(compare.diff(recorded, observed, case.rules, labels=("recorded", "client")))


def _holding(name, needles) -> set[str]:
    """Which needle stands in which table of a bank, the planner's column
    statistics included (``pg_stats`` shows a role its own tables' only)."""
    found = set()
    with _bank.connect(name) as conn:
        tables = [row[0] for row in conn.execute("SELECT tablename FROM pg_tables WHERE schemaname='public'")]
        for source in [f'public."{table}"' for table in tables] + ["pg_catalog.pg_stats"]:
            for label, needle in needles.items():
                count, = conn.execute(f"SELECT count(*) FROM {source} t WHERE strpos(t::text, %s) > 0",
                                      (needle,)).fetchone()
                if count:
                    found.add(f"{source}: {label}")
    return found


def test_a_redacted_body_is_in_no_table_and_no_statistics(candidate):
    """Guide: the vacuum after a redaction rebuilds the planner statistics,
    which copy sampled values word for word. The dump the cases above compare
    does not hold those, so this bank is analyzed first and searched after."""
    case = audit.redact_case("redact-analyzed", "rich", audit._rich("to_redact"), "pasted by mistake",
                             prepare=("ANALYZE coordination_events, coordination_messages",))
    prepare, needles, before = case.setup, {}, set()

    def setup(arm):
        prepare(arm)
        with _bank.connect(audit.REDACT_DB) as conn:
            body, salt = conn.execute("SELECT body, body_salt FROM coordination_events "
                                      "WHERE event='send' AND message_id=%s", (case.argv[3],)).fetchone()
            fingerprint, = conn.execute("SELECT fingerprint FROM coordination_messages WHERE message_id=%s",
                                        (case.argv[3],)).fetchone()
        needles.update(body=body, salt=salt, fingerprint=fingerprint)
        before.update(_holding(audit.REDACT_DB, needles))

    case.setup = setup
    observed = observe(case, candidate)
    assert {"pg_catalog.pg_stats: body", "pg_catalog.pg_stats: salt", "pg_catalog.pg_stats: fingerprint",
            'public."coordination_events": body', 'public."coordination_messages": body'} <= before
    assert observed["exit"] == 0 and json.loads(core.decode(observed, "stdout"))["vacuumed"] is True
    assert _holding(audit.REDACT_DB, needles) == set()


# --- backup --------------------------------------------------------------------

# Left out of a state archive by name: the bank (the dump holds it), its
# password file, earlier backups and installed software.
NOT_ARCHIVED = {"embedded_pg", "embedded_pg.secret", "backups", "native", "runtimes", "bin"}
STATE, DUMP = "pseudolife_lite_state-<ts>.tar.gz", "pseudolife_lite_memory-<ts>.sql.gz"
FAILED = "backup failed: "
REFUSED = "pseudolife-mcp backup: error: argument --keep-days: must be 0 or more: "


def _members(root: Path, output: Path) -> bytes:
    """What a state archive of ``root`` must hold, as backup._tar_view shows one."""
    members, first_link = [], {}
    for directory, names, files in os.walk(root):
        base = Path(directory)
        if base == root:
            names[:] = [name for name in names if name not in NOT_ARCHIVED and base / name != output]
            files = [name for name in files if name not in NOT_ARCHIVED]
        for name in names + files:
            path = base / name
            info, relative = os.lstat(path), path.relative_to(root).as_posix()
            if stat.S_ISSOCK(info.st_mode):
                continue  # a tar archive cannot hold a socket
            data = path.read_bytes() if stat.S_ISREG(info.st_mode) else b""
            kind, link = "0", ""
            if stat.S_ISDIR(info.st_mode):
                kind = "5"
            elif stat.S_ISLNK(info.st_mode):
                kind, link = "2", os.readlink(path)
            elif stat.S_ISFIFO(info.st_mode):
                kind = "6"
            elif info.st_nlink > 1:
                first_link.setdefault((info.st_dev, info.st_ino), []).append(relative)
            members.append({
                "name": relative, "type": kind, "mode": oct(stat.S_IMODE(info.st_mode)),
                "uid": info.st_uid, "gid": info.st_gid,
                **({"uname": "", "gname": ""} if core.WINDOWS else _owner(info)),
                "mtime": repr(info.st_mtime), "size": len(data), "linkname": link, "devmajor": 0, "devminor": 0,
                "sha256": hashlib.sha256(data).hexdigest()})
        names[:] = [name for name in names if not (base / name).is_symlink()]
    # Of the names of one file, the archive holds the first and links the rest to it.
    for linked in first_link.values():
        for member in members:
            if member["name"] in sorted(linked)[1:]:
                member.update(type="1", linkname=sorted(linked)[0], size=0, sha256=hashlib.sha256(b"").hexdigest())
    return json.dumps(sorted(members, key=lambda member: member["name"]), indent=1).encode()


def _owner(info) -> dict:
    # backup._tar_view shows a name as a token once it matches the host's own.
    import grp
    import pwd
    try:
        user = pwd.getpwuid(info.st_uid).pw_name
    except KeyError:
        user = ""
    try:
        group = grp.getgrgid(info.st_gid).gr_name
    except KeyError:
        group = ""
    return {"uname": "<uid-name>" if user else "", "gname": "<gid-name>" if group else ""}


def _sorted_members(observed: dict) -> None:
    """No order of members is promised, so compare them by name."""
    for name, value in observed["files"].items():
        if name.endswith(STATE):
            members = sorted(json.loads(base64.b64decode(value[5:])), key=lambda member: member["name"])
            observed["files"][name] = _file(json.dumps(members, indent=1).encode())


def _file(data: bytes) -> str:
    return "file:" + base64.b64encode(data).decode()


def _starting_point(case) -> tuple[core.Arm, dict, dict]:
    """The case's own setup in a fresh home, before any client ran."""
    core._reset(home())
    arm = core.Arm("expected", home(), home() / "cwd")
    arm.cwd.mkdir()
    case.setup(arm)
    backup.drop_pg0(arm, None)  # the row takes the bundled programs out again
    return arm, core.snapshot(arm.home), core.modes(arm.home)


def _expect(case, *, root="bank", output=None, shown=None, dump=False, rotated=True, fresh=False,
            restored=False) -> dict:
    """A backup that succeeds: its archive and dump, what it rotated out, and
    everything else as it was. ``fresh``: the row's fresh archive, dated 2999, goes too."""
    arm, files, modes = _starting_point(case)
    output = output or f"{root}/backups"
    created = output not in files
    # The two paths are printed as the user named the directory.
    prefix = f"{{HOME}}/{output}/" if shown is None else shown
    said = lambda name: (prefix + name).replace("/", os.sep)  # noqa: E731
    lines = [f"bank dump:     {said(DUMP)}" if dump else
             "bank dump:     skipped (no database configured — file-mode state archived only)",
             f"state archive: {said(STATE)}"]
    # The row seeds two of each kind 30 days old, one dated 2999 but fresh, a
    # Docker backup's dump and a stranger's file, which are never this tool's.
    old = [f"pseudolife_lite_{kind}-2020010{day}-000000.{suffix}"
           for kind, suffix in [("memory", "sql.gz")] * dump + [("state", "tar.gz")] for day in (1, 2)]
    old += ["pseudolife_lite_state-29990101-000000.tar.gz"] * fresh
    for name in old if rotated else ():
        lines.append(f"rotated out:   {said(name)}")
        del files[f"{output}/{name}"]
        modes.pop(f"{output}/{name}", None)
    if restored:
        # The row extracts the archive beside the source, for restore_members.
        for table in (files, modes):
            table.update({"restored" + name.removeprefix("bank"): value for name, value in table.items()
                          if name.startswith("bank/") and name != "bank/socket"})
            table["restored"] = "dir" if table is files else modes.get("cwd", "0o755")  # the umask decides
    files[f"{output}/{STATE}"] = _file(_members(arm.home / root, arm.home / output))
    new = [STATE]
    if created:
        files[output] = "dir"
    if dump:
        files[f"{output}/{DUMP}"] = "<restored and compared>"
        new.append(DUMP)
    if not core.WINDOWS:
        # Guide: both files are owner-only, and so is a directory the run creates.
        modes.update({f"{output}/{name}": "0o600" for name in new})
        if created:
            modes[output] = "0o700"
        modes = dict(sorted(modes.items()))
    return {"home": None, "window": [0, 0], "exit": 0, "files": files, "modes": modes, "stderr": "",
            "stdout": base64.b64encode("".join(line + NEWLINE for line in lines).encode("utf-8")).decode()}


def _expect_failure(case, reason: str) -> dict:
    """A backup that fails leaves every file as it was and says why."""
    _, files, modes = _starting_point(case)
    return {"home": None, "window": [0, 0], "exit": 1, "files": files, "modes": modes, "stdout": "",
            "stderr": base64.b64encode((FAILED + reason + NEWLINE).encode("utf-8")).decode()}


def _expect_refusal(case) -> dict:
    """A refused --keep-days: exit 2, the reason, and every file as it was."""
    value = case.argv[-1].removeprefix("--keep-days=")
    return {**_expect_failure(case, ""), "exit": 2,
            "stderr": base64.b64encode(f"{REFUSED}'{value}'{NEWLINE}".encode("utf-8")).decode()}


def _restore_and_compare(compressed: str) -> str:
    """Restore a dump into a second bank with psql and compare the two."""
    import gzip

    from psycopg.conninfo import conninfo_to_dict, make_conninfo
    text = gzip.decompress(base64.b64decode(compressed.removeprefix("file:"))).decode("utf-8")
    # The test login does not own the extension, so it may not comment on it.
    text = re.sub(r"^COMMENT ON EXTENSION [^\n]*\n", "", text, flags=re.M)
    copy = _bank.name("pl_cf_w1c_backup_copy")
    # schema=False: the dump must bring the whole schema itself.
    target = conninfo_to_dict(_bank.create(copy, schema=False))
    # The password goes through the environment: a failure or a timeout
    # prints the arguments.
    env = {**os.environ, "PGPASSWORD": target.pop("password")}
    try:
        psql = backup._pg0_version() / "bin" / ("psql.exe" if core.WINDOWS else "psql")
        done = subprocess.run([str(psql), "-X", "-q", "-v", "ON_ERROR_STOP=1", "-d", make_conninfo(**target),
                               "-f", "-"], env=env, input=text.encode("utf-8"), capture_output=True,
                              timeout=120)
        assert done.returncode == 0, done.stderr.decode("utf-8", "replace")[-800:]
        assert _bank.dump(copy) == backup._BASELINE, "the restored bank differs from the one backed up"
    finally:
        _bank.teardown(copy)
    return "<restored and compared>"


def _expected_backup(case) -> dict:
    match case.id:
        case "file-mode" | "file-mode-env-data-dir" | "file-mode-keep-one-minute":
            return _expect(case)
        case "file-mode-cwd-data":
            return _expect(case, root="cwd/data")
        case "file-mode-data-dir-dot":
            return _expect(case, shown="backups/")
        case "file-mode-out-dot":
            return _expect(case, output="elsewhere", shown="")
        case "file-mode-out-relative":
            return _expect(case, output="cwd/bk", shown="bk/")
        case "file-mode-out-absolute-keep-half-day":
            return _expect(case, output="elsewhere")
        case "file-mode-empty-data-dir":
            return _expect(case, rotated=False)
        case "file-mode-stdout-closed":
            return {**_expect(case), "exit": 120, "stdout": ""}
        case "file-mode-out-direct-child":
            return _expect(case, output="bank/mybk")
        case "file-mode-keep-infinity":
            return _expect(case, rotated=False)
        case "file-mode-keep-zero":
            return _expect(case, fresh=True)
        case "file-mode-keep-negative" | "file-mode-keep-nan":
            return _expect_refusal(case)
        case "member-kinds-roundtrip":
            return {**_expect(case, rotated=False, restored=True),
                    "restore": {"mismatches": [], "socket_omitted": True, "hardlink_same_inode": True}}
        case "dsn-path" | "dsn-pg0-bundle":
            return {**_expect(case, dump=True), "db": {"source_unchanged": True}}
        case "dsn-pg-dump-missing" | "dsn-pg-dump-relative-path-skipped":
            return _expect_failure(case, "pg_dump not found — install the PostgreSQL client tools.")
        case "dsn-pg-dump-fails":
            return _expect_failure(case, "<pg_dump's own reason>")
    raise AssertionError(f"{case.id}: no expected answer")


@pytest.mark.parametrize("case_id", BACKUP)
def test_backup_case(candidate, backup_cases, case_id):
    case = backup_cases[case_id]
    expected = _expected_backup(case)
    raw = observe(case, candidate)
    observed = normalize.apply(raw, case.rules, raw["home"])
    observed["home"] = None
    _sorted_members(observed)
    if case_id == "dsn-pg-dump-fails":
        # PostgreSQL words the reason, and its server the address before it.
        said = core.decode(raw, "stderr").decode("utf-8")
        assert re.fullmatch(re.escape(FAILED) + r"pg_dump failed: [^\r\n]*" + re.escape(
            f'database "{backup.ABSENT_DB}" does not exist') + r"\s*", said), said
        observed["stderr"] = expected["stderr"]
    if expected["exit"] == 2:
        # Compared from the reason on: test_backup.py pins the usage before it.
        usage, reason, said = core.decode(raw, "stderr").rpartition(REFUSED.encode())
        if usage.startswith(b"usage: pseudolife-mcp backup "):
            observed["stderr"] = base64.b64encode(reason + said).decode()
    if "db" in expected and raw["exit"] == 0:
        dumps = [value for name, value in raw["files"].items()
                 if re.search(r"/pseudolife_lite_memory-(?!2020)\d{8}-\d{6}\.sql\.gz$", name)]
        assert len(dumps) == 1, f"one new dump, found {len(dumps)}"
        observed["files"][f"bank/backups/{DUMP}"] = _restore_and_compare(dumps[0])
    report(compare.diff(expected, observed, tuple(rule for rule in case.rules if rule == "backup-restoration"),
                        labels=("expected", "client")))


# --- the rosters ---------------------------------------------------------------

def test_the_rosters_are_whole(audit_cases, backup_cases):
    """A kept case dropped from here, or limited to one system in its row,
    would otherwise leave this file quietly smaller."""
    assert (len(AUDIT), len(BACKUP), len(RECORDED)) == (171, 21, 41)
    assert not set(AUDIT) & set(RECORDED) and len(set(RECORDED)) == len(RECORDED)
    for roster, cases in ((AUDIT, audit_cases), (BACKUP, backup_cases), (RECORDED, audit_cases)):
        for name in roster:
            systems = {"linux"} if name in LINUX_ONLY else {"windows", "linux"}
            assert set(cases[name].platforms) == systems, name
    assert all(audit_cases[name].reference is not None for name in AUDIT)
