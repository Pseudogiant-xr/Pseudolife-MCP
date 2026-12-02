### Changed (2026-12-02 — CodeQL scans batches, master and weekly instead of every pull request push)

- **CodeQL code scanning moves from GitHub's default setup to a workflow**
  (`.github/workflows/codeql.yml`). It runs the same four analyses
  (actions, JavaScript/TypeScript, Rust, Python), each with default setup's
  build mode and category, so existing alerts carry over. It now runs on
  integration batches, the master push that merges one, weekly on master
  and by hand. Ordinary pull requests are no longer analysed on every push;
  their changes are analysed in the batch that lands them, which saves four
  hosted jobs per push. The Python analysis leaves out the frozen
  `pseudolife_memory/` package. Default setup has to be switched off in the
  repository settings for the workflow's uploads to be accepted.
