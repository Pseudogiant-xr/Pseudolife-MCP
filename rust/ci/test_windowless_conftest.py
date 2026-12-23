"""Every Python entry point under rust/ installs tests/windowless_children.py,
so on Windows the console children of a run that has no console open no
window on a developer's desktop: the conftest for pytest runs, and the three
harnesses that also run as scripts. The conftest also scrubs passwords from
every report."""

import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
ENTRY_POINTS = ("rust/conftest.py", "rust/cli_harness/__main__.py", "rust/daemon/harness/run.py",
                "rust/extractor_harness/run.py")


@pytest.mark.parametrize("entry", ENTRY_POINTS)
def test_the_entry_point_installs_the_windowless_children_helper(entry):
    source = (ROOT / entry).read_text(encoding="utf-8")
    assert '"tests" / "windowless_children.py"))["install"]()' in source, entry
    assert (ROOT / "tests" / "windowless_children.py").is_file()


def test_the_helper_is_installed_in_this_run():
    # Off Windows install() leaves Popen alone; on Windows it marks it.
    marked = getattr(subprocess.Popen, "_pseudolife_windowless_children", False)
    assert marked is (os.name == "nt")


@pytest.mark.skipif(os.name == "nt", reason="the hooks are the same everywhere; one platform proves them")
def test_the_conftest_keeps_passwords_out_of_a_failure_report(tmp_path):
    """#1726: a failing harness test does not print the address of its test
    database. The frame below is not the harness's own, as psycopg's connect
    is not. The run without the conftest must print it, or this proves
    nothing."""
    secret = "Synthetic-1726-pw"
    (tmp_path / "pytest.ini").write_text("[pytest]\n", encoding="utf-8")
    (tmp_path / "test_leak.py").write_text(
        "import os\n\n\n"
        "def connect(conninfo, **kwargs):\n    raise OSError('refused')\n\n\n"
        "def test_leak():\n    connect(os.environ['LEAK'])\n", encoding="utf-8")

    def output(*plugin):
        env = {k: v for k, v in os.environ.items() if not k.startswith("PYTEST_")}
        env.update(LEAK=f"postgresql://pseudolife_test:{secret}@127.0.0.1:1/x", HOME=str(tmp_path),
                   PYTHONPATH=os.pathsep.join((str(ROOT / "rust"), str(ROOT))))
        run = subprocess.run([sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", *plugin,
                              "-c", str(tmp_path / "pytest.ini"), str(tmp_path / "test_leak.py")],
                             cwd=tmp_path, env=env, capture_output=True, text=True, timeout=120)
        assert run.returncode == 1 and "refused" in run.stdout, run.stdout + run.stderr
        return run.stdout + run.stderr

    assert secret in output()
    assert secret not in output("-p", "conftest")
