### Fixed (2026-12-02 — update and installer refusals no longer send you to the retired Python engine) [#2100]
- Several `pseudolife-mcp update` and installer refusals told you to run
  `pseudolife-mcp update --engine python --checkout <repo>`, which a current
  checkout refuses because the Python daemon image is retired. Each now names
  a route that runs today:
  - A checkout whose engine selection disagrees with the host names
    `--engine rust --checkout <that checkout>` (with `--allow-dirty` when the
    run had it).
  - A host whose Rust daemon a checkout deploy selected, given a release-mode
    option (`--tag`, `--reinstall`, `--allow-downgrade`, `--env-file`), names
    `pseudolife-mcp update --checkout <its checkout>` without them, or, for a
    bearer handover, its checkout form
    (`--daemon-only --allow-auth-change --env-file <its checkout>/ops/.env`).
    The installer's refusal for such a host names the same update, quoted,
    says to name the checkout that deployed it if that is another one, and
    says the installer does not take it over.
  - `--shadow` without an engine or a checkout names the start
    (`--engine rust --shadow --checkout <repo>`) and the removal
    (`--engine python --shadow --checkout <repo>`, which still runs). The
    removal without `--checkout` gets this text too, instead of being told
    to drop `--engine python`.
  - Starting a shadow on a host that already runs the Rust daemon says there
    is nothing to shadow instead of naming a switch back to Python.
  - The bearer handover hint for a Python daemon without a bearer names
    `--tag 0.25.1`, the last release that publishes the Python image, in
    place of a newer release whose Python image does not exist. For a Python
    daemon newer than that (one built from a checkout), it names the
    checkout handover from a checkout at the daemon's own version tag. A
    failed pull of a Python image newer than 0.25.1 says no release after
    0.25.1 publishes one and names that tag.
  - The installer's warning when it cannot record a Python engine choice no
    longer suggests `--engine python`.
- What `update` and the installers accept and refuse is unchanged.
