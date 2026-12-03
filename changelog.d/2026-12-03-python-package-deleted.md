### Removed (2026-12-03 — the frozen Python package is deleted)
- The `pseudolife_memory` Python package, frozen since 14 November 2026 and
  last released as the 0.27.0 wheel, is gone from the repository, with its
  packaging (`setup.py`, `server.json`, the `[project]` table of
  `pyproject.toml`, which now holds only the test configuration). The native
  client and the Rust daemon are the only engine. PyPI and the MCP Registry
  keep 0.27.0 as their last listing; nothing uploads a newer wheel.
- A source checkout no longer installs with `pip install -e .`: contributors
  install the test tooling with
  `python -m pip install -r rust/ci/requirements-tests.txt`.
- The Console's fixture dev server (`python -m pseudolife_memory.web.devserver`)
  went with the package: `npm run dev` proxies to a disposable local daemon on
  port 8770 instead (`frontend/README.md`).
- The extractor shim autostart scripts (`ops/install-shim-autostart.*`,
  `ops/install-codex-shim-autostart.*`) no longer look for an interpreter
  that imports the package (`ops/shim_python.py` is gone): the shims run
  only standard-library code, so `--python` / `-PythonExe`, else the
  `python3` / `python` (or `py -3`) on PATH, is used once it proves to be
  Python 3.10 or newer. `--native` / `-NativeExe` registers without Python.
- Removed with the package: `ops/update_clients.py` (use
  `pseudolife-mcp update --clients-only`), `ops/setup-codex-hooks.py` (the
  installers set up Codex hooks), `ops/install-autostart.ps1` (it autostarted
  the Python daemon), `ops/provision_embedding_models.py` (it provisioned the
  retired Python daemon image; the daemon image runs
  `pseudolife-daemon provision models`), and the retired shadow mode's
  comparer `rust/daemon/harness/shadow_compare.py`.
- The `Python freeze` pull-request check is retired with the package it
  guarded.
