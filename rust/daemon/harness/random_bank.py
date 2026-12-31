"""Run the random bank test (rust/daemon/src/dream/random_bank_tests.rs) for longer.

CI runs a few fixed seeds of it with the identity checks (startup_ci.py). This
runs any seeds, on a disposable bank of its own:

    python rust/daemon/harness/random_bank.py --seeds 1000..100000 --seconds 3600

The run prints each seed before it starts it, ``known #<issue>`` for a fault
that has an issue and ``NEW`` with the shortest sequence for one that has none.
It exits non-zero after a NEW one. ``--seeds 1234..1235`` runs one seed again.
Set the test login as for startup_ci.py.
"""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from schema_ci import build_command, test_artifact
from startup_ci import RANDOM_BANK_TEST, REPO, shadow_fixture

# A run may still shrink a fault when its time is up.
GRACE_S = 300


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seeds", required=True, help="<first>..<end>, the end not included")
    parser.add_argument("--seconds", type=int, default=600, help="start no new seed after this time")
    parser.add_argument("--rust-test-bin", type=Path, help="a built daemon test executable (default: build one)")
    args = parser.parse_args(argv)
    os.environ["PL_HARNESS_SLICE"] = "pgs"
    import pgdisposable as pg

    if args.rust_test_bin:
        binary = args.rust_test_bin.resolve()
    else:
        build = subprocess.run(build_command(), cwd=REPO / "rust", stdout=subprocess.PIPE,
                               text=True, encoding="utf-8")
        binary = test_artifact(build.stdout)
    # libtest passes when the name matches no test at all.
    listed = subprocess.run([str(binary), "--ignored", "--exact", RANDOM_BANK_TEST, "--list"],
                            capture_output=True, text=True).stdout
    if f"{RANDOM_BANK_TEST}: test" not in listed.splitlines():
        print(f"{binary} does not hold {RANDOM_BANK_TEST}: build it from this checkout", file=sys.stderr)
        return 2
    name = pg.name(pg.PREFIX + "identity_" + str(time.time_ns()))
    dsn = pg.create(name)
    try:
        with tempfile.TemporaryDirectory(prefix="pl-pgs-random-") as scratch:
            env = dict(os.environ, PL_BANK_IDENTITY_TEST_DSN=dsn, PL_BANK_SEEDS=args.seeds,
                       PL_BANK_SECONDS=str(args.seconds), **shadow_fixture(Path(scratch)))
            env.pop("PSEUDOLIFE_DAEMON_MUTANT", None)
            return subprocess.run([str(binary), "--ignored", "--exact", RANDOM_BANK_TEST, "--nocapture"],
                                  cwd=REPO, env=env, timeout=args.seconds + GRACE_S).returncode
    finally:
        pg.drop(name)


if __name__ == "__main__":
    sys.exit(main())
