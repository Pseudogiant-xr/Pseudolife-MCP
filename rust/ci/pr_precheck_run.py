"""Replay selected goldens before an ordinary PR is batched.

Until the Python oracle was retired this also recorded the H5 rows from the
oracle and ran the frozen merge-base judges (``evals/rust_port``); the plan
selected neither since the freeze (``pr_precheck.select``), and both left
with the oracle, so a plan's ``judges`` must be empty."""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import html
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time

from pr_precheck import POSTGRES_ROWS, ROOT, ROWS

sys.path.insert(0, str(ROOT))

def plan_value(text: str) -> dict:
    value = json.loads(text)
    if not isinstance(value, dict) or type(value.get("schema")) is not int or value["schema"] != 1:
        raise ValueError("invalid precheck schema")
    for key, allowed in (("linux", ROWS), ("windows", ROWS), ("judges", ())):
        selected = value.get(key)
        if (not isinstance(selected, list) or any(not isinstance(item, str) or item not in allowed for item in selected)
                or len(selected) != len(set(selected))):
            raise ValueError("invalid precheck selection")
    if not set(value["windows"]) <= set(value["linux"]):
        raise ValueError("Windows selection has no corresponding Linux row")
    return value


def golden_command(row: str, candidate: Path, receipt: Path) -> list[str]:
    return [sys.executable, "rust/cli_harness", "--row", row, "--golden", "--candidate", str(candidate),
            "--out", str(receipt)]


def row_commands(row: str, candidate: Path, private: Path) -> list[tuple[str, list[str], Path | None]]:
    receipt = private / f"golden-{row}.json"
    return [(f"golden/{row}", golden_command(row, candidate, receipt), receipt)]


@contextmanager
def golden_postgres(private: Path, candidate: Path):
    """The cluster and isolated test login every parity shard gets from
    rust/cli_harness/lease_ci.py: disposable_postgres starts it (the pg0
    wheel, not the Python package) and the candidate's own native
    ``test-login create`` provisions the login. Stopped on the way out."""
    from disposable_postgres import SetupError, create_test_login, failure_reason, start
    # Under the home directory, as lease_ci keeps it: on hosted Windows the
    # runner's staging root carries a group ACL that denies initdb's chmod.
    try:
        server = start(Path.home(), "pl-precheck-postgres-")
    except SetupError as error:
        # start()'s refusals carry no credentials and name their fix: the
        # step log gets that text, the published summary the type only.
        print(f"owned golden PostgreSQL did not start: {error}", file=sys.stderr)
        raise
    left = (f"owned golden PostgreSQL in {server.data_dir} could not be confirmed stopped; "
            "it is left running: stop it by that directory")
    try:
        login = private / "test-pg.env"
        result = create_test_login(candidate, server, login)
        if result.returncode:
            # The native report's reason (it redacts credentials) goes to the
            # step log; the published summary keeps the exception type only.
            # Without a report the reason is the child's stderr, and the child
            # had the password in PGPASSWORD: it never reaches the log.
            reason = failure_reason(result).replace(server.password, "***")
            print(f"test-login create failed (exit {result.returncode}): {reason}", file=sys.stderr)
            raise RuntimeError("owned golden test-role provisioning failed")
        env = dict(os.environ, PSEUDOLIFE_TEST_PG_HOST_PORT=f"{server.host}:{server.port}",
                   PSEUDOLIFE_TEST_PG_LOGIN_FILE=str(login))
        env.pop("PSEUDOLIFE_MCP_DATABASE_URL", None)
        yield env
    except BaseException:
        # Report a failed stop beside the error already on its way out,
        # which stays the one raised.
        try:
            stopped = server.stop()
        except Exception as cleanup:  # noqa: BLE001
            stopped = False
            print(f"cleanup failed ({type(cleanup).__name__})", file=sys.stderr)
        if not stopped:
            print(left, file=sys.stderr)
        raise
    if not server.stop():
        # run() publishes the exception type only: the directory to stop
        # goes to the step log.
        print(left, file=sys.stderr)
        raise RuntimeError(left)


def lease_check_command(candidate: Path) -> list[str]:
    """The suite-lease check before PostgreSQL work, by the candidate's own
    native ``lease check`` (the Python CLI's is frozen with the package)."""
    return [str(candidate), "lease", "check", "full-suite"]


def case_ids(phase: str, receipt: Path | None) -> tuple[list[str], list[str]]:
    if receipt is None:
        return [], []
    try:
        payload = json.loads(receipt.read_text(encoding="utf-8-sig"))
        rows = payload["rows"]
        if payload.get("complete") is not True or not isinstance(rows, dict):
            raise ValueError("incomplete golden receipt")
        return sorted(f"{row}/{case}" for row, record in rows.items() for case in record["diffs"]), []
    except (OSError, ValueError, KeyError, TypeError):
        return [], ["case receipt unavailable or incomplete"]


def execute(phase: str, command: list[str], private: Path, receipt: Path | None,
            *, cwd: Path = ROOT, env: dict | None = None) -> dict:
    started = time.monotonic()
    error = []
    try:
        with (private / f"{phase.replace('/', '-')}.log").open("w", encoding="utf-8") as log:
            code = subprocess.run(command, cwd=cwd, env=env, stdout=log, stderr=subprocess.STDOUT).returncode
    except OSError as failure:
        code, error = 1, [f"command could not start ({type(failure).__name__})"]
    ids, diagnostics = case_ids(phase, receipt)
    result = {"phase": phase, "exit_code": code, "seconds": round(time.monotonic() - started, 3),
              "failed_cases": ids, "diagnostic_errors": error + diagnostics}
    print(json.dumps(result), flush=True)
    return result


def write_summary(directory: Path, records: list[dict]) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    summary = {"schema": 1, "phases": records, "complete": all(type(row["exit_code"]) is int for row in records),
               "failed": [row["phase"] for row in records if row["exit_code"]]}
    temporary = directory / "summary.tmp"
    temporary.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
    temporary.replace(directory / "summary.json")


def publish(plan: dict, public: Path, job_summary: Path | None, only: str = "all") -> None:
    """Present the required golden results (the one group left)."""
    if only not in ("all", "goldens"):
        raise ValueError("unknown precheck group")
    platform = "windows" if os.name == "nt" else "linux"
    groups = []
    for name, wanted, gating in (("goldens", plan[platform], True),):
        if not wanted:
            continue
        try:
            value = json.loads((public / name / "summary.json").read_text(encoding="utf-8"))
            if (not isinstance(value, dict) or type(value.get("schema")) is not int or value["schema"] != 1
                    or not isinstance(value.get("phases"), list)):
                raise ValueError("invalid summary")
            phases = [{key: row[key] for key in ("phase", "exit_code", "seconds", "failed_cases", "diagnostic_errors")}
                      for row in value["phases"]]
            for row in phases:
                if (not isinstance(row["phase"], str) or row["exit_code"] is not None and type(row["exit_code"]) is not int
                        or row["seconds"] is not None and (type(row["seconds"]) not in (int, float) or not math.isfinite(row["seconds"]))
                        or any(not isinstance(row[key], list) or any(not isinstance(item, str) for item in row[key])
                               for key in ("failed_cases", "diagnostic_errors"))):
                    raise ValueError("invalid phase record")
        except (OSError, ValueError, KeyError, TypeError, OverflowError):
            phases = [{"phase": name, "exit_code": None, "seconds": None, "failed_cases": [],
                       "diagnostic_errors": ["precheck did not produce a summary; inspect its setup steps"]}]
        groups.append({"name": name, "gating": gating, "phases": phases})
    public.mkdir(parents=True, exist_ok=True)
    (public / "report.json").write_text(json.dumps({"schema": 1, "groups": groups}, indent=2) + "\n", encoding="utf-8")
    if job_summary is None or not groups:
        return
    safe = lambda value: html.escape(str(value)).replace("`", "&#96;").replace("|", "\\|").replace("\r", " ").replace("\n", " ")
    lines = ["## PR parity prechecks", ""]
    for group in groups:
        lines += ["### Golden replay (required)", "", "| Phase | Result | Case ID |", "| --- | --- | --- |"]
        for row in group["phases"]:
            code = row["exit_code"]
            result = "not run" if code is None else ("passed" if code == 0 else f"exit {code}")
            ids = row["failed_cases"] or (["unavailable"] if code != 0 else ["none"])
            lines += [f"| {safe(row['phase'])} | {result} | {safe(case)} |" for case in ids]
        lines.append("")
    with job_summary.open("a", encoding="utf-8") as output:
        output.write("\n".join(lines) + "\n")


def run(plan: dict, candidate: Path, private: Path, public: Path, only="all") -> int:
    if only not in ("all", "goldens"):
        raise ValueError("unknown precheck group")
    private.mkdir(parents=True, exist_ok=False)
    platform = "windows" if os.name == "nt" else "linux"
    fixture_rows = [row for row in plan[platform] if row in POSTGRES_ROWS]
    direct = [row for row in plan[platform] if row not in fixture_rows]
    recipes = {row: row_commands(row, candidate, private) for row in plan[platform]}
    phases = [phase for row in direct for phase, _, _ in recipes[row]]
    if fixture_rows:
        phases += ["golden-lease-check", "golden-postgres", *[phase for row in fixture_rows for phase, _, _ in recipes[row]],
                   "golden-postgres-cleanup"]
    records = [{"phase": phase, "exit_code": None, "seconds": None, "failed_cases": [],
                "diagnostic_errors": ["phase not started"]} for phase in phases]
    by_name = {row["phase"]: row for row in records}
    write_summary(public, records)

    def stage(phase, command, receipt=None, **kwargs):
        by_name[phase]["diagnostic_errors"] = []
        write_summary(public, records)
        result = execute(phase, command, private, receipt, **kwargs)
        by_name[phase].update(result)
        write_summary(public, records)
        return result["exit_code"]

    def rows(selected, env=None):
        for row in selected:
            for phase, command, receipt in recipes[row]:
                stage(phase, command, receipt, env=env)

    rows(direct)
    if fixture_rows:
        if stage("golden-lease-check", lease_check_command(candidate)):
            return 1
        setup, cleanup = by_name["golden-postgres"], by_name["golden-postgres-cleanup"]
        setup["diagnostic_errors"] = []
        started, cleanup_started = time.monotonic(), None
        try:
            with golden_postgres(private, candidate) as env:
                setup.update(exit_code=0, seconds=round(time.monotonic() - started, 3))
                write_summary(public, records)
                rows(fixture_rows, env)
                cleanup_started = time.monotonic()
        except Exception as error:
            if setup["exit_code"] is None:
                setup.update(exit_code=1, seconds=round(time.monotonic() - started, 3),
                             diagnostic_errors=[f"owned PostgreSQL setup failed ({type(error).__name__})"])
            else:
                cleanup.update(exit_code=1, seconds=None,
                               diagnostic_errors=[f"owned PostgreSQL scope failed ({type(error).__name__})"])
        else:
            cleanup.update(exit_code=0, seconds=round(time.monotonic() - cleanup_started, 3), diagnostic_errors=[])
        write_summary(public, records)
    write_summary(public, records)
    return int(any(row["exit_code"] != 0 for row in records))


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--plan-json", required=True)
    parser.add_argument("--candidate", type=Path)
    parser.add_argument("--private", type=Path)
    parser.add_argument("--public", type=Path, required=True)
    parser.add_argument("--only", choices=("all", "goldens"), default="all")
    parser.add_argument("--publish", action="store_true")
    parser.add_argument("--job-summary", type=Path)
    options = parser.parse_args(argv)
    try:
        plan = plan_value(options.plan_json)
    except (ValueError, TypeError) as error:
        parser.error(str(error))
    if options.publish:
        publish(plan, options.public.resolve(), options.job_summary, options.only)
        return 0
    if options.candidate is None or options.private is None:
        parser.error("execution requires --candidate and --private")
    candidate = options.candidate.resolve(strict=True)
    return run(plan, candidate, options.private.resolve(), options.public.resolve(), options.only)


if __name__ == "__main__":
    raise SystemExit(main())
