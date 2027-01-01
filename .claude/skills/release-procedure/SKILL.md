---
name: release-procedure
description: Use when cutting a release or publishing anything to a public surface — GitHub release, the GHCR container images, or the Claude Code plugin marketplace (PyPI and the MCP registry are frozen at 0.27.0, the last wheel). Covers the docs currency pass, the six-file version cut, the release workflow and its one approval, and verification.
---

# Release / publish procedure (three live public surfaces)

GitHub releases (the native archives and the readiness marker), the GHCR
container images, and the Claude Code plugin marketplace
(`.claude-plugin/marketplace.json` + `plugin/` — served straight from
master, no publish step; users pull via `/plugin marketplace update`) all
serve from this repo; a release touches them in this order (first done
2026-07-16, v0.8.0; GHCR images added 2026-08-14). PyPI and the MCP
registry stay frozen at 0.27.0, the last wheel (maintainer ruling,
30 November 2026): no release publishes to either.

0. **Docs currency pass before the cut** — three checks, and (a) is the one
   that gets skipped because nothing fails when you miss it.

   **(a) Absence — is the new behavior documented at all?** List the
   behavior changes since the last tag (`git log vN.N.N..HEAD`, the
   CHANGELOG's `[Unreleased]` plus the pending `changelog.d/` fragments) and
   ask of each: *which user-facing page
   describes this?* A capability with no guide entry contradicts nothing,
   so no guard test and no re-verify pass will ever surface it — only this
   question will. Schema v16–v18 shipped undocumented exactly this way, and
   0.10.0's headline extraction change lived in the CHANGELOG alone until
   it was caught by hand at the release gate. A CHANGELOG entry is a record
   of a change, not documentation of a behavior. Corollary: never exclude a
   file from this pass on the strength of an earlier read that was looking
   for something else — a narrow check does not justify a broad exclusion.

   **(b) Contradiction — do the existing claims still hold?** The guard
   tests pin numbers (schema, identifiers), but *framing* drifts silently:
   the 2026-07-16 pass found 15 stale claims the guards can't see.
   Re-verify the drift-prone claim classes against code before any release:
   what's bundled/default (extractor model + size, embedding weights),
   the transport story (HTTP-first; shim = host-process only), lifecycle
   ownership (episodes are daemon-owned; briefing is the only hook),
   tool count/tiers and the hidden-tools-need-expand rule, shipped config
   defaults (surprise gate is permissive), image/install sizes, and any
   "can't / doesn't / no X" absolute — those age worst. **Translated front
   doors** (`docs/i18n/README.{zh,ja,ko,pt-br,es}.md`): if the narrative or
   quickstart in `docs/i18n/README.source.md` changed, bump its
   `i18n-source` version and re-run the translation subagents — the guard
   (`tests/test_i18n_readme.py`) pins code blocks + sync markers but cannot
   read prose. Surfaces: README,
   **docs/guide/*.md** (the user-facing guide pages the 2026-07-16
   restructure moved the README's deep material into — configuration,
   retrieval, dreaming, episodes, memory-model, benchmarks; they carry the
   same drift-prone claims the README used to),
   CONTRIBUTING, SECURITY, evals/README, examples/ (CLAUDE.memory.md is
   injected into user CLAUDE.md / AGENTS.md files — its tool surface must match exactly),
   docs/runbooks, ops/.env.example comments. The README was the PyPI
   description; PyPI stays at 0.27.0, so README fixes no longer reach it.

   **(c) Setup — does any change since the last tag leave the user a manual
   step?** For each behavior change, ask what a user must do by hand after
   `pseudolife-mcp update` or a fresh install: a config edit, a login, a
   serve, a command to run once. If the answer is anything, the release
   waits until the installer or update does it (CLAUDE.md, "Install and
   update experience"). The 2026-10-04 passkey and test-login changes held
   the release after 0.16.1 this way.

1. **First fold the changelog fragments**: `python ops/assemble_changelog.py`
   moves every `changelog.d/*.md` entry into `## [Unreleased]` (newest first)
   and deletes the fragment files. Review the folded section, then commit it
   with the cut. Fragments landed since 2026-10-09 exist only there until this
   runs.

   **Version cut touches six files together**: the CHANGELOG (`## [N.N.N]`
   header over `[Unreleased]` — one fragile line; the tag↔section guard test
   exists because an adjacent edit once deleted it silently), the daemon
   image tag in `ops/docker-compose.yml`, the PostgreSQL image tag in
   `ops/docker-compose.ghcr.yml` and in the stack-manager file
   `ops/docker-compose.stack.yml` (`pseudolife-pg:18-N.N.N`, written
   literally in both, because `pseudolife-mcp update` renders the files an
   earlier release left under the new release's environment and a stack's
   stale `PSEUDOLIFE_IMAGE_TAG` must not move its bank back), the Rust daemon
   image's default tag in the stack-manager file
   (`${PSEUDOLIFE_IMAGE_TAG:-N.N.N}`: that image is published under its
   release version only),
   `plugin/release.json` (pinned to the release version by
   `tests/test_plugin_packaging.py`; the release the hooks report for the
   version handshake. `plugin/.claude-plugin/plugin.json` carries no
   version: Claude Code keys its cache by it, and the marketplace ships the
   plugin from every master commit), and
   `docs/atlas/atlas.json` `meta` (pinned by `tests/test_atlas_currency.py`;
   re-verify the map's claims, don't just renumber it — update
   `meta.verified` to the date you actually checked). The
   `ops/docker-compose.yml` daemon image tag, the GHCR overlay's and the
   stack file's PostgreSQL tags and the stack file's default tag are also
   pinned locally by
   `tests/test_plugin_packaging.py::test_compose_image_tags_match_the_native_release`
   (issue #185) — run it as part of the cut, before tagging, so a missed
   field fails in the suite rather than mid-CI.

   The release version's home is `[package] version` in
   `rust/shim/Cargo.toml`; before tagging, run
   `python rust/ci/release_version.py check --tag v<version>`, which names
   any version field the cut missed. `pyproject.toml` carries no version
   since the package's deletion (3 December 2026), and `server.json` went
   with it.

   **The same PR also bumps the native crates** (#751 did it for 0.18.1): the
   `version` in `rust/shim/Cargo.toml` and in `rust/daemon/Cargo.toml`
   (the Rust daemon's `/health` version), the `pseudolife-stdio` and
   `pseudolife-daemon` entries in `rust/Cargo.lock`, `PACKAGE_VERSION` in
   `rust/shim/src/lifecycle.rs`, and the version literals in
   `rust/shim/tests/auth_lifecycle_http.rs`
   Without the daemon's,
   `tests/test_plugin_packaging.py::test_the_native_crates_report_the_release_version`
   fails.

   **Keep the cut to the release.** Since the Python freeze nothing in CI
   compares the cut with the old Python release (the parity jobs replay
   goldens, which carry no version), so the cut no longer has to be
   version-only; keep unrelated fixes in their own PRs all the same, so
   the cut's review is the release. `ops/integrate.py build` batches a cut
   alone, because the release is tagged at the batch's merge: anything
   beside the cut would ship without being in the notes the cut folded. For
   the same reason `build` leaves out a cut that would leave a changelog
   fragment unfolded on the batch head (one that landed on master after the
   fold, or one the cut adds), saying so: merge master forward, run
   `python ops/assemble_changelog.py` again and rerun the pinned tests.
   Tag `vN.N.N` at the exact commit the artifacts build from.
2. **No wheel since 0.27.0.** No release builds, inspects or uploads a
   wheel or sdist, and PyPI stays at 0.27.0. A 0.27.1 bridge wheel, if one is
   ever needed, is the maintainer's decision and needs its own workflow
   change: the `pypi` environment and PyPI's Trusted Publisher are kept for
   it, but no workflow names that environment.
2a. **Attach benchmark evidence to this product release.** Before publishing,
   compare `tests/test_eval_evidence.py` at the candidate tag with the tag of
   the last completed product release. The release needs one
   `eval-rows-<sha256>.jsonl` for each distinct `raw_rows_sha256` on an added
   or revised claim.

   Attach a required file only from a copy that passes the publication check
   and hashes to the committed value. Then list the draft's assets and
   download each required file fresh, retrying a failed download once. Publish
   only when the draft's `eval-rows-*` assets are exactly the required set,
   even when that set is empty, and every fresh download passes the
   publication check and matches the SHA-256 in its name and in its claim.

   In any other state, stop and give the maintainer the list: required,
   present, missing, surplus, failed. Do not delete, replace or reuse a draft
   asset, and do not withdraw a claim, yourself. The maintainer repairs the
   draft, or withdraws or remeasures the claim as `evals/README.md` says, and
   this step then starts again from the top. Never cut a data-only release.
3. **The release workflow and its one approval**: publishing the GitHub
   release triggers `.github/workflows/release.yml`. The `guards` job checks
   the tag against the release version and every version field
   (`release_version.py check --tag`), and checks that both native crate
   versions match, before anything builds (issue #185). The native jobs then
   build, verify and attach the five native CLI archives, the Compose bundle
   and `SHA256SUMS` to the release, while `rust-image-build` and
   `rust-image-build-arm64` each build a native Rust daemon archive.
   Only after that attachment and both builds succeed does the `approve` job ask for approval in the protected `release`
   environment: the maintainer approves a release whose archives are already
   public, and nothing after it publishes without that click. The approval
   releases the PostgreSQL and Rust daemon images (`images`, `rust-image`),
   and `release-ready` attaches `RELEASE-READY.json`, which native GitHub
   discovery waits for, only after the attachment, the approval and both
   image jobs succeed. A failed native build, attachment or Rust image build
   stops the release before the approval is asked for. The `release` environment must exist
   with required reviewers, and deployments limited to release tags, before
   any run names it: GitHub creates a missing environment unprotected. The
   `approve` job's first step then fails it, because it refuses a run whose
   review history holds no approval of the `release` environment, so
   nothing after it publishes; add the reviewer, re-run the failed jobs and
   approve them.
4. **MCP registry — frozen.** The listing stays at 0.27.0, the last PyPI
   package it points at; marking it deprecated with a pointer to the native
   install is separate work. No release job publishes to the registry; do
   not run `mcp-publisher` for a release.
5. **GHCR images — automated.** After approval, the two PostgreSQL
   builds probe the native amd64 and arm64 images against the shared
   `ops/pg-image-identity.json` baseline. Each probes the previous image
   where that platform exists. A different OS release, C or ICU library
   or PostgreSQL major requires the bank migration in #2225. The `images`
   job publishes both manifests under one index at
   `ghcr.io/pseudogiant-xr/pseudolife-pg:{18,18-<version>}`.
   Since 0.26.0 no release
   publishes the retired Python daemon image
   `ghcr.io/pseudogiant-xr/pseudolife-daemon` (its earlier tags stay, and
   legacy bank imports run the archived 0.23.1 image by digest), so do not
   look for it. One-time after the FIRST release that runs the job: flip the
   package to public in its GHCR package settings, or pulls fail with
   "denied". Verify:
   `docker manifest inspect ghcr.io/pseudogiant-xr/pseudolife-pg:18-<version>`.

   **Rust artifacts.** Every release publishes the separate
   `pseudolife-daemon-rust:<version>` image, downstream of the human-approved
   `approve` job (the native archives come before it); no repository
   variable gates it. Both native builds precede approval, and
   `rust-image` publishes one index referencing both checked manifests (`rust/ci/release_image.py`). Since 0.23.0 the Rust daemon is the default Docker
   engine: with the image published, install and
   release-mode `pseudolife-mcp update` select it and move a host still on
   the retired Python daemon to it (release mode refuses `--engine python`).
   If the image job fails, no readiness marker is attached,
   so the native client's unpinned update and check report nothing newer and
   a daemon with the readiness rule gives no notice; `--tag <version>`
   still reaches the release, where the
   update of a Python host refuses before anything changes and `--engine rust` stops at its
   `docker pull` with nothing changed. The Rust image gets only the explicit version
   tag; the workflow pushes no `latest` for it.
   The five native CLI archives, `SHA256SUMS` and
   `pseudolife-compose-<version>.tar.gz` attach to the release after
   `guards` passes, ahead of the approval. The installers download the
   archive for their host.

   After the run, use `gh release view v<version> --json assets` to check that
   the five native CLI archives, Compose bundle, `SHA256SUMS` and
   `RELEASE-READY.json` each appear once with state `uploaded` and a positive
   size. Use `gh release download v<version> --pattern RELEASE-READY.json` to
   verify the marker's version and commit match the tag. Check that
   `platforms` lists `linux/amd64` and `linux/arm64`. For each version tag,
   compare the marker digest to the index digest from
   `docker buildx imagetools inspect <image>` and check for both runnable
   platforms. Verify the PostgreSQL `18` alias names the same index.
   The `images` and `rust-image` jobs must both succeed: if either fails, no
   marker is attached, and native clients and daemons never learn of the
   release. The build-only dispatch verifies the archive bundle and skips the
   marker job.

   Verify a published image with
   `docker manifest inspect ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:<version>`
   and flip its GHCR package to public after the first release that runs
   the job, as for the PostgreSQL image.

   Run the build-only `release.yml` workflow dispatch on the candidate
   first. The native build and bundle jobs must compile and execute the
   version command for each unpacked target binary and verify the complete
   Compose and checksum artifact. The native matrix checks the crate
   versions. Dispatch checks both native builds and assembles each index
   locally. Enable `prove_bank` to exchange synthetic dumps in both
   directions. Dispatch skips `guards`, approval, GHCR publication,
   GitHub asset attachment and the readiness marker. The
   build-only dispatch does not run `guards`, so the tag check
   (`release_version.py check --tag`) first runs on hosted CI at the real
   release. After an
   enabled release, inspect the Rust image digest, download the six
   archives plus `SHA256SUMS`, and verify every checksum and the archive-root
   layout in [the asset contract](../../../docs/dev/release-assets.md).
   The Rust GHCR package needs public visibility after its first approved
   push. On a release, `guards` checks native crate versions before the
   native build starts.
   If native asset attachment stops after a partial upload, rerun the
   asset publication job with the same complete artifact. It requires the
   exact file set and checksums, downloads and verifies already published
   assets (including `SHA256SUMS`), and uploads only missing ones. It never
   replaces existing bytes; investigate a mismatch before publication.
   Use "Re-run failed jobs" to reuse the successful build outputs. Never use
   "Re-run all jobs": rebuilt archives need not be byte-identical, so the
   attachment refuses the new `SHA256SUMS` and the approval, images and
   marker cannot follow until the attached assets are deleted. Asset and
   marker publication verifies any existing intended bytes and uploads only
   missing assets. A differing existing marker requires a maintainer decision
   before any removal. If the marker job fails in a way a re-run cannot clear
   (it runs the tagged commit's own script, so a fault in it repeats), the
   maintainer chooses between attaching a hand-built `RELEASE-READY.json` with
   `gh release upload` after checking the two images by hand, and cutting a
   patch release. If approval is declined, no image publishes, the marker
   stays absent and native GitHub discovery withholds the release; explicit
   tags still reach the attached archives. To abandon a version after declining approval,
   delete the GitHub release or its assets: its archives are already attached,
   so a version-pinned native client install still downloads them and daemons
   with the original GitHub rule still announce it, and while it stays GitHub's
   latest release, current native discovery sees nothing newer.
   Missing opt-in assets are a failed native publication, not permission
   to enable a fallback or change the default engine; keep installation
   and update readiness as release prerequisites.
6. **Deploy, then run the client step once.** `pseudolife-mcp update
   --clients-only` starts the updater of the runtime it was launched from,
   which is the *previous* release's. From the first release that carries
   the client hand-off onwards, that updater installs the new
   runtime and then hands the plugin, Codex and tunnel steps to it, so one
   run applies this release's client-step changes; its output says "the
   client steps after the shim continue in runtime …". When the release
   being replaced predates the hand-off (the hand-off release itself is the
   last such case), run `--clients-only` a second time from the new runtime
   (2026-10-05: 0.17.0's plugin-marketplace HTTPS move did nothing on the
   first run). Verify the release's own client-side changes after the run
   that printed the hand-off line, or after the second run.
