"""Run schema parity using CI's provisioned disposable PostgreSQL fixture.

The caller supplies the test-login environment from ``lease_ci.py`` and may
set ``CARGO_TARGET_DIR``. No PostgreSQL service is provisioned here.
``--build-only`` builds the daemon test executable and writes its path to
``--test-bin-out`` without running anything: CI builds it once per OS in the
fixtures job, and the parity shards run it with ``--no-build``. With
``--client`` it builds the client's library test executable instead, for the
client's database tests (``database_tests.py``), and hands over a copy without
debug symbols (Linux).
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path

_DATABASE_TURN_MARKER = Path.home() / ".pseudolife-mcp/locks/test-postgres.turn-enabled"
import subprocess
import sys

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
PACKAGE = "pseudolife-daemon"
CLIENT = "pseudolife-stdio"


def test_artifact(output: str, package: str = PACKAGE) -> Path:
    artifacts = []
    for line in output.splitlines():
        if not line.strip():
            continue
        message = json.loads(line)
        if message.get("reason") == "compiler-message":
            rendered = message.get("message", {}).get("rendered")
            if rendered:
                print(rendered, end="", file=sys.stderr)
        if message.get("reason") != "compiler-artifact":
            continue
        package_id = message.get("package_id", "")
        # Cargo emits a package-id URL; older Cargo uses "name version (url)".
        package_name = (package_id.rsplit("#", 1)[1].split("@", 1)[0]
                        if "#" in package_id else package_id.split(" ", 1)[0])
        if package_name != package or message.get("profile", {}).get("test") is not True:
            continue
        executable = message.get("executable")
        if executable:
            artifacts.append(Path(executable))
    if len(artifacts) != 1:
        raise ValueError(f"expected one {package} test executable, found {len(artifacts)}")
    return artifacts[0].resolve()


def build_command(package: str = PACKAGE) -> list[str]:
    """The Cargo command for ``package``'s test executable."""
    target = ["--lib"] if package == CLIENT else ["--bin", PACKAGE, "--features", "mutants"]
    return ["cargo", "test", "--locked", "--manifest-path", "Cargo.toml", "-p", package, *target,
            "--no-run", "--message-format=json", "-j", "3"]


def without_debug_symbols(binary: Path) -> Path:
    """A copy to hand over: 111 MB of 390 (23 December 2026). A panic still
    names its line."""
    copy = binary.with_name(binary.name + "-stripped")
    code = subprocess.run(["strip", "--strip-debug", "-o", str(copy), str(binary)]).returncode
    if code:
        raise ValueError(f"strip failed on the client test executable (exit {code})")
    return copy


def main(argv: list[str] | None = None) -> int:
    # No abbreviations: a shortened flag must not select a recording mode.
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--out", type=Path, help="schema evidence JSON path (required unless --build-only)")
    parser.add_argument("--build-only", action="store_true",
                        help="build the daemon test executable and write its path to --test-bin-out")
    parser.add_argument("--client", action="store_true",
                        help="with --build-only: the client's library test executable, not the daemon's")
    parser.add_argument("--no-build", action="store_true", help="use an existing daemon test executable")
    parser.add_argument("--rust-test-bin", type=Path, help="test executable required with --no-build")
    parser.add_argument("--test-bin-out", type=Path, help="write the selected executable path for another parity step")
    parser.add_argument("--record-goldens", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--record-candidate", action="store_true",
                        help="re-record schema-startup.json from the Rust candidate (candidate_record.py): a dry "
                             "run that exits 1 if anything would change, unless --write")
    parser.add_argument("--write", action="store_true", help="with --record-candidate: write the changed and new cases")
    args = parser.parse_args(argv)
    # Retired modes refuse first: before the database turn and any check.
    if args.record_goldens:
        import candidate_record
        parser.error(candidate_record.RECORD_GOLDENS_RETIRED)
    if _DATABASE_TURN_MARKER.exists():
        _turn_sys = __import__("sys")
        _turn_root = str(__import__("pathlib").Path(__file__).resolve().parents[3])
        _turn_sys.path.insert(0, _turn_root)
        try:
            from rust.harness_support.database_turn import require_turn

            require_turn(holder="standalone database harness", contain=True)
        finally:
            _turn_sys.path.remove(_turn_root)
    if args.write and not args.record_candidate:
        parser.error("--write needs --record-candidate")
    if args.record_candidate:
        import candidate_record
        why = candidate_record.refuse_mutant_environment()
        if why:
            # Before the checks and the build, not only in the child.
            parser.error(why)
    if args.no_build != (args.rust_test_bin is not None):
        parser.error("--no-build and --rust-test-bin must be supplied together")
    if args.build_only and (args.no_build or args.out or args.record_candidate
                            or not args.test_bin_out):
        parser.error("--build-only takes only --test-bin-out and --client")
    if args.client and not args.build_only:
        parser.error("--client needs --build-only")
    if not args.build_only and args.out is None:
        parser.error("--out is required")

    env = dict(os.environ, PL_HARNESS_SLICE="pgs")
    env["PYTHONPATH"] = str(REPO) + (os.pathsep + env["PYTHONPATH"] if env.get("PYTHONPATH") else "")
    try:
        checks = [] if args.build_only else [
            [sys.executable, str(HERE / "gen_schema_sql.py"), "--check"],
            [sys.executable, "-m", "unittest", "discover", "-s", str(HERE),
             "-p", "test_schema_*.py"],
        ]
        for command in checks:
            code = subprocess.run(command, cwd=REPO, env=env).returncode
            if code:
                return code

        if args.no_build:
            binary = args.rust_test_bin.resolve()
        else:
            package = CLIENT if args.client else PACKAGE
            build = subprocess.run(
                build_command(package),
                cwd=REPO / "rust", env=env, stdout=subprocess.PIPE, text=True, encoding="utf-8",
            )
            if build.returncode:
                # Keep Cargo's failure code, including when the JSON stream is partial.
                for line in build.stdout.splitlines():
                    try:
                        message = json.loads(line)
                    except ValueError:
                        continue
                    rendered = message.get("message", {}).get("rendered")
                    if rendered:
                        print(rendered, end="", file=sys.stderr)
                return build.returncode
            binary = test_artifact(build.stdout, package)
        if not binary.is_file():
            raise ValueError("the test executable does not exist")
        if args.client:
            binary = without_debug_symbols(binary)
        if args.test_bin_out:
            handoff = args.test_bin_out.resolve()
            handoff.parent.mkdir(parents=True, exist_ok=True)
            handoff.write_text(str(binary) + "\n", encoding="utf-8")
        if args.build_only:
            return 0

        output = args.out.resolve()
        output.parent.mkdir(parents=True, exist_ok=True)
        command = [sys.executable, str(HERE / "schema_cases.py"), "--rust-test-bin", str(binary),
                   "--all-versions", "--out", str(output)]
        if args.record_candidate:
            # The golden's cases only; check the written golden afterwards.
            command.append("--record-candidate")
            if args.write:
                command.append("--write")
        else:
            command.extend(["--refusals", "--mutants", "--check-goldens"])
        return subprocess.run(command, cwd=REPO, env=env).returncode
    except ValueError as exc:
        print(f"schema CI refused: {exc}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"schema CI could not run ({type(exc).__name__})", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
