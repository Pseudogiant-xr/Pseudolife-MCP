### Fixed (2026-12-02 — update and installer refusals no longer send you to the retired Python engine) [#2100]
- Several `pseudolife-mcp update` and installer refusals told you to run
  `pseudolife-mcp update --engine python --checkout <repo>`, which a current
  checkout refuses because the Python daemon image is retired. Each now names
  a route that runs today:
  - A checkout whose engine selection disagrees with the host names
    `--engine rust --checkout <that checkout>`.
  - A host whose Rust daemon a checkout deploy selected, given a release-mode
    option (`--tag`, `--reinstall`, `--allow-downgrade`, `--env-file`), names
    `pseudolife-mcp update --checkout <its checkout>` without them. The
    installer's refusal for such a host names the same update and says the
    installer does not take it over.
  - `--shadow` without an engine names the start
    (`--engine rust --shadow --checkout <repo>`) and the removal
    (`--engine python --shadow --checkout <repo>`, which still runs).
  - Starting a shadow on a host that already runs the Rust daemon says there
    is nothing to shadow instead of naming a switch back to Python.
  - The bearer handover hint for a Python daemon without a bearer names
    `--tag 0.25.1`, the last release that publishes the Python image, in
    place of a newer release whose Python image does not exist. A failed pull
    of a Python image from 0.26.0 or later says so and names the same tag.
  - The installer's warning when it cannot record a Python engine choice no
    longer suggests `--engine python`.
- What `update` and the installers accept and refuse is unchanged.
