"""Run a CPU profile step through the guest's configured suite lease."""
import os
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from tests import suite_lock  # noqa: E402


def checked_step(command, environ):
    directory = suite_lock.lock_dir(environ)
    name = suite_lock.lease_name(environ, directory)
    if not name.startswith("full-suite@") or name != environ.get("GUEST_LEASE"):
        raise SystemExit("Confirm the registered guest suite lease before profiling.")
    # Explicitly select the suite directory even if the general lease directory differs.
    env = dict(environ, PSEUDOLIFE_SUITE_LOCK_DIR=str(directory.resolve()),
               PSEUDOLIFE_SUITE_LEASE=name)
    return ["pseudolife-mcp", "lease", "check", name, "--", *command], env


if __name__ == "__main__":
    if len(sys.argv) < 2:
        raise SystemExit("Expected a command to run under the suite lease.")
    argv, env = checked_step(sys.argv[1:], os.environ)
    os.execvpe(argv[0], argv, env)
