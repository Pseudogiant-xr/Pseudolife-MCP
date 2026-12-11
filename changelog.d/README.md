# Changelog fragments

Add your change's CHANGELOG entry here as one file, not by editing
`CHANGELOG.md`. Parallel pull requests then stop conflicting on the same lines.

- **Name:** `YYYY-MM-DD-short-slug.md`, using the date the change merges or
  was written, in lowercase with hyphens. For example,
  `2026-10-09-changelog-fragments.md`.
- **Content:** exactly the entry as it would sit under `## [Unreleased]`. The
  first line is `### <Added|Changed|Deprecated|Removed|Fixed|Security|Measured|Performance>
  (YYYY-MM-DD — title)`, optionally followed by ` [#NNN]`, with the same date as the file name. One or more
  `- ` bullets follow. Write one entry per file, with no `## ` release
  headers.
- **None needed:** documentation (other than the files the installer
  ships to users), test code and test data, a release cut and a pull
  request opened by a bot account (such as Dependabot) need no fragment.
  Any other change that needs none (a CI-only change, a refactor with no
  visible effect) says so in a commit message line
  `Changelog: none - <reason>`. The `guards` job in `ci.yml` fails a pull
  request that has neither (`rust/ci/pr_hygiene.py` lists exactly what
  counts as documentation and test code).
- **Release:** the version cut runs `python ops/assemble_changelog.py`. It
  folds every fragment into `## [Unreleased]`, above any entries already
  there, newest first by the file name's date (then by slug), and deletes the
  files (see the `release-procedure` skill).

`tests/test_changelog_fragments.py` checks every fragment's name and heading.
Tests that look up claims or the current schema version in the CHANGELOG
read `CHANGELOG.md` plus these fragments, so a claim is found before and
after the release folds it in.
