"""Command line: replay the Rust CLI against its committed goldens, or
re-record them from the candidate (``--record-candidate``). Exit 0 only when
every selected case matches."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

_DATABASE_TURN_MARKER = Path.home() / ".pseudolife-mcp/locks/test-postgres.turn-enabled"

from . import compare, core, normalize, rows

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
GOLDENS = HERE / "goldens"


def _default_candidate() -> Path:
    name = "pseudolife-stdio.exe" if core.WINDOWS else "pseudolife-stdio"
    import os
    target = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "rust" / "target"))
    return target / "debug" / name


def _golden_path(row: str) -> Path:
    return GOLDENS / f"{row}.{core.PLATFORM}.json"


def _select(loaded: list[core.Case], wanted: list[str]) -> list[core.Case]:
    """The cases that run here and have a golden: a live-only case
    (``Case.golden`` False) or one that needs a real daemon on a disposable
    bank (``Case.bank``) ran only beside the retired Python oracle."""
    selected = [c for c in loaded if c.runs_here() and not c.bank and c.golden]
    if wanted:
        selected = [c for c in selected if c.id in wanted]
        missing = set(wanted) - {c.id for c in selected}
        if missing:
            raise SystemExit(f"unknown or skipped case(s): {sorted(missing)}")
    return selected


def _label(case: core.Case) -> str:
    """A case's id, naming any real host program it is allowed to run."""
    if not case.real_programs:
        return case.id
    return f"{case.id}  [real programs: {', '.join(case.real_programs)}]"


def _print(text: str, *, flush: bool = False) -> None:
    """Diagnostics survive legacy consoles; compared observations stay raw."""
    encoding = getattr(sys.stdout, "encoding", None)
    if encoding:
        text = text.encode(encoding, "backslashreplace").decode(encoding)
    print(text, flush=flush)


def run_row(row: str, cases: list[core.Case], candidate: core.Target, golden: dict,
            verbose: bool) -> dict:
    _validate_golden_acls(golden)
    results = {}
    for case in cases:
        started = time.monotonic()
        want = golden["cases"].get(case.id)
        if want is None:
            results[case.id] = {"status": "error", "detail": ["no golden recorded"]}
            continue
        got = core.run_arm(case, candidate, core._home_root() / "h")
        diffs = compare.diff(want, got, case.rules)
        status = "match" if not diffs else "DIFF"
        results[case.id] = {"status": status, "detail": diffs,
                            "seconds": round(time.monotonic() - started, 2)}
        if case.real_programs:
            results[case.id]["real_programs"] = list(case.real_programs)
        _print(f"  {status:5} {_label(case)}", flush=True)
        if diffs and verbose:
            for line in diffs:
                _print(f"        {line}")
    return results


def _scrub(normal: dict, forms: list[tuple[bytes, bytes]]) -> None:
    import base64  # noqa: PLC0415
    for field in ("stdout", "stderr"):
        data = base64.b64decode(normal[field])
        for old, new in forms:
            data = data.replace(old, new)
        normal[field] = base64.b64encode(data).decode()


def _git(cwd: Path, *args: str) -> subprocess.CompletedProcess:
    return subprocess.run(["git", "-C", str(cwd), *args], capture_output=True)


def redact_golden(golden: dict) -> dict:
    """Every case of a golden with its SCRAM verifiers replaced by the fixed
    token (``normalize.redact_scram_verifiers``); bindings and metadata kept."""
    for normal in golden["cases"].values():
        normalize.redact_scram_verifiers(normal)
    return golden


def _validate_golden_acls(golden: dict) -> None:
    """Encounter symbols cannot bind identities across recording processes."""
    if re.search(r"<sid-[0-9]+>", json.dumps(golden)):
        raise SystemExit("refusing golden: unbound ACL identity")

    def walk(value):
        if isinstance(value, dict):
            for key, item in value.items():
                if key in ("file_acl", "dir_acl") and isinstance(item, str):
                    raise SystemExit("refusing golden: failed ACL capture")
                walk(item)
        elif isinstance(value, list):
            for item in value:
                walk(item)

    walk(golden)


def write_golden(path: Path, golden: dict, fixtures: tuple[str, ...] = ()) -> None:
    """Write a golden, refusing one that would still carry a SCRAM verifier
    or a drawn-shape login secret other than the row's ``fixtures``."""
    _validate_golden_acls(golden)
    marks = normalize.scram_marks(golden)
    if marks:
        raise SystemExit(f"refusing to write {path}: SCRAM-SHA-256$ remains at "
                         + ", ".join(marks[:5]))
    drawn = normalize.drawn_login_secrets(golden, fixtures)
    if drawn:
        raise SystemExit(f"refusing to write {path}: a drawn login secret remains at "
                         + ", ".join(drawn[:5]))
    path.parent.mkdir(exist_ok=True)
    path.write_text(json.dumps(golden, indent=1, ensure_ascii=True) + "\n", encoding="utf-8",
                    newline="\n")


# A golden's top-level map of the cases recorded from the candidate (older
# cases keep the golden's ``oracle_commit``): case id -> the checkout and
# binary it was recorded from.
# Replay reads only ``cases``, so it never compares this.
CANDIDATE_PROVENANCE = "recorded_from_candidate"
# What every native deferral says (rust/shim/src/cli.rs); a recording that
# snapshots it would assert "not ported" as the expected behaviour.
DEFERRAL_MARK = b"is deferred in this candidate"
# Paths whose change makes the binary differ from the commit: Rust sources
# and the build inputs, not the harness, goldens or docs under rust/.
RUST_SOURCES = (":(glob)rust/**/*.rs", ":(glob)rust/**/Cargo.toml", "rust/Cargo.lock",
                ":(glob)rust/**/build.rs", "rust/rust-toolchain.toml")
_OTHER_OS = {"windows": ("linux", "Linux (WSL or the Linux dev box)"),
             "linux": ("windows", "Windows")}


def checkout_provenance(candidate: Path, repo: Path = REPO) -> dict:
    """Where a candidate recording comes from: this checkout's commit, whether
    its Rust sources and build inputs differ from that commit
    (``RUST_SOURCES``), the platform and the binary's digest."""
    head = _git(repo, "rev-parse", "--verify", "HEAD^{commit}")
    status = _git(repo, "status", "--porcelain", "--", *RUST_SOURCES)
    if head.returncode != 0 or status.returncode != 0:
        tree = "unknown"
    else:
        tree = "modified" if status.stdout.strip() else "clean"
    digest = hashlib.sha256(candidate.read_bytes()).hexdigest()
    return {"commit": head.stdout.decode().strip() if head.returncode == 0 else None,
            "rust_tree": tree, "platform": core.PLATFORM, "candidate_sha256": digest}


def _candidate_host_forms(candidate: Path) -> list[tuple[bytes, bytes]]:
    """Host paths a candidate stream may name, as tokens: the checkout (the
    ``{ORACLE}`` token the older oracle recordings use for it), the binary's
    directory and the real home."""
    paths = {str(REPO): "{ORACLE}", str(candidate.resolve().parent): "{CANDIDATE}",
             str(Path.home()): "{USER_HOME}"}
    forms: dict[bytes, bytes] = {}
    for path, token in paths.items():
        if len(path) < 4:
            continue
        for spelling in (path, json.dumps(path)[1:-1]):
            forms.setdefault(spelling.encode(), token.encode())
    return sorted(forms.items(), key=lambda item: len(item[0]), reverse=True)


def _deferral(obs: dict) -> bool:
    return any(DEFERRAL_MARK in core.decode(obs, field) for field in ("stdout", "stderr"))


def _new_case_view(normal: dict) -> list[str]:
    """What a new case's snapshot will assert, for review."""
    lines = [f"exit {normal['exit']}"]
    for field in ("stdout", "stderr"):
        text = core.decode(normal, field).decode("utf-8", "backslashreplace")
        lines.append(f"{field}: {text[:400]!r}" + (" ..." if len(text) > 400 else ""))
    if normal.get("files"):
        lines.append(("files: " + ", ".join(sorted(normal["files"])))[:400])
    for field in ("requests", "db", "listener", "restore", "docker", "unscripted"):
        if normal.get(field):
            lines.append(f"{field}: {json.dumps(normal[field])[:400]}")
    return lines


def record_candidate(row: str, loaded: list[core.Case], cases: list[core.Case],
                     candidate: core.Target, candidate_path: Path, *, write: bool,
                     allow_deferral: bool = False, whole_row: bool = True) -> dict:
    """Re-record ``row``'s golden for this platform from the candidate.

    Every selected case runs once on the candidate and is classed against
    the committed golden by the replay comparison itself: ``unchanged`` when
    ``--golden`` would pass, ``changed`` (shown with the replay's difference)
    when it would fail, ``new`` when the golden has no such case. With a
    whole row, a recorded case the row no longer defines is ``removed``.

    A case to be written is refused when its observation is vacuous, when
    the candidate printed a deferral (unless ``allow_deferral``), or when its
    entry would not replay green against the very run it came from (a host
    path or verifier scrubbed from a compared span). Any refusal writes
    nothing for the row, and without ``write`` nothing is written at all.
    Unchanged cases, and cases not selected, keep their committed entry."""
    path = _golden_path(row)
    committed = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else None
    if committed is not None:
        _validate_golden_acls(committed)
    old_cases = committed["cases"] if committed else {}
    forms = _candidate_host_forms(candidate_path)
    report: dict = {"unchanged": [], "changed": [], "new": [], "removed": [],
                    "refused": {}, "written": False}
    updates: dict[str, dict] = {}
    for case in cases:
        obs = core.run_arm(case, candidate, core._home_root() / "h")
        want = old_cases.get(case.id)
        diffs = (compare.diff(want, obs, case.rules, labels=("golden", "candidate"))
                 if want is not None else None)
        if want is not None and not diffs:
            report["unchanged"].append(case.id)
            _print(f"  unchanged {_label(case)}", flush=True)
            continue
        recording_rules = tuple(name for name in case.rules if name in normalize.RECORD_RULES)
        normal = normalize.apply(obs, recording_rules, obs["home"])
        normal["home"] = None
        normal.pop("daemon_url", None)
        _scrub(normal, forms)
        normalize.redact_scram_verifiers(normal)
        refusal = None
        if normal.get("vacuous"):
            refusal = f"its observation is vacuous: {normal['vacuous']}"
        elif _deferral(obs) and not allow_deferral:
            refusal = (f"the candidate printed a deferral ({DEFERRAL_MARK.decode()}); pass "
                       "--allow-deferral only if snapshotting the deferral is intended")
        else:
            again = compare.diff(normal, obs, case.rules, labels=("entry", "candidate"))
            if again:
                refusal = ("the entry would not replay against the run it came from (a host "
                           "path or verifier in a compared span?): " + "; ".join(again[:3]))
        kind = "changed" if want is not None else "new"
        _print(f"  {'CHANGED' if want is not None else 'new'} {_label(case)}", flush=True)
        for line in (diffs or _new_case_view(normal)):
            _print(f"        {line}")
        if refusal:
            report["refused"][case.id] = refusal
            _print(f"        REFUSED: {refusal}", flush=True)
            continue
        report[kind].append(case.id)
        updates[case.id] = normal
    defined = [c.id for c in loaded]
    if whole_row:
        report["removed"] = [cid for cid in old_cases if cid not in defined]
        for cid in report["removed"]:
            _print(f"  removed {cid} (recorded, but the row no longer defines it)")
    ran = {c.id for c in cases}
    kept = [cid for cid in defined if cid in old_cases and cid not in ran]
    if kept:
        _print(f"  kept as recorded (not selected or not run here): {', '.join(kept)}")
    other, other_name = _OTHER_OS[core.PLATFORM]
    rerun = "".join(f"--case {c.id} " for c in cases) if not whole_row else ""
    _print(f"  {row}.{other}.json is not touched; on {other_name} run: python "
           f"rust/cli_harness --row {row} {rerun}--record-candidate --candidate "
           "<pseudolife-stdio>", flush=True)
    if report["refused"]:
        _print(f"  refused {len(report['refused'])} case(s): nothing written for {row}", flush=True)
        return report
    if not (updates or report["removed"]):
        _print(f"  {path.name}: nothing to change", flush=True)
        return report
    if not write:
        _print(f"  dry run: {path.name} would change ({len(report['changed'])} changed, "
               f"{len(report['new'])} new, {len(report['removed'])} removed); review the "
               "differences above, then add --write", flush=True)
        return report
    golden = committed if committed is not None else {
        "row": rows.ROWS[row], "platform": core.PLATFORM, "cases": {}}
    merged: dict = {}
    for cid in defined + [cid for cid in old_cases if cid not in defined]:
        if cid in report["removed"]:
            continue
        if cid in updates:
            merged[cid] = updates[cid]
        elif cid in old_cases:
            merged[cid] = old_cases[cid]
    golden["cases"] = merged
    provenance = dict(golden.get(CANDIDATE_PROVENANCE) or {})
    stamp = checkout_provenance(candidate_path)
    for cid in updates:
        provenance[cid] = stamp
    for cid in report["removed"]:
        provenance.pop(cid, None)
    golden[CANDIDATE_PROVENANCE] = dict(sorted(provenance.items()))
    write_golden(path, golden, rows.fixture_login_secrets(row))
    report["written"] = True
    _print(f"  wrote {path} ({len(updates)} case(s) from the candidate at "
           f"{(stamp['commit'] or 'an unknown commit')[:12]}, Rust tree {stamp['rust_tree']}); "
           f"replay it once more with --golden before committing, since the check above "
           f"compared each entry with the single run it came from", flush=True)
    return report


def _write_summary(out: Path | None, summary: dict) -> None:
    """Replace ``out`` with ``summary`` in one step, so neither a reader nor
    a crash mid-write leaves a partial file."""
    if out is None:
        return
    partial = out.with_name(out.name + ".partial")
    partial.write_text(json.dumps(summary, indent=1) + "\n", encoding="utf-8")
    os.replace(partial, out)


def main(argv: list[str] | None = None) -> int:
    global GOLDENS
    # No abbreviations: the retired --record would otherwise be taken as
    # --record-candidate.
    parser = argparse.ArgumentParser(prog="cli_harness", allow_abbrev=False,
                                     description="Replay the Rust CLI against its committed goldens")
    parser.add_argument("--row", action="append", choices=sorted(rows.ROWS), required=True)
    parser.add_argument("--case", action="append", default=[])
    parser.add_argument("--candidate", type=Path, default=None)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--golden", action="store_true", help="compare against goldens")
    mode.add_argument("--record-candidate", action="store_true",
                      help="re-record this platform's goldens from the candidate (a dry run "
                           "that shows each case's difference unless --write is given)")
    # Refuse before argparse checks required options or exclusive modes.
    class RefuseOracle(argparse.Action):
        def __call__(self, parser, namespace, values, option_string=None):
            prefix = "" if option_string == "--record" else f"unrecognized arguments: {option_string}. "
            parser.error(prefix + "--record recorded the frozen Python oracle, which was retired. "
                         "Please re-record from the candidate with --record-candidate "
                         "(a dry run). Add --write to save.")

    flag = "--record-candidate"
    parser.add_argument(*(flag[:i] for i in range(3, len(flag))), action=RefuseOracle,
                        nargs=0, help=argparse.SUPPRESS)
    parser.add_argument("--write", action="store_true",
                        help="with --record-candidate: write the changed and new cases")
    parser.add_argument("--allow-deferral", action="store_true",
                        help="with --record-candidate: record a case whose candidate output "
                             "is a deferral")
    parser.add_argument("--out", type=Path, help="write a JSON summary")
    parser.add_argument("--golden-dir", type=Path, help="record/replay goldens in this directory")
    parser.add_argument("-v", "--verbose", action="store_true")
    args = parser.parse_args(argv)
    if _DATABASE_TURN_MARKER.exists():
        _turn_sys = __import__("sys")
        _turn_root = str(__import__("pathlib").Path(__file__).resolve().parents[2])
        _turn_sys.path.insert(0, _turn_root)
        try:
            from rust.harness_support.database_turn import require_turn

            require_turn(holder="standalone database harness", contain=True)
        finally:
            _turn_sys.path.remove(_turn_root)
    if (args.write or args.allow_deferral) and not args.record_candidate:
        parser.error("--write and --allow-deferral need --record-candidate")
    # Record and replay share a baseline umask.
    core.pin_umask()
    # The rows import rust.harness_support and tests.pg_defaults by their
    # repository paths; __main__ puts only rust/ on the path.
    if str(REPO) not in sys.path:
        sys.path.insert(0, str(REPO))
    if args.golden_dir:
        GOLDENS = args.golden_dir.resolve()
        GOLDENS.mkdir(parents=True, exist_ok=True)
    candidate_path = args.candidate or _default_candidate()

    # Keyed by row name: two rows may share a PARITY ID (invite and pair).
    # Written after every row, so a later row's crash keeps the earlier ones;
    # ``complete`` turns true only once every selected row has finished.
    summary: dict = {"platform": core.PLATFORM, "complete": False, "rows": {}}
    failed = 0
    for row in args.row:
        loaded = rows.load(row)
        cases = _select(loaded, args.case)
        _print(f"{rows.ROWS[row]} ({len(cases)} cases, {core.PLATFORM})", flush=True)
        if not candidate_path.is_file():
            raise SystemExit(f"candidate binary not found: {candidate_path}")
        if args.record_candidate:
            report = record_candidate(row, loaded, cases, core.rust_target(candidate_path),
                                      candidate_path, write=args.write,
                                      allow_deferral=args.allow_deferral,
                                      whole_row=not args.case)
            would_change = bool(report["changed"] or report["new"] or report["removed"])
            if report["refused"] or (would_change and not report["written"]):
                failed += 1
            summary["rows"][row] = {"parity": rows.ROWS[row], **report}
            _print(f"  {len(report['unchanged'])}/{len(cases)} unchanged", flush=True)
            _write_summary(args.out, summary)
            continue
        golden = json.loads(_golden_path(row).read_text(encoding="utf-8"))
        results = run_row(row, cases, core.rust_target(candidate_path), golden, args.verbose)
        bad = [k for k, v in results.items() if v["status"] != "match"]
        failed += len(bad)
        summary["rows"][row] = {"parity": rows.ROWS[row], "cases": len(results), "diffs": bad,
                                "results": results}
        _print(f"  {len(results) - len(bad)}/{len(results)} match", flush=True)
        _write_summary(args.out, summary)
    summary["complete"] = True
    _write_summary(args.out, summary)
    return 1 if failed else 0
