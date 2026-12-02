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
