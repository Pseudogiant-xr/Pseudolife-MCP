# Embedding backbone v25 migration — operator runbook

A bank created before release 0.11.0 still stores its embeddings as
`vector(384)` (`all-MiniLM-L6-v2`, schema v24 or earlier). Since v25 every
embedding column is `vector(1024)` (`Qwen/Qwen3-Embedding-0.6B`), and the
daemon refuses to start against a 384-d bank rather than half-migrate it.

The re-embedding step that moves such a bank to v25 runs on the frozen
Python package, which has been deleted from this tree, so its script is gone here.
It is kept, with its step-by-step procedure (backup, stop, dry-run, apply, deploy, verify,
rollback), at the `v0.23.1` tag:

- the runbook:
  <https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/v0.23.1/docs/runbooks/embedding-v25-migration.md>
- the script it runs, `ops/migrate_embeddings.py`:
  <https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/v0.23.1/ops/migrate_embeddings.py>

Follow that procedure from a checkout of `v0.23.1` (`git checkout v0.23.1`
in a clone of this repository, with that release's Python environment).
Once the bank reports schema v25 or later, carry on with the ordinary
upgrade from v0.23.1 to the current release; every schema migration after
v25 is additive and runs at daemon start.

A fresh install, or any bank created by 0.11.0 or later, needs none of this.
