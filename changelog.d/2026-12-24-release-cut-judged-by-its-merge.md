### Fixed (2026-12-24 — a release cut that shares pull requests with the open batch is no longer refused) [#2544]

- `python ops/integrate.py build` left out a release cut that had folded every changelog fragment, naming fragments it had folded, when the cut and the open batch had each merged the same pull requests. It now lists the fragments in the tree the merge writes, and still leaves out a cut whose merge keeps one. In a `--stacked` build the message names the open batch and says that merging master forward helps once that batch has landed.
