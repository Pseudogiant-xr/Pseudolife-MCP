# Eval discipline (every bench, every published number)

Rules for running a bench and for publishing what it measured. `CLAUDE.md`
points here; each rule exists because it was broken at least once.

## Running a bench

- **Eval- or retrieval-affecting changes run `evals/regression_gate.ps1`
  before commit** when the maintainer authorizes the judged run. It measures
  Rust daemon retrieval and answer quality on the pinned slice against the
  committed Rust baseline. Exit 0 records a pass, exit 1 records a measured
  regression, and exit 2 records an incomplete or invalid run. The Rust
  baseline is committed (`results/rust-quality/regression_gate.baseline.json`),
  so report the judged gate by that exit; it is pending only while the
  maintainer has not authorized the run. Extraction and
  dream-path changes re-run `evals/ladder_sweep.py` under the same authorization.
  In the pull request's Verification section, record the judged result or the
  applicable pending status (`judged gate: pending (not authorised)` or
  `judged ladder: pending (not authorised)`). State the scope and result of
  any model-free verification separately.
- **The regression gate, extractor ladder and LongMemEval run against an
  isolated Rust daemon.** Use a checkout-built binary, a disposable test
  PostgreSQL bank and explicit model and data inputs. Record the daemon
  revision, corpus and fixture digests, serving configuration, extractor,
  answerer and judge identities, and the control arm. Keep stand-in results
  outside the quality baseline. Every GPU or hosted-model run needs the
  maintainer's explicit approval for that run.
- **Never hand-roll the GPU bench server launch.** Dot-source
  `evals/qwen_server.ps1` and call `Start-Qwen`, or `Start-Qwen -Fast` for
  throughput work whose output is never judged. The helper owns the eval
  env protocol and the config choice; the default config is the
  bit-reproducible one, and judged runs use it. Both configs bind `:1234`,
  so "something answered the probe" is not proof the right one is running;
  the helper checks and replaces. A judged run whose replicates disagree has
  drifted onto the wrong server, and `replicate.py` warns on exactly that.
  The configs and their measurements are under "Prerequisites" below.
- **A comparator defined as "current/production X" is resolved from the
  deployed config.** Grep `ops/` (launchers, compose, scheduled tasks) and
  say where you read it. Never take it from a memory record (dated at write
  time) or from whichever variant has the most baseline artifacts: the
  2026-07-26 extractor smoke nearly ran against the v1 prompt because a v1
  baseline existed and a memory said "v1 deployed", while
  `ops/install-shim-autostart.ps1` had defaulted to v2 since 07-21.
- **Every model-vs-model comparison carries a control arm whose input is
  identical across the runs.** Build the LongMemEval raw-only `rag` control
  through Rust search on turns in an independent bank with dreams off, and
  freeze its input bytes across extractor comparisons. Judge disagreements
  on identical control inputs bound the measurement noise. If the control
  inputs change, report a changed instrument and attach the input provenance
  before interpreting any effect. Report the control spread next to the
  effect. Treat deltas smaller than that spread as inconclusive.
  `evals/judge_determinism_check.py` measures the floor directly.
  `evals/analyze_extractor_comparison.py` reports it beside each paired test.

## Publishing a benchmark number

Whether a number is *right* needs a GPU and stays a human gate. Whether it
is *backed* is pure parsing, and `tests/test_eval_evidence.py` enforces it:
add a row there in the same change that adds the claim to the docs.

- Commit the summary under `evals/results/` and name it in `Claim.artifacts`.
  Set `raw_rows_sha256` on each new `Claim` to the 64 lowercase hex digits of
  the SHA-256 of the exact JSONL file you give the maintainer for the next
  product release. Keep that file out of Git.
- The maintainer keeps that file from the merge until the release that
  attaches it, because two audits found evidence missing that had lived only
  in an untracked file. A claim whose file cannot be produced at that release,
  or fails the publication check or its hash, is withdrawn (its number and its
  `Claim` row removed) or measured again as a new claim before the release is
  published. A committed `raw_rows_sha256` is never edited to match a different
  file.
- Keep the tracked transcripts that tests and gates read alongside the
  summaries of runs archived in `evals/archived-transcripts.json`.
  For a new test, commit a small synthetic fixture instead of a run transcript.
- **Name the measured engine at the claim and in the artifact.** Existing
  frozen-Python evidence keeps its original measurement and stays separate
  from Rust evidence. Publish Rust numbers only from runs against the Rust
  daemon, in a fresh artifact path tied to its revision and inputs.
- **Every bench writes a file.** `replicate.py compare` and
  `lesson_synthesis_bench.py` both took `--out` retroactively because they
  printed and forgot. New harnesses persist by default.
- **A p-value needs its own artifact**: an aggregate of means cannot justify
  a significance claim.
- **Retire numbers at the old site, not just the new one.** The retired
  0.705 came back in a CHANGELOG entry written after its retirement,
  because the retirement note lived in a different file. Mark the
  superseded number where a reader will meet it.
- **Never overwrite a canonical result file on a rerun**: tag the run and
  promote deliberately. A v2 prompt run silently rewrote `sonnet-5.json`
  while also writing its own tagged file (2026-07-21).
- **A bench-instrument migration blocks the release gate until the
  docs-currency pass lands.** The judge and the answerer are terms in every
  published accuracy, so swapping either invalidates the docs the way a
  schema bump invalidates the version tables. The 2026-08-17 Qwen3.6→3.8
  migration deferred the docs promotion, and v0.14.0 then went out with a
  README headline (cascade 0.936, since retired) that the new instrument
  scores 0.846, below its own control (#188).
- **Before promoting a claim to the README, run the headline slice under two
  independent judge families.** Determinism is not validity: the retired
  0.936 replicated at std 0.0000 three times and still did not survive a
  judge swap, because reproducibility measures the instrument's steadiness,
  not its agreement with any other instrument. A conclusion that moves when
  the judge moves is a finding about the bench, not about the memory.

## Rust quality drivers

`longmemeval_bench.py` prepares Rust search contexts with `--phase extract`,
scores the saved contexts with `--phase answer`, and reads completed results
with `--phase report`. Its default selection is all six oracle question types.
`lme_rejudge.py` scores the same recorded answers with a second judge.

`ladder_sweep.py --rung naive-rag` prepares the raw control. Model rungs take
that artifact with `--control` and run dream against a fresh bank.
`ladder_sweep.py --report` takes the raw control followed by the rung artifacts.

`regression_gate.ps1` expects a local neutral fixture from `rebuild_contexts.py`
and a measured Rust baseline. `-Establish` writes a candidate into the specified
run directory, and the maintainer commits a reviewed candidate as
`results/rust-quality/regression_gate.baseline.json`, updating the digest that
`tests/test_regression_gate_defaults.py` pins. The first one was established on
25 November 2026 on the reproducible Qwen server. The historical
`results/regression_gate.baseline.json` was measured on the Python engine and
remains frozen. The judged gate reads full entries through REST `/api/search`
(`regression_gate.py` `contexts_for`). For the compact reply an agent sees,
use the separate [MCP context check](#mcp-context-check) below.
The judged gate builds and records
every context before it starts the model server, so the GPU is held only for
answering and judging. It builds several cells at once (`-ContextWorkers`; the
default 0 sizes the pool to free memory and cores, at most eight; a larger
request is lowered to what free memory allows) and prints a line as each
cell is built.

The drivers take a checkout-built daemon, a CPU ONNX embedder and ORT library,
test PostgreSQL, and explicit model endpoints. Their `--help` lists the inputs
for each phase. Keep context and answer artifacts outside the repository until
reviewed for publication.

### MCP context check

`regression_gate_mcp.py` replays the same pinned questions, dated turns and
slot writes as the REST gate. Each question gets a new disposable bank. The
driver calls `memory_search` once over MCP with the bench source, six hits,
recency boost disabled and both verbose and explain off. Its context is the
entire returned text block, including formatting, corrections, truncation
and low-confidence or empty results. It adds no history or prompt wrapper.

For an authorised capture, set `PSEUDOLIFE_TEST_PG_HOST_PORT` to the loopback
test PostgreSQL address and `PSEUDOLIFE_TEST_PG_LOGIN_FILE` to its test login
file before starting Python. Use the gate's neutral fixture, oracle data,
checkout-built daemon, CPU ONNX export and ORT library. Keep the output
private and outside the export. Each capture uses a private directory under
`--scratch`. If that path is the export or inside it, the driver creates
the private directory under `--out` instead. The driver refuses an output
directory in the export. The daemon also inherits `TMPDIR`, `TMP` and
`TEMP`. If any points to the export or a directory inside it, capture
stops before daemon launch. Set the named variable to a writable temporary
directory outside the export and retry.

From the repository root, run the first command to capture and the
second to repeat the byte comparison offline with the same checkout and inputs.

```sh
python evals/regression_gate_mcp.py --fixture "$FIXTURE" --data "$DATA" --out "$RUN" \
  --daemon "$DAEMON" --daemon-revision "$REVISION" --onnx-dir "$ONNX_DIR" \
  --ort-library "$ORT_LIBRARY" --scratch "$SCRATCH"
python evals/regression_gate_mcp.py --fixture "$FIXTURE" --data "$DATA" --out "$RUN" --check
```

`mcp-contexts.json` records the instrument, inputs and daemon provenance,
then each question ID, confirmed writes, JSON-RPC frame and context. Exit 0
means every saved context matched the UTF-8 bytes of its reply text. A new
search can return different dates, ages or scores. This check compares the
same exchange and does not predict the bytes of a future search. Exit 2
means incomplete or invalid evidence. A failed or interrupted capture can
be retried from the beginning. An existing capture is never replaced. Use
`--check` to inspect it or a fresh directory to capture again.

This command neither starts a model server nor produces a score, baseline
candidate or REST verdict. Its output cannot resume a judged REST run.
To exercise the wire path with synthetic data only, set the same two test
PostgreSQL variables and point `MCP_GATE_TEST_DAEMON` at a daemon built with
`cargo build --manifest-path rust/Cargo.toml -p pseudolife-daemon --features harness --bin pseudolife-daemon`.
With the harness and ONNX fixture dependencies installed, run
`python -m pytest tests/test_regression_gate_mcp.py -q`. The native test
uses a tiny synthetic embedding graph and skips when that variable is unset.

## Restoring archived transcripts

The [manifest](archived-transcripts.json) lists raw Python-engine measurements
stored in this repository's history. Each entry gives the path, byte count,
SHA-256 and Git blob ID at the commit named at the top. The score summaries
and rows needed by tests and the Rust gates remain in the checkout.

From the root of a full clone, run this in PowerShell or Git Bash before
using `replicate.py` on historical runs or rerunning `prompt_lift_audit.py`:

```sh
python evals/restore_transcripts.py
```

The command reads Git blobs directly, verifies their SHA-256 hashes and
leaves the restored files untracked. Use a filesystem that supports hard
links so an interrupted write cannot expose partial rows. If the commit is missing in a shallow
clone, run `git fetch --unshallow origin` and retry. If a destination has
different contents, move it aside first. Restore the complete archive before
analysis so that replicate discovery and the audit see all historical runs.

## Deleted frozen-Python benches

The maintainer decided on 21 November 2026 which evals survive the Python
retirement: the regression gate, the extractor ladder and LongMemEval, on the
Rust drivers above, and the tau-bench plugin (`taubench_pseudolife/`). On
29 November 2026 the in-process scripts that benchmarked only the frozen
Python engine were deleted with the tests that existed only for them:
`_python_ladder_sweep.py`, `_python_lme_rejudge.py`, `_python_longmemeval_bench.py`, `_python_rebuild_contexts.py`, `_python_regression_gate.ps1`, `_python_replicate.py`, `agent_token_ledger.py`, `allocator_trim_probe.py`, `apply_entity_kinds.py`, `audit_supersessions.py`, `band_ablation.py`, `bank_dumps.py`, `beam_adapter.py`, `beam_attrib_ablation.py`, `beam_reader_sweep.py`, `beam_rejudge.py`, `bench_diffusiongemma.ps1`, `bench_store_latency.py`, `classify_entity_kinds.py`, `codex_doorbell_probe.py`, `console_snapshot_bench.py`, `contiguity_cue_split.py`, `coordination_audit_volume.py`, `coordination_bench.py`, `coordination_checkin_bench.py`, `coordination_checkin_heldout.py`, `coordination_checkin_heldout2.py`, `coordination_report.py`, `digest_sidecar_probe.py`, `distill_datagen.py`, `distill_datagen_arm1.py`, `distill_datagen_events.py`, `distill_datagen_sonnet.py`, `distractor_scale_probe.py`, `epistemic_bench.py`, `events_quantity_smoke.py`, `evlora_capacity_spot.py`, `flat_migration_smoke.py`, `forgetting_sweep_probe.py`, `gate_e4b_ft.ps1`, `gate_firing_probe.py`, `gate_window.ps1`, `graph_ablation.py`, `judge_ladder.py`, `label_heuristic_audit.py`, `ladder_replicate.py`, `lesson_synthesis_bench.py`, `live_replay_flat_ab.py`, `live_replay_judge.py`, `lme_v2_check0.py`, `lme_v2_check_fixd.py`, `lme_v2_smoke.py`, `memcot_bench.py`, `merge_detector_replay.py`, `op_probe.py`, `overnight_band_wabl.ps1`, `overnight_lme_v2.ps1`, `overnight_longmemeval.ps1`, `overnight_qat_ornith.ps1`, `overnight_replicates.ps1`, `overnight_run.ps1`, `preflight_overnight.ps1`, `quarantine_gate.py`, `quarantine_replay.py`, `queue_judge_ladder.py`, `rag_lite_rebuild.py`, `recall_cap_probe.py`, `recall_fanout_bench.py`, `refind_arm.py`, `relation_extraction_bench.py`, `relations_bench.py`, `rescore_strict_mc.py`, `retention_bench.py`, `retention_interval_eval.py`, `retrieval_pool_probe.py`, `retrieval_replay.py`, `retrieval_sweep.py`, `retrieval_telemetry_review.py`, `seed_bench.py`, `service_init_bench.py`, `serving_policy_replay.py`, `snippet_differential_replay.py`, `stance_probe.py`, `tonight_bakeoff.ps1`, `warm_cache_probe.py`, `window_echo_check.py`.

Their write-ups below stay as historical evidence. A heading marked
**Historical** describes one of them: its commands no longer run, and its
numbers are frozen Python-engine measurements that no Rust run reproduces.
The score summaries remain under `results/`, and
`tests/test_eval_evidence.py` still checks every published claim against
them.

# Extractor-ladder benchmark (`ladder_sweep.py`)

The benchmark write-ups below are historical. Python-engine scores and their
commands refer to the instrumentation used when those artifacts were created.

Dev-only sweep that answers one question: **what is the minimum viable
extraction model** for dream consolidation? It runs the same
knowledge-update corpus through each rung of the extractor ladder — from the
deterministic regex floor up to LAN GPU models — and reports whether each
rung beats naive-RAG on staleness, gold recovery, and token efficiency.

This is **not** part of the test suite or the shipped package. It was built
to make the "should the sidecar be default-on, and at which rung?" decision
(see `docs/specs/2026-06-18-pluggable-llm-extraction-design.md` §4) with data
instead of a guess — decided since: default-on, and the shipped bake has
climbed the ladder to the E4B v3 multi-task fine-tune (claims + dated
events in one adapter). It remains the harness for vetting any future
extractor change.

## Isolation & safety

**Historical:** this list describes the deleted Python sweep. The Rust
`ladder_sweep.py` creates a disposable database for each cell through the
test PostgreSQL login (`PSEUDOLIFE_TEST_PG_HOST_PORT`,
`PSEUDOLIFE_TEST_PG_LOGIN_FILE`) and drops it when the cell ends; it never
uses a fixed-name database. Its config still embeds on CPU and turns
`protect_provenance` off, and an extractor endpoint that does not answer, or
serves another model, makes the run incomplete instead of being skipped.

- Runs against a dedicated **`pseudolife_memory_bench`** database (created if
  missing, truncated before each ingest). The live bank
  (`pseudolife_memory`) is **never** touched.

  > That guarantee is **per harness, not page-wide**. Most harnesses here use
  > the bench DB or no DB at all; `capture_metrics.py` reads the live bank
  > read-only; and `apply_entity_kinds.py` is the one harness in `evals/` that
  > **writes** the live bank. See "Entity-kind classification" at the end of
  > this page.

- Forces **CPU** (`CUDA_VISIBLE_DEVICES=-1`) for the embedder so the host GPU
  is left alone. The LLM rungs run wherever their endpoint runs (sidecar on
  CPU, LAN models on their own GPUs).
- Sets `protect_provenance=False` on the bench service so the measurement is
  pure *extraction quality*, not the cortex contender-parking policy.
- Unreachable LLM rungs are skipped and recorded as `status: "unreachable"`.

## Offline supersession audit

> **Historical:** `audit_supersessions.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its command below no longer runs.

`audit_supersessions.py` reads a private snapshot and replays uniquely linked
replacement pairs through the current contradiction detector on CPU. It uses
persisted vectors and slots; it never calls an embedding model, NLI model,
external service or live database. Recorded replacements and current detector
agreement are not semantic correctness labels or proof of historical cause.

```powershell
python evals/audit_supersessions.py --snapshot <private-dir>/entries.snapshot.json --out-dir <private-dir>/audit --sample-per-stratum 2 --seed 0
```

The JSON input is `{format_version: 1, metadata: {...}, entries: [...]}`.
Each entry supplies `id`, `text`, `embedding` (a numeric array), `source`,
`timestamp`, `superseded_at`, `superseded_by_text`, and `slots` (four-string
entity/attribute/value/polarity arrays). Capture it from a read-only consistent
snapshot, recording schema/model provenance where known. Preserve a backup
before any later correction campaign; this utility never applies corrections.

Outputs are `summary.json`, `pairs.json`, `manual-sample.json` and
`sample-key.json`. Give reviewers only the manual sample until their labels
are complete. Same-source, cross-source and status/digest strata are included;
small stratified samples do not establish a bank-wide error rate. Missing or
ambiguous exact-text links are explicit; no arbitrary match is selected.
All output must remain outside Git checkouts because it may contain private
bank text. Existing output files are refused rather than overwritten.

## Rungs

**Historical:** these tables are the deleted Python sweep's rung catalogue.
The Rust `ladder_sweep.py` has no catalogue, no `--list` and no regex
`floor` rung (it refuses `floor`, `regex` and `regex-floor`): a rung label is
free text for the extractor you name with `--extractor-url`,
`--extractor-model` and `--extractor-profile`.

`LADDER_ORDER` (`ladder_sweep.py`) is the sweep, in rung order — 14 rungs.
`--list` prints every registered rung and its resolved endpoint (the sweep
order first, then the rungs outside it); it is a static table and does not
probe. The tables here are the authoritative copy only until the code
changes, so read the code if they disagree.

| rung             | extractor                                    | endpoint                     |
|------------------|----------------------------------------------|------------------------------|
| `naive-rag`      | none — top-k vector search baseline           | —                            |
| `floor`          | deterministic regex (`RegexExtractor`)        | — (in-process)               |
| `gemma-e2b`      | Gemma 4 E2B (Q4) CPU sidecar                  | `http://127.0.0.1:8081/v1`   |
| `gemma-e4b`      | Gemma 4 E4B (Q4) CPU sidecar                  | `http://127.0.0.1:8081/v1`   |
| `qwen3.5-4b`     | Qwen3.5-4B (sidecar-upgrade candidate)        | `http://127.0.0.1:8081/v1`   |
| `granite-h-tiny` | Granite 4.0-H-Tiny 7B-A1B (candidate)         | `http://127.0.0.1:8081/v1`   |
| `lfm2-8b-a1b`    | LFM2-8B-A1B (candidate)                       | `http://127.0.0.1:8081/v1`   |
| `ornith-9b`      | Ornith-1.0-9B (candidate)                     | `http://127.0.0.1:8081/v1`   |
| `diffusiongemma` | DiffusionGemma 26B-A4B (candidate)            | `$PSEUDOLIFE_BENCH_DG_URL` (default `http://127.0.0.1:8082/v1`, via `evals/dg_shim.py` — no llama-server support for diffusion archs) ⚠️ |
| `gemma4-26b-qat` | Gemma 4 26B-A4B QAT-Q4_0 (candidate)          | `http://127.0.0.1:8081/v1`   |
| `gemma-e4b-qat`  | Gemma 4 E4B QAT UD-Q4_K_XL (sidecar-swap candidate) | `http://127.0.0.1:8081/v1` |
| `e4b-ft`         | **E4B QLoRA extractor fine-tune Q4_K_M — the shipped default until `e4b-v3` replaced it (2026-08-08)** | `http://127.0.0.1:8081/v1` |
| `qwen-a3b`       | Qwen3.6-35B-A3B (homelab 5800X3D)             | `$PSEUDOLIFE_BENCH_A3B_URL` (default `http://127.0.0.1:1236/v1`) |
| `qwen-27b`       | Qwen3.8-27B (4090; migrated 2026-08-17, previously Qwen3.6-27B) | `$PSEUDOLIFE_BENCH_QWEN_URL` (default `http://127.0.0.1:1234/v1`) |

Seven further rungs are **registered but deliberately outside
`LADDER_ORDER`**, so the sweep order stays sovereign-only. `e4b-v2`/`e4b-v3`
are the evlora comparators (both on `:8081`); the five below are cloud
ceiling probes, not candidates, and are runnable by name — `--rung sonnet-5`:

| rung       | extractor                                        | endpoint                   |
|------------|--------------------------------------------------|----------------------------|
| `sonnet-5` | Claude Sonnet 5 (Max-plan CLI shim)               | `$PSEUDOLIFE_BENCH_SONNET_URL` (default `http://127.0.0.1:8082/v1`) ⚠️ |
| `opus-5`   | Claude Opus 5 (Max-plan CLI shim)                 | `http://127.0.0.1:8083/v1` |
| `fable-5`  | Claude Fable 5 (Max-plan CLI shim)                | `http://127.0.0.1:8084/v1` |
| `terra`    | GPT-5.6 Terra (ChatGPT-plan Codex CLI shim)       | `$PSEUDOLIFE_BENCH_CODEX_URL` (default `http://127.0.0.1:8086/v1`) ⚠️ |
| `luna`     | GPT-5.6 Luna (same shim, per-request override)    | `$PSEUDOLIFE_BENCH_CODEX_URL` (default `http://127.0.0.1:8086/v1`) ⚠️ |

The Claude three are served by `evals/claude_shim.py` (shells out to the
`claude` CLI) and the GPT two by `evals/codex_shim.py` (shells out to
`codex exec`; `luna` names its model per request, so one shim launch
serves both) — the only rungs that leave the machine. See "Everything
runs locally" under the LongMemEval bench below for the same caveat.

> ⚠️ **Four rungs default to a port a production shim already owns.**
> `:8082` is the deployed Claude shim (`ops/install-shim-autostart.ps1`
> defaults `-Port 8082`; the daemon routes dream extraction through it) and
> `:8086` the deployed Codex shim (`ops/install.ps1` picks it for the codex
> modes). If that shim is up, the rung benchmarks **whatever model and
> `--system-prompt-file` the shim was launched with** — a configuration the
> run does not choose, and one it could not previously record. The failure is
> quiet, not loud: the incumbent answers `/models`, so the reachability probe
> passes and the result file looks clean.
>
> The exposure is **`--out-tag` runs**, which is the normal mode for these
> rungs (`results/sonnet-5-v1-ladder.json`,
> `results/sonnet-5-sonnetv3-0802.json`). An *untagged* rerun is stopped
> earlier by the canonical-clobber guard, and there is no all-rungs sweep
> mode — every rung is named with `--rung`, so nothing reaches these ports by
> accident. `evals/bench_diffusiongemma.ps1` used to walk into it unaided: its
> `Start-Shim` treated a `200` on `:8082/health` as "dg_shim is up", and
> `claude_shim.py` serves `/health` too. It now requires `/v1/models` to list
> `diffusiongemma` before trusting the port, and refuses if anything else
> already holds it.
>
> Set the rung's env var to a dedicated port before running (the way
> `opus-5`/`fable-5` avoid the problem by construction), and check the
> `base_url` + `model` that every run now stamps into its
> `results/<rung>.json`. Separate vars for `sonnet-5` and `diffusiongemma`
> are deliberate: they are different shims that merely collide on a port, so
> redirecting one must not move the other. `terra`/`luna` share one var
> because they share one shim launch.
>
> **The four canonical results for these rungs predate endpoint stamping**
> (`sonnet-5.json`, `diffusiongemma.json`, `terra.json`, `luna.json` record
> no `base_url`/`model`), so they cannot be audited for this after the fact.
> Nothing suggests they are wrong — the Claude rungs were measured against a
> Claude shim either way — but a rerun is what would settle it.

`terra` and `luna` were first measured 2026-09-01 (single runs, ChatGPT
free tier, 3 batched extraction calls each): both score
gold_recoverable 1.0 / stale_leak 0.0, matching the Claude ceiling rungs,
at 13.1 tokens/query (`terra`, artifact `results/terra.json`) and
14.6 tokens/query (`luna`, artifact `results/luna.json`) — inside the
≤60%-of-naive gate but roughly 10× the Claude rungs' 1.4: both write
wordier slot values. Reproducibility caveat: these runs predate the
shims' `--reasoning-effort` flag, so neither pinned an effort — the Codex
shim inherited the host's `~/.codex/config.toml`
(`model_reasoning_effort = "high"` for these runs) and the Claude shim
the `claude` CLI's per-model default. Cross-machine reruns may measure a
different effort setting; a rerun wanting comparability should pin it
with the flag (or the request-level `reasoning_effort` field both shims
now honour). Since 2026-09-29 the Codex shim no longer reads
`~/.codex/config.toml` at all, so an unpinned rerun gets the CLI's
per-model default, not the host's setting: `--reasoning-effort high`
reproduces these runs.

Every `:8081` rung shares that **one** endpoint: the operator swaps the served
GGUF between runs (see below). Run one, then the next.

## Prerequisites

The benchmark talks to a **host-published** llama.cpp on `127.0.0.1:8081`.
Note this is *separate* from the default-on compose sidecar
(`pseudolife-mcp-extractor`), which is internal-only (`expose:`, not `ports:`)
and reachable only by the daemon on the compose network.

**Gemma E2B** — bake the E2B image (the shipped default is now the E4B v3
fine-tune, so E2B needs an explicit `MODEL_URL` and the `MODEL_SHA256` the
build checks it against), then serve it:

```bash
docker build -f ops/Dockerfile.extractor -t pseudolife-extractor:gemma4-e2b \
  --build-arg MODEL_URL=https://huggingface.co/unsloth/gemma-4-E2B-it-qat-GGUF/resolve/66a399f68ddd113b06dff02fca9523e55465d11d/gemma-4-E2B-it-qat-UD-Q4_K_XL.gguf \
  --build-arg MODEL_SHA256=e531007218dfab990486a5de7676a6932d6ea8dea233d1f698d7c21cf8a16889 ops
docker run -d --name pseudolife-mcp-extractor-bench -p 127.0.0.1:8081:8081 \
  pseudolife-extractor:gemma4-e2b
```

**Gemma E4B** — stop the E2B container, then serve the E4B GGUF on the same
port. The ladder's `gemma-e4b` rung is the QAT *base* model (the shipped
default image bakes the v3 *fine-tune*, a different artifact — mount or bake
the base explicitly for a like-for-like rung):

```bash
docker build -f ops/Dockerfile.extractor -t pseudolife-extractor:gemma4-e4b-base \
  --build-arg MODEL_URL=https://huggingface.co/unsloth/gemma-4-E4B-it-qat-GGUF/resolve/8c5a9e4fd5482e2be20fe0bf013b4c262a8f4265/gemma-4-E4B-it-qat-UD-Q4_K_XL.gguf \
  --build-arg MODEL_SHA256=df0fd4ee07072c607c29a0a1cb4f98918426cca12f45a2776bdd6ee6d09a4de3 ops
docker rm -f pseudolife-mcp-extractor-bench
docker run -d --name pseudolife-mcp-extractor-bench -p 127.0.0.1:8081:8081 \
  pseudolife-extractor:gemma4-e4b-base
```

…or mount any GGUF over the baked default without a rebuild:

```bash
docker rm -f pseudolife-mcp-extractor-bench
docker run -d --name pseudolife-mcp-extractor-bench -p 127.0.0.1:8081:8081 \
  -v /abs/path/gemma-4-E4B-it-Q4_K_M.gguf:/models/extractor.gguf:ro \
  pseudolife-extractor:gemma4-e2b
```

**LAN rungs** need the endpoints in the table reachable (an OpenAI-compatible
`/v1` server such as llama.cpp or LM Studio). Historically that was confirmed
with the deleted Python sweep's `--list`, which skipped unreachable rungs; the
Rust driver checks its one `--extractor-url` before it measures and stops if
that endpoint does not serve the named model.

**Never hand-roll the `:1234` Qwen-27B server.** Dot-source `evals/qwen_server.ps1`
and let it pick the config:

```powershell
. .\evals\qwen_server.ps1
if (-not (Start-Qwen))       { throw "server did not come up" }   # reproducible
if (-not (Start-Qwen -Fast)) { throw "server did not come up" }   # throughput only
```

The default is the stock `llama-server` with `--cache-type-k/v q8_0`, which is
bit-reproducible. `-Fast` now launches the mainline embedded-MTP build
(`run-server-qwen38.bat`) — measured byte-deterministic and verdict-lossless
on b10488 (2026-08-19), a 2.3× extraction-decode speedup. The retired
TurboQuant fork (whose fused `tbq4_0` KV flipped ~7% of judged verdicts) is
the reason the reproducible/q8_0 rule exists; judged runs still use the
default config. Both configs bind `:1234`, so "something answered the probe"
is not proof the right one is running; the helper checks which config is up,
refuses a foreign server, and replaces its own.

## Running

The current Rust driver runs from the repo root against a checkout-built
daemon, the CPU ONNX embedding export and its ORT library, and the test
PostgreSQL login (`pseudolife-mcp test-login create`). Every run writes a new
`--out` file and refuses to replace a different one, and a GPU or hosted
extractor run still needs the maintainer's approval:

```bash
export PSEUDOLIFE_TEST_PG_HOST_PORT=127.0.0.1:<port>
export PSEUDOLIFE_TEST_PG_LOGIN_FILE=<test login file>
DAEMON=(--daemon <checkout-built pseudolife-daemon> --daemon-revision "$(git rev-parse HEAD)"
        --onnx-dir <onnx export dir> --ort-library <onnxruntime library> --scratch <scratch dir>)

# the raw no-dream control, once per instrument
python evals/ladder_sweep.py --rung naive-rag --out <run>/control.json "${DAEMON[@]}"

# one extractor rung against that control (a free-text label)
python evals/ladder_sweep.py --rung <label> --control <run>/control.json --out <run>/<label>.json \
  --extractor-url http://127.0.0.1:8081/v1 --extractor-model <model> \
  --extractor-profile <serving profile> "${DAEMON[@]}"

# the table and verdict: the control first, then the rungs
python evals/ladder_sweep.py --report <run>/control.json <run>/<label>.json --out <run>/report.json
```

`--extractor-profile` is a label for the serving configuration, recorded in
the artifact, and `--extractor-served-model` names the served file when it
differs from `--extractor-model`. `--abstain <label>` and `--supersede
<label>` take the same inputs as a rung, `--replicates N` repeats a rung, and
`--window` sets `memory.dream.known_facts_window`. `evals/RUST-DRIVERS.md`
maps each historical line below to its Rust behaviour.

**Historical:** the rest of this section is the deleted Python sweep's
procedure; its commands no longer run (`ladder_sweep.py` now refuses the
`floor` rung and has no `--list` or `--out-tag`). All commands from the repo
root. `PYTHONPATH=.` let the script import `pseudolife_memory`;
`TORCHDYNAMO_DISABLE=1` just silenced torch's CPU compile-fallback warnings
(cosmetic — the script already forced HF offline).

```bash
# list rungs + endpoints, with reachability
PYTHONPATH=. python evals/ladder_sweep.py --list

# run rungs one at a time (each writes results/<rung>.json)
PYTHONPATH=. TORCHDYNAMO_DISABLE=1 python evals/ladder_sweep.py --rung naive-rag
PYTHONPATH=. TORCHDYNAMO_DISABLE=1 python evals/ladder_sweep.py --rung floor
PYTHONPATH=. TORCHDYNAMO_DISABLE=1 python evals/ladder_sweep.py --rung gemma-e2b
# … gemma-e4b, qwen-a3b, qwen-27b

# abstention threshold sub-sweep on a chosen (consolidated) rung
PYTHONPATH=. TORCHDYNAMO_DISABLE=1 python evals/ladder_sweep.py --abstain gemma-e2b

# aggregate everything in results/ into the table + verdict
PYTHONPATH=. python evals/ladder_sweep.py --report
```

Each rung is its own process and writes its own `results/<rung>.json`, so the
slow CPU/LAN rungs can run incrementally — kill and resume between rungs
without losing finished ones. `--report` reads whatever is present.

**Never overwrite a canonical result file — tag the rerun and promote it
deliberately.** `resolve_out_path` enforces this: an untagged run may only
*create* `results/<rung>.json`, never replace one, and it refuses **before**
the (hours-long) run rather than after. A rerun goes to a sibling:

```bash
PYTHONPATH=. python evals/ladder_sweep.py --rung gemma-e2b --out-tag 2026-07-29-recheck
# inspect, then promote by copying over the canonical file if it should win
```

This guard is not decoration. A 2026-07-21 rerun silently rewrote
`results/sonnet-5.json` in place while also writing its own tagged file, and
an earlier untagged rerun overwrote five of the six 2026-06-18 ladder
artifacts — which is why the dated table further down no longer reproduces
that sweep (see "Findings — 2026-06-18 sweep").

> On Windows the per-rung temp dir may leak (ChromaDB keeps the SQLite handle
> open for the life of the process); the harness ignores the cleanup error and
> the OS reaps `%TEMP%` later. Harmless.

## Metrics

Per rung, measured over the update-pair corpus:

- **`gold_recoverable`** ↑ — fraction of pairs whose **current** value the
  system returns (cortex fact block for the SUT; top-k turns for naive-RAG).
- **`stale_leak`** ↓ — fraction whose **old**, superseded value is still
  returned.
- **`tokens_per_query`** ↓ — approx tokens the agent must read to answer
  (cortex block vs. raw top-k turns). The efficiency case for consolidation.
- **`search_latency_ms`** — mean answer latency.
- **`extract_seconds`** — wall-time to consolidate the whole corpus. Off the
  hot path (dreaming is background), so reported, **not** penalised — CPU
  rungs are slower by construction.

## Reading the verdict

`--report` prints the per-rung table, then the gate. A rung **clears** if it
beats naive-RAG on both staleness and gold recovery while reading **≤60% of
naive's tokens/query**:

```
stale_leak < naive.stale_leak
gold_recoverable > naive.gold_recoverable
tokens_per_query <= 0.6 * naive.tokens_per_query
```

The lowest rung (in ladder order) that clears is the **minimum viable**
extractor — the cheapest model worth shipping as the default.

### The set probe (#2352)

Each rung also runs `SET_PROBES` (`ladder_corpus.py`): set-valued slots the
scalar corpus never exercises. Every probe gets its own bank. Its listed
members are written with `memory_set_add`, and then its notes are stored and
dreamed in one batch, so the extractor meets them with the members already
current. The probe covers:

- a restatement in other words;
- a similar but different item: wrench set beside wrench, another cat,
  peanuts and shellfish beside peanuts, finished beside almost finished;
- a detail added to a listed item;
- a reworded remove;
- a listed member that holds a digit;
- an ambiguous remove with two candidates, with and without a digit
  ("Pixel 8" and "Pixel 9", or "road bike" and "gravel bike");
- a slot holding more members than a members hint is planned to show (34);
- a bank with more set slots than a hint is planned to show (7).

After the dream the sweep reads the bank's current records (`/api/facts`) and
scores the members:

- **`members_lost`**: a gold item that should still be current, with no
  current member among its forms where it belongs. Each item names its slot.
  A listed item counts only in that slot. A new item counts under an entity
  the probe's slots use, in its slot or another; a match under any other
  entity counts for nothing. Each of these counts here:
  - a different item confirmed as a listed one ("wrench set" written as
    "wrench");
  - a member retired on an ambiguous note (one of "Pixel 8" and "Pixel 9"
    for "sold my Pixel");
  - a listed member moved into another set;
  - a new item filed under another entity ("wrench set" under "hardware
    store").
- **`duplicate_members`**: a gold item matched by more than one current
  member, in any slot.
- **`stale_members`**: a removed gold item still current in its own slot.
- **`misfiled_members`**: current members that keep a new item under the
  right entity but outside the slot the item names ("wrench set" under "tools" instead of "tools in
  toolbox"). It is reported, not gated: whether it should fail the ladder is
  decided after the first authorised run shows how often a rung drifts an
  attribute name.
- **`details_lost`**: an added-detail probe whose detail is in no current
  record, whether as a separate claim, in a slot key or inside a fuller
  member. It is scored apart from duplicates, and having no duplicate does
  not excuse it. This one check matches by whole-word containment rather
  than an exact list, because it is reported and not gated, and a person
  reads it: each probe lists the records that matched (`detail_matches`),
  so a different book "by Harari" shows as the match it is.
- **`unmapped`**: current members that match no form, listed by probe for a
  person to judge. Each probe also lists its matches outside their slot
  (`out_of_slot`), its scalar records (`scalars`) and every member counter of
  its dream passes (`dream_counters`: `member_added`, `member_confirmed`,
  `member_not_found`, `dropped_set_slot` and the rest). These show why a
  member was lost.

Each gold item lists its accepted forms as an exact list. A member matches
only when its value equals a form after the store's own member normalisation
(strip, then casefold). Nothing is fuzzy-matched, so a wording the list lacks
shows up as unmapped and is never credited by a guess. A `members_lost`
failure that comes with unmapped members needs a person to read both before
the loss is trusted: the unmapped member may be the lost item in a wording
the forms lack.

The rule adds **`set_probe.members_lost == 0`** to clearing the ladder: an
integer 0, so a rung without a set-probe result, or with a count that is not
an integer, does not clear. Duplicates, stale and misfiled members, lost
details and the unmapped count appear beside the control arm in
`ladder_pair_compare.py`'s verdict and are not gated. Two arms are comparable
only when both name the probes they ran by the same digest
(`set_probes_sha256`); different digests, or a missing one, fail the
regression gate instead of passing it. Identity mode also compares, probe by
probe, everything the probe scored: the items each arm lost or left stale, its
duplicates, its matches outside their slot, its misfiled count, its unmapped
members and its detail matches, by value, so equal totals over different
contents are not identical. Repeats (`--replicates`) must agree on the same
fields; the dream's own counters may differ, since a held pass that was
retried pulls twice for the same members, and held passes are left out of
those counters. Both comparisons sort the lists inside those fields, so the
order the dream wrote its claims in never counts.

The instrument fingerprints the probes apart from the scalar corpus, so
adding them leaves the naive control's contexts unchanged. An artifact
recorded before the probe existed carries no probe result, so `--report`
fails it rather than refusing it: a set of old artifacts reports
`set_probe.members_lost` failed on every rung, because an artifact that never
ran the probe cannot show it lost nothing. Only a mix of old and new artifacts
is refused, since their instruments differ. In `ladder_pair_compare.py` a pre
arm without a probe result fails `set_probe.members_lost` and is not
comparable. Record each of them again.

The probe has not been run yet. Its first ladder run is pending and needs the
maintainer's authorisation. The control arm for the members hint is the same
extractor with `memory.dream.known_members_window` at 0. The daemon has that
key (off by default), but this driver does not yet expose it:
`bench_config` (`retained_daemon.py`) takes only `known_facts_window`
(`--window`), so every rung runs with the members hint off and no hint arm
can be measured until the driver passes the key.

The abstention sub-sweep (`--abstain`) sweeps a **2-D grid** of the cortex guard
`guard_min_score ∈ {0.3, 0.5, 0.65, 0.75, 0.85}` × `search_confidence_floor ∈
{0.0, 0.5, 0.65, 0.70, 0.75, 0.80}` and reports, per cell:

- **`abstain_recall_unanswerable`** ↑ — fraction of never-stated probes that
  correctly return `low_confidence=True`.
- **`false_abstain_answerable`** ↓ — fraction of answerable questions wrongly
  flagged low-confidence.

> **The floor values are stale as of the schema-v25 backbone swap (2026-07-28).**
> They were chosen on 2026-06-18 to bracket MiniLM's measured score
> distribution on this corpus (answerable max-scores 0.75–0.98, unanswerable
> 0.38–0.78; floors below ~0.5 never fired). The v25 swap to
> Qwen3-Embedding-0.6B did not merely rescale that distribution: `encode_query`
> now prepends an instruction prefix, so these thresholds gate a
> *prefixed-query-to-document* cosine — an asymmetric quantity the old numbers
> never measured. Re-measure the distribution before reading anything into a
> specific floor.

Pick the `(guard, floor)` pair that maximises `abstain_recall` while keeping
`false_abstain_answerable` at/near zero. The guard is the binding constraint:
any cortex fact scoring `≥ guard_min_score` is surfaced as an answer and
suppresses abstention, so the floor alone can't recover near-misses where a weak
topically-adjacent fact is present.

The supersession sub-sweep (`--supersede`) ingests the update-pair corpus plus
`NO_MERGE` distractors (same-entity/different-attribute and
different-entity/same-attribute pairs that must stay distinct) and sweeps
`dream_slot_match_threshold ∈ {off, 0.80, 0.85, 0.90, 0.95}`, reporting
`superseded` ↑, `stale_leak` ↓ (the win) and `false_merge` ↓ — distractor slots
wrongly collapsed (the cost). The shipped default is the lowest threshold that
drives `stale_leak` down at `false_merge = 0`; if none does, the resolver stays
off.

---

# LongMemEval knowledge-update benchmark (`longmemeval_bench.py`)

> **Historical:** this section describes the frozen Python driver, deleted on
> 29 November 2026. Its commands and defaults no longer apply: the Rust
> `longmemeval_bench.py` (see "Rust quality drivers" above) defaults to all
> six question types, writes to a dedicated `--out` run directory, and takes
> explicit daemon, extractor, answerer and judge inputs (`--help` lists
> them). Its results stay as Python-engine evidence.

The first **external** benchmark: the knowledge-update subset (78 questions)
of [LongMemEval](https://arxiv.org/abs/2410.10813) — the ability the HLC
supersession spine is built for. `--types` (comma list or `all`; default
`knowledge-update`, with byte-identical artifact names) extends a run to
the other five LongMemEval question types — 422 more questions for
statistical power and LME-500 comparability. Non-KU rows are graded by a
generic judge variant that drops only the KU-specific update clause;
extended runs get a type-slug artifact prefix and a per-type summary
breakdown.

**Locality, precisely.** The default configuration runs entirely **locally** —
extractor, answerer and judge are all served on this host or the LAN, and
nothing leaves the machine. The exception is opt-in and explicit: the
`sonnet-5` / `opus-5` / `fable-5` extractor rungs are cloud ceiling probes.
They are served by `evals/claude_shim.py`, which shells out to the `claude`
CLI, so **selecting one of those rungs sends the corpus turns to Anthropic**.
They are never selected by default (they sit outside `LADDER_ORDER` and are
not the default `--extractor`); you have to ask for them by name. The
answerer and judge remain local in every configuration.

The same production-port caveat as the ladder applies here: `--extractor
sonnet-5` and `--extractor diffusiongemma` default to `:8082`, the deployed
Claude shim's port, and read the same `PSEUDOLIFE_BENCH_SONNET_URL` /
`PSEUDOLIFE_BENCH_DG_URL` overrides — one export redirects both harnesses.
`tests/test_bench_production_port_guard.py` pins that every entry on a
production port in either harness is redirectable.

## Dataset

Download from HuggingFace (`xiaowu0162/longmemeval-cleaned`) into
`evals/data/` (gitignored):

- `longmemeval_oracle.json` — evidence-only sessions (~15MB). Isolates
  extraction + supersession quality with no retrieval noise.
- `longmemeval_s_cleaned.json` — full haystacks (~265MB), median ~48
  sessions / ~122k tokens per question. The realistic setting.

## Design

Three arms answer every question from the same ingested memory:

| arm | context | measures |
|-----|---------|----------|
| `rag` | top-6 raw turns (vector search) | naive-RAG baseline — **never touches the extractor**, so it doubles as a cross-run control |
| `cortex` | top-24 canonical facts at `min_score` 0.2 (`CORTEX_TOP_K` / `CORTEX_MIN_SCORE`), each with its supersession chain (`svc.history`) appended | the fact spine alone |
| `hybrid` | facts + top-3 raw turns | the product posture |

A fourth line, `cascade`, is **derived** from the judged `cortex` and `rag`
arms (no extra answer calls, never persisted per-row): the cortex answer is
served when that arm commits, with fallback to the rag answer when it says
"I don't know". Summaries (`--report`), `replicate.py agg`, and
`replicate.py compare --arm cascade` all report it, including retroactively
on old JSONLs. Motivation: on the 2026-07-30 `ceiling-e2e` run the cortex
arm's commit precision was 46/46, making the commit signal a strong router —
cascade ~~0.936~~ vs rag 0.859 at ~57% of the tokens (out-of-sample check on the
five `_s` Phase-A replicates: cascade 0.428±0.023 vs hybrid 0.367±0.015 vs
rag 0.321±0.027, commit precision 0.76±0.05).

> **The 0.936 is retired as a published claim (2026-08-25, #188).** The
> router's input is the *answerer's* abstention behaviour, so it does not
> transfer across bench instruments. Re-running the same 78 questions on the
> Qwen3.8 stack (`ceiling-v38`, n=3, std 0.0000) gives cascade **0.846**
> against an unchanged naive-RAG control of 0.859: the cortex arm abstains
> 22/78 instead of 32/78 and its commit precision drops from 46/46 to 0.839,
> so nine wrong answers are served where RAG would have rescued them. The
> derived metric stays in the harness — it is a real serving policy and
> worth measuring — but any cascade number must name the answerer it was
> measured with. See
> [the benchmarks guide](../docs/guide/benchmarks.md#the-knowledge-update-slice-78-of-the-500).

### Comparator arms — `--refind` and `--nomem` (added 2026-09-01, smoke-run)

The same two arms the BEAM adapter grew, wired into this harness as well
(they share one implementation — `serve_comparator_arms` in
`longmemeval_bench.py`, which the BEAM adapter calls too, so the harnesses
cannot drift into serving them differently). Smoke-run 2026-09-01 on 5
oracle questions — see "First smoke" in the BEAM section for what that
does and does not establish:

| arm | flag | context |
|-----|------|---------|
| `refind` | `--refind` | an agentic **lexical** loop over the same haystack turns the bank ingested, budget-matched to the rag control ([ReFind](https://arxiv.org/abs/2608.12888)) |
| `nomem` | `--nomem` | nothing — the question, its date, and this harness's own task framing, including its one-sentence answer cap ([MemTrapBench](https://arxiv.org/abs/2608.20202)) |

Both contexts are **persisted like every other arm**, so the split
extract/answer flow still works: `--phase extract` builds them once,
`--phase answer` (and a later `rebuild_contexts.py` re-answer) replays
them without re-paying extraction. One caveat the split does not survive
untouched — `--refind` plans its searches with the **answerer** model, so
an extract phase carrying that arm needs the Qwen endpoint up as well
(probed up front, rather than dying mid-question after paying an ingest).
`--phase answer --refind` is rejected outright: it would silently do
nothing, since that phase only answers what is already persisted. `replicate.py agg` and
`replicate.py compare --arm refind` read the arms off the rows, so a
five-arm run cannot aggregate into a three-arm table.

```bash
PYTHONPATH=. python evals/longmemeval_bench.py --dataset oracle \
    --extractor qwen-27b --tag refind --refind --nomem --limit 5
```

The rag arm's ReFind counterpart searches the *identical* stored turn
text — `archive_from_lme_question` and `ingest_and_dream` are pinned
turn-for-turn against each other by
`test_archive_mirrors_what_ingest_stores_turn_for_turn`, because both
format and order the haystack independently.

Run over the committed `ceiling-e2e` artifact (78 knowledge-update
questions), the leak check finds **0 leaked rows**; its 27 untestable
rows are **all `trivial_gold`** — LongMemEval always has a gold string,
so unlike BEAM there is no `no_gold` class here, and what it cannot test
is short numeric-or-yes/no answers (`25`, `Yes.`, `six`). The arm means
it recomputes reproduce that run's published table exactly (rag 0.859,
hybrid 0.8333, cortex 0.6667). Artifact:
`longmemeval-ku-oracle-qwen-27b-ceiling-e2e.leakcheck.json`.

### Token-matched rag arms — `--rag-lite-top-k` / `--rag-budget-tokens` (added and run 2026-09-04)

Every comparison this harness has published so far scores a ~100-token fact
context (`cortex`) against a ~1,200-token raw-turn context (`rag`), and
reports the accuracy gap and the token gap as two separate findings — when
they are one trade-off. Nobody had ever run a **token-matched
non-consolidating comparator**, so "the fact spine costs 0.19 accuracy" has
never been read against "…and what does plain RAG score if you give it the
fact spine's tokens?". These arms answer exactly that: the rag control's
*identical* retrieval, ranking, formatting, answer prompt and judge, served
at a narrower budget and nothing else changed.

| arm | flag | context |
|-----|------|---------|
| `rag1`, `rag2`, … | `--rag-lite-top-k 1,2` | the first K turns of the rag control's own ranking |
| `ragb<N>` | `--rag-budget-tokens N` | the rag ranking truncated to the turns that fit N approximate tokens (`len//4`) — matches a fact-spine budget exactly instead of by turn count |

Both knobs live in `build_contexts`, which BOTH harnesses call, so the
LongMemEval bench and the BEAM adapter cannot drift into serving them
differently — the same single-implementation contract `serve_comparator_arms`
carries for the ReFind and no-memory arms. Each arm is a **strict prefix** of
`contexts["rag"]` by construction (same list, same separator), pinned by
`tests/test_rag_lite_arms.py`; a width at or above the control's is rejected
rather than serving a copy of the control under a second name. The budget arm
measures its budget on the **joined block** — the same string whose
`approx_tokens` the row records — and always serves at least one turn, so on a
question whose top-ranked turn alone exceeds the budget it overshoots rather
than turning into a second no-memory control. The contexts are persisted like
every other arm, `replicate.py agg`/`compare`/`strip_judged` read the arms off
the rows, and a baseline that predates them does not fail the gate for their
presence.

Adding them to an **already-extracted** run needs `evals/rag_lite_rebuild.py`,
not `--phase answer` (which only answers already-persisted keys) and not
`rebuild_contexts.py` (which copies the rag context verbatim; the fact-bank
dumps do not contain the ranked turn list, and splitting the persisted block
back into turns recovers it for only 6 of the 78 `ceiling-v38` rows, because
turn texts contain blank lines). The rebuild re-ingests the static haystack on
the CPU, re-runs the control's pinned search, and refuses to write unless the
re-derived rag context matches the judged one byte for byte. `--slug ku|all`
picks the run family for both the source and the destination filename.

#### What the runs found (2026-09-04)

Three runs, all committed; procedure and full per-arm tables in
`docs/runbooks/raglite-runs-20260904.md`.

**The budget flag does not reach a fact-spine budget on LongMemEval, and
cannot.** Truncation is turn-granular and the arm always serves at least one
turn, while one raw LongMemEval turn is already ~200 approximate tokens. So
`ragb100` — sized to match the cortex arm's 96.7 tokens — served a mean
**219.2** tokens, overshot on 36 of the 78 `raglite-v38` rows, and produced a
byte-identical context to `rag1` on 74 of them (accuracies 0.333 vs 0.321).
Read the arm's measured `context_tokens` and its `budget_overshoot_rows`, never
its name. `ragb400` does land (309.0 served on the 78-question run, 312.3 on
the 500-question one), and on BEAM — whose turns are shorter relative to the
budget — `ragb600` served 584.

So the honest token-matched pair on LongMemEval is **cortex at ~97 tokens
against one-turn RAG at ~206**, and over the 500-question six-type run
(`longmemeval-all-oracle-qwen-27b-raglite-all-fresh`, fresh extraction) the two
are indistinguishable: **cortex − rag1 = −0.006 ± 0.049, p 0.87**
(77 W / 80 L / 343 ties). Paired against the `rag` control over the same 500
rows, hybrid is **+0.040 ± 0.031 (p 0.015, 41 W / 21 L)** and cascade
+0.002 ± 0.022, while every truncated raw-turn arm is far below it
(ragb400 −0.230 ± 0.041, rag2 −0.232 ± 0.042, rag1 −0.374 ± 0.045, cortex
−0.380 ± 0.048). Arm means and costs on that run: hybrid 0.730 @ 1229.3
tokens, cascade 0.692 @ 843.7, rag 0.690 @ 1124.2, ragb400 0.460 @ 312.3,
rag2 0.458 @ 432.5, rag1 0.316 @ 206.3, cortex 0.310 @ 96.5.

Those means — and the paired deltas above — span all 500 rows, the 25 the
leak check flags as naming their own gold answer included, so every arm is
paired over the same questions. The leak-free reads live in the summary's
own `leak_check` block and are not the headline figures: over the 475
unleaked rows, **rag 0.6947, hybrid 0.7326, cortex 0.3158**.

The paired column is a committed artifact
(`…raglite-all-fresh.arms-vs-rag.json`) written by
`evals/beam_within_run_pairs.py` — harness-agnostic since 2026-09-04
(`--score-key`, `--type-key`, `--prefix`, `--pairs left:right`, and a
derived `cascade` arm) — and pinned by a byte-exact regeneration test.

#### Second judge family (2026-09-05)

That hybrid delta is the first whole-benchmark memory-arm win this project
has measured, and one instrument scored all of it. So before it went
anywhere near the front door the entire run was re-judged by a second,
independent judge family — `claude-opus-5`, through `evals/lme_rejudge.py`
(the section below). Retrieval and answering were not re-run: the recorded
per-arm responses were replayed through the harness's own judge prompts,
so the judge model is the only term that changed and any movement is pure
judge effect.

| arm | Qwen3.8-27B | claude-opus-5 | transfer | item agreement |
|---|---:|---:|---:|---:|
| `rag` (control) | 0.690 | 0.694 | +0.004 | 0.976 |
| `hybrid` | 0.730 | 0.736 | +0.006 | 0.982 |
| `cortex` | 0.310 | 0.320 | +0.010 | 0.978 |
| `rag1` | 0.316 | 0.320 | +0.004 | 0.980 |

The paired column, recomputed by the *same* `beam_within_run_pairs.py`
against each judge's own verdict key, so both sides come off identical
arithmetic (all 500 rows, 10,000 permutations, seed 0):

| arm vs `rag` | Qwen delta | p | W / L | Opus delta | p | W / L |
|---|---:|---:|---:|---:|---:|---:|
| `hybrid` | **+0.040** ± 0.031 | 0.0153 | 41 / 21 | **+0.042** ± 0.031 | 0.0126 | 42 / 21 |
| `cascade` | +0.002 ± 0.022 | 1.0000 | 16 / 15 | +0.010 ± 0.021 | 0.4576 | 17 / 12 |
| `cortex` | −0.380 ± 0.048 | 0.0001 | 16 / 206 | −0.374 ± 0.048 | 0.0001 | 17 / 204 |
| `rag1` | −0.374 ± 0.045 | 0.0001 | 8 / 195 | −0.374 ± 0.046 | 0.0001 | 11 / 198 |

**Where the win comes from.** That paired column is a sum over six
question types, and they do not contribute equally. Net rows per type —
questions the hybrid arm gets right and the control does not, minus the
reverse — counted off each judge's own verdict column:

| question type | n | Opus net | Opus Δ | Qwen net | Qwen Δ |
|---|---:|---:|---:|---:|---:|
| `temporal-reasoning` | 133 | **+12** | **+0.0902** | **+13** | **+0.0977** |
| `single-session-user` | 70 | +3 | +0.0429 | +2 | +0.0286 |
| `single-session-assistant` | 56 | +2 | +0.0357 | 0 | 0.0000 |
| `knowledge-update` | 78 | +2 | +0.0256 | +3 | +0.0385 |
| `multi-session` | 133 | +2 | +0.0150 | +3 | +0.0226 |
| `single-session-preference` | 30 | 0 | 0.0000 | −1 | −0.0333 |
| **all 500** | 500 | **+21** | **+0.0420** | **+20** | **+0.0400** |

`temporal-reasoning` is **0.27** of the benchmark and carries **0.57** of
the net win under Opus and **0.65** of it under Qwen — four times the next
type's net rows under either judge. Both judges rank the six types the
same way at the top and the bottom, so the concentration is a property of
the questions, not of the instrument; `single-session-preference` is the
only cell that is negative at all (−1 row under Qwen, 0 under Opus, over
just 30 questions). Read the headline +0.040 / +0.042 as an average over a
benchmark whose types the fact spine helps very unevenly, not as a uniform
lift.

The gold-answer leak check flags the same 25 rows under both judges. Over
the 475 unleaked rows Opus reads **rag 0.6989, hybrid 0.7389, cortex
0.3263, rag1 0.3347** — the same shape as the Qwen leak-free block above,
and again not the headline figures.

Instrument cost and floor: **2,061** CLI judge calls (2,060 judged calls +
1 probe), **0** errors, 2.61 s per judged call, 5379.7 s wall.
`--stability-sample 60` re-judged 60 random
(row, arm) pairs a second time and the CLI judge agreed with itself on
**0.9667** of them, a flip rate of ~0.033 — the control floor any
judge-to-judge delta has to clear before it is a finding.

**Read.** The win holds. Hybrid beats the raw-turn control by +0.040 under
the local judge and +0.042 under Opus, both at p < 0.02, and both judges
agree on which rows carry it (42 W / 21 L under Opus, 41 W / 21 L under
Qwen). No arm's accuracy moves more than +0.010 between judges and item
agreement runs 0.976–0.982, so judge transfer here is well inside the CLI
judge's own flip rate — the same reading the 2026-08-22 BEAM re-judge
gave (rag −0.002, cortex +0.007, hybrid −0.016 against a 0.073 floor).
The budget-matched hybrid win therefore meets the two-judge-family rule
and is promoted to `README.md` and `docs/guide/benchmarks.md`. The cascade
arm is a wash under both judges and is **not** promoted. Artifacts:
`…raglite-all-fresh.rejudge-opus5.summary.json` and
`…rejudge-opus5.arms-vs-rag.json`, committed beside the source run's own.
What it does **not** support is a uniform reading: the win is carried
mostly by `temporal-reasoning` under both judges (the per-type table
above), so it is closer to a claim about one question type than about the
benchmark average.

### Second-judge-family re-judge (`lme_rejudge.py`, added 2026-09-05)

The hybrid win above was first judged by **one** instrument, the local
Qwen3.8-27B server. A claim does not reach the README on that: determinism is not
validity — the retired cascade headline replicated at std 0.0000 three
times and still did not survive a change of judge. `evals/lme_rejudge.py`
is the second family for LongMemEval rows — the counterpart to
`beam_rejudge.py`, which does the same for BEAM's rubric-scored ones.

Retrieval and answering are **not** re-run. The recorded per-arm responses
are replayed through a headless `claude -p` judge (the same pooled CLI
contract `beam_rejudge` uses; its `CliJudge` is imported, not copied) with
the harness's **own** judge prompts imported from `longmemeval_bench` —
`_JUDGE_SYSTEM` for knowledge-update rows, `_JUDGE_SYSTEM_GENERIC` for the
other five types, the same user message and the same `startswith("yes")`
parse. The judge model is the only term that changes, so any movement is
pure judge effect.

```bash
PYTHONPATH=. python evals/lme_rejudge.py \
    --in evals/results/longmemeval-all-oracle-qwen-27b-raglite-all-fresh.jsonl \
    --tag opus5 --arms rag,hybrid,cortex,rag1 --workers 4 \
    --stability-sample 60
```

Three artifacts, none of which touch the source: `…rejudge-<tag>.jsonl`
(the rows with `{arm}_correct_<tag>` added and the original
`{arm}_correct` kept beside it, so every comparison pairs within-row),
`…rejudge-<tag>.summary.json` (per-arm and per-type accuracy under both
judges, item-level agreement per arm, the gold-leak exclusion with its
excluded ids, and the instrument's own cost — `cli_calls_total` counts
every call including the launch probe, `judged_calls` counts only the ones
inside the timed window, and `seconds_per_call` divides the wall time by
the latter, because the window opens after the probe), and
`…rejudge-<tag>.arms-vs-rag.json` — the *same* paired comparison the
original claim was made from, produced by `beam_within_run_pairs.py` with
`--score-key correct_<tag>`, so the two numbers come off identical
arithmetic; `--note` defaults to the standing pairing caveats so that
artifact is never written bare. An existing output is refused rather than
overwritten (`--resume` continues it, `--force` discards it), and a resume
whose `--arms` differ from the file's — in either direction, checked on
every row rather than the first — is refused too, because a column absent
from some rows reads as a run of False verdicts rather than as a gap.

**Known gap (follow-up).** Raw judge verdict text is not persisted and a
wholesale per-arm failure increments no summary counter — the same shape
as `beam_rejudge.py`, and unfixed here because closing it means re-running
the judge over rows already judged.

`--stability-sample N` judges N random (row, arm) pairs a second time. A
CLI judge, unlike the pinned q8_0 server, is not bit-reproducible, and its
own flip rate is the control floor: a judge-to-judge delta smaller than it
is not a finding. On the 500-question run above the CLI judge agreed with
itself on 0.9667 of 60 sampled pairs; the full run's three artifacts are
committed beside their source
(`…raglite-all-fresh.rejudge-opus5.jsonl`, `.summary.json`,
`.arms-vs-rag.json`) and its numbers are in
[Second judge family (2026-09-05)](#second-judge-family-2026-09-05)
above.

### Assistant-stated facts — `assistant_facts_*.txt` + `PSEUDOLIFE_BENCH_ASSISTANT_CLAIMS` (measured 2026-09-05, re-run clean 2026-09-05)

The fact spine scored almost nothing on questions whose answer the
*assistant* gave, because the shipped extraction prompt reads
assistant-stated content as not-a-fact and writes nothing down at all. Two
prompt variants that ask for those facts were measured against the shipped
prompt. Both recover that question type — the fact-only arm goes from
0.054 to 0.536 with the provenance prompt and 0.500 with the naive one —
and the knowledge-update family that would have shown the extra claims
polluting user-stated values does not go down. The safety guard that stops
an assistant-stated value from overwriting a user-stated one costs nothing
measurable. **The provenance variant then SHIPPED** (2026-09-05): the
extraction ladder was run on it — passed on the primary `qwen-27b` rung,
with the `e4b-v3` sidecar rung bimodal as it already was — and
`assistant_facts_provenance.txt` is now the shipped `_SYSTEM_PROMPT` byte
for byte. See "[The ladder gate and the adoption
decision](#the-ladder-gate-and-the-adoption-decision)" below. The naive
variant did **not** ship; it stays as the unguarded comparison arm.

> **These are the clean numbers** (tags `assist-prov2` / `assist-naive2`).
> The first measurement of both variants ran with a worked example that
> named **Miss Bee Providore** in **Bandung** — the gold answer of
> LongMemEval question `c4f10528`, a `single-session-assistant` question
> *inside the measured slice*. The example was re-cut on invented names
> and both variants were re-run over the same 164 questions on the same
> instrument; every table below is from that clean re-run. The first run
> is not deleted: its artifacts stay committed and its tables stay under
> "[Superseded — first run (contaminated worked example)](#superseded--first-run-contaminated-worked-example)"
> at the end of this section, beside the leave-one-out arithmetic that
> qualified them. See "[First run vs clean run](#first-run-vs-clean-run)"
> for what actually moved: nothing by more than four questions of 164, and
> no headline changed direction.

#### The diagnosis

On the six-type oracle run
(`longmemeval-all-oracle-qwen-27b-raglite-all-fresh.summary.json`) the
`cortex` arm scores **0.054** on `single-session-assistant` (56 q) and
**0.233** on `single-session-preference` (30 q), against `rag`'s
**0.911** and **0.533**. The row-level cause is not retrieval: **50 of
the 56** SSA sessions and **12 of the 30** SSP sessions consolidated with
`claims == 0`. Replayed
against the reproducible server, the extractor returns a well-formed
`{"claims": []}` for sessions whose whole answer lives in an
assistant turn (a restaurant recommendation, a description of a children's
book). No code filters assistant turns — the shipped claims prompt asks for
"durable, current-state facts … skip narrative, opinions" and every worked
example is a user-stated fact, so the model reads assistant-stated content
as not-a-fact.

That "returns nothing, fast" signature is also visible inside the committed
`assist-base` run, which re-extracts the same 56 sessions: its 50
zero-claim rows have a **median `extract_seconds` of 2.05**, against
**7.75** on the six rows that did produce claims. The model is not failing
to parse a hard session; it is reading it and declining.

#### The two variants and the knob

Two prompt variants test whether asking changes that, and one engine knob
decides what the extra claims are allowed to do:

| file / knob | what it changes |
|---|---|
| `evals/prompts/assistant_facts_naive.txt` | the PRE-2026-09-05 prompt base (the measured v10 artifact `ku_op_prompt_v10_stance_update.txt`, read from its file — the live `dream._BASE_SYSTEM_PROMPT` moved to v12 on 2026-09-07) verbatim + one paragraph saying assistant-asserted content is extractable, keyed to the thing described (never "the assistant"), + one worked example built from an assistant recommendation. Same claim JSON as the old prompt; no speaker field. Eval-only — it did not ship. |
| `evals/prompts/assistant_facts_provenance.txt` | the same paragraph, plus a rule that a claim carries `"speaker": "user"` or `"assistant"` **where the note makes the speaker knowable** — read off an explicit role marker when the note has one, inferred only for unmistakably assistant-produced content, omitted under doubt — and a worked example showing both values. The `[date] role: content` rendering is a convention of these eval harnesses; a production bank stores notes without a role prefix, which is why omission is the documented answer rather than a guess (speaker rule v2, 2026-09-05). **This IS the shipped `_SYSTEM_PROMPT` since 2026-09-05** — the file and the live constant are one string. |
| `PSEUDOLIFE_BENCH_ASSISTANT_CLAIMS=contender\|supersede\|drop` | what a `speaker: "assistant"` claim becomes — see below. Applied by `ladder_sweep.build_service`, stamped into the summary as `bench_env.dream.assistant_claims`. An unrecognised value aborts the run rather than silently serving the default. |

The knob is `memory.dream.assistant_claims` (product default `contender`):

- **`contender`** — the claim writes at the new `assistant` provenance
  origin, below `agent` in the tier ladder. It may create a slot or fill an
  empty one, but against a current value of any other origin it parks as a
  contender through the existing contender machinery, and it ranks after
  user-origin facts at equal similarity (×0.85, the associative spine's
  `ASSISTANT_SCORE_MULT`). Assistant-origin values are superseded by
  anything. The park is deliberately *not* gated on
  `memory.cortex.protect_provenance`, which the bench turns off.
- **`supersede`** — the label is not applied at all: the claim is an
  ordinary agent-tier dream claim, so under the bench config it overwrites
  whatever the slot held. This is the naive arm.
- **`drop`** — discard the claim before any write.

`bench_env` is stamped at **report** time, not extract time (as for the
pool knobs), so keep `PSEUDOLIFE_BENCH_ASSISTANT_CLAIMS` exported for the
`--report` invocation too — otherwise the summary records `null` for a run
that was not run at the default.

Both prompt files are generated by `evals/gen_assistant_facts_prompts.py`,
which imports from `dream.py` (since 3 December 2026 reads the daemon's
`rust/daemon/src/dream/prompts.rs`, which carries the same text) rather
than retyping anything, so the
measured artifacts and the live prompt cannot drift. Since the provenance
variant shipped (2026-09-05) the two sit on opposite sides of it:
`assistant_facts_provenance.txt` **is** the shipped system prompt byte for byte,
and `assistant_facts_naive.txt` is the pre-ship base (the measured v10
artifact, read from its file — the live `_BASE_SYSTEM_PROMPT` moved to the
v12 artifact on 2026-09-07) plus the
same instruction paragraph and a speakerless example. Both properties are
pinned byte-exact by `tests/test_assistant_provenance.py`, which also
checks a regeneration would be a no-op — edit the daemon's
`rust/daemon/src/dream/prompts.rs` (shipped tail; `dream.py` before
3 December 2026) or the generator (naive example) and re-run, never the
`.txt` by hand.
Importing the generator has no side effects; writing is behind
`__main__`.

#### The runs

One slice, five runs, `--extractor qwen-27b --dataset oracle --types
single-session-assistant,single-session-preference,knowledge-update`
(56 + 30 + 78 = **164 questions**), answered and judged by Qwen3.8-27B on
the reproducible q8_0 server. The two `*2` tags are the published runs;
the two un-suffixed variant tags are the superseded first run:

| tag | prompt file | `PSEUDOLIFE_BENCH_ASSISTANT_CLAIMS` | artifact prefix |
|---|---|---|---|
| `assist-base` | (none — the shipped prompt) | unset | `longmemeval-ssa-oracle-qwen-27b-assist-base` (SSA only; the determinism check) |
| `assist-naive2` | `assistant_facts_naive.txt` | `supersede` | `longmemeval-ssa-ssp-ku-oracle-qwen-27b-assist-naive2` |
| `assist-prov2` | `assistant_facts_provenance.txt` | `contender` | `longmemeval-ssa-ssp-ku-oracle-qwen-27b-assist-prov2` |
| `assist-naive` | the same file before the example re-cut | `supersede` | `longmemeval-ssa-ssp-ku-oracle-qwen-27b-assist-naive` (superseded) |
| `assist-prov` | the same file before the example re-cut | `contender` | `longmemeval-ssa-ssp-ku-oracle-qwen-27b-assist-prov` (superseded) |

The `rag` arm is the control: it is built from raw turns and never touches
the extractor, so any movement there across the runs is measurement noise
and bounds what the cortex/hybrid deltas can claim. It moves by **exactly
0.0000, 0 wins and 0 losses, in all twelve paired comparisons of the clean
run** — and in all twelve of the superseded one. The knowledge-update
family rides along as the pollution check — it is the family the fact
spine is tuned on, so a naive arm that buys SSA accuracy by overwriting
user-stated values should show up there as a loss.

The baseline column is the committed 2026-09-04 six-type run
(`longmemeval-all-oracle-qwen-27b-raglite-all-fresh.jsonl`) restricted to
these three types, not a fourth run. `assist-base` is what licenses that:
re-running the shipped prompt over the 56 SSA sessions reproduces the
09-04 rows exactly — **56 of 56 identical claim counts, 56 of 56
byte-identical `cortex`, `rag` and `hybrid` contexts, and 0 verdict flips
on any arm**. Same instrument, so the cross-run pairings below are paired
tests and not a comparison of two different benches.

#### Per-type accuracy

`assist-base` is the 2026-09-04 baseline; `rag` is the control arm. These
are the clean-run columns — `assist-prov2` (provenance prompt, claims park
as contenders) and `assist-naive2` (naive prompt, claims supersede).

| question type (n) | arm | `assist-base` | `assist-prov2` | `assist-naive2` |
|---|---|---|---|---|
| single-session-assistant (56) | cortex | 0.054 | **0.536** | 0.500 |
| single-session-assistant (56) | hybrid | 0.911 | **0.982** | 0.946 |
| single-session-assistant (56) | cascade | 0.893 | **0.964** | 0.929 |
| single-session-assistant (56) | rag (control) | 0.911 | 0.911 | 0.911 |
| single-session-preference (30) | cortex | 0.233 | 0.133 | 0.133 |
| single-session-preference (30) | hybrid | 0.500 | **0.533** | 0.433 |
| single-session-preference (30) | cascade | 0.467 | 0.400 | 0.400 |
| single-session-preference (30) | rag (control) | 0.533 | 0.533 | 0.533 |
| knowledge-update (78) | cortex | 0.667 | **0.731** | 0.718 |
| knowledge-update (78) | hybrid | 0.897 | 0.897 | **0.910** |
| knowledge-update (78) | cascade | 0.846 | **0.885** | 0.859 |
| knowledge-update (78) | rag (control) | 0.859 | 0.859 | 0.859 |

Over the whole 164-question slice, with mean context tokens per question
for the two measured runs:

| arm | `assist-base` | `assist-prov2` | `assist-naive2` | prov2 tokens | naive2 tokens |
|---|---|---|---|---|---|
| cortex | 0.378 | **0.555** | 0.537 | 216 | 188 |
| hybrid | 0.829 | **0.860** | 0.835 | 1296 | 1268 |
| cascade | 0.793 | **0.823** | 0.799 | 608 | 569 |
| rag (control) | 0.817 | 0.817 | 0.817 | 1072 | 1072 |

The extraction side moved the way the diagnosis predicts. Sessions
consolidating with `claims == 0`, per type:

| question type (n) | `assist-base` | `assist-prov2` | `assist-naive2` |
|---|---|---|---|
| single-session-assistant (56) | 50 | 19 | 23 |
| single-session-preference (30) | 12 | 3 | 11 |
| knowledge-update (78) | 1 | 0 | 1 |

#### Paired tests

`evals/compare_arms.py --a-file/--b-file [--types]`, 10,000 sign-flip
draws, seed 0. Δ is A minus B; W / L are questions the A run got right and
B wrong, and the reverse. `p < 0.0001` is the artifact's `p: 0.0` — no
draw of 10,000 reached the observed delta.

**`assist-prov2` vs `assist-base`**
(`compare-assist-prov2-vs-base*-pairs.json`):

| slice | arm | Δ | p | W / L |
|---|---|---|---|---|
| all 164 | cortex | **+0.177** | 0.0001 | 38 / 9 |
| all 164 | hybrid | +0.030 | 0.23 | 8 / 3 |
| all 164 | cascade | +0.030 | 0.33 | 11 / 6 |
| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |
| single-session-assistant (56) | cortex | **+0.482** | < 0.0001 | 27 / 0 |
| single-session-assistant (56) | hybrid | +0.071 | 0.12 | 4 / 0 |
| single-session-assistant (56) | cascade | +0.071 | 0.12 | 4 / 0 |
| knowledge-update (78) | cortex | +0.064 | 0.31 | 10 / 5 |
| knowledge-update (78) | hybrid | 0.000 | 1.00 | 2 / 2 |
| knowledge-update (78) | cascade | +0.038 | 0.45 | 5 / 2 |
| single-session-preference (30) | cortex | −0.100 | 0.37 | 1 / 4 |
| single-session-preference (30) | hybrid | +0.033 | 1.00 | 2 / 1 |
| single-session-preference (30) | cascade | −0.067 | 0.69 | 2 / 4 |

**`assist-naive2` vs `assist-base`**
(`compare-assist-naive2-vs-base*-pairs.json`):

| slice | arm | Δ | p | W / L |
|---|---|---|---|---|
| all 164 | cortex | **+0.159** | < 0.0001 | 33 / 7 |
| all 164 | hybrid | +0.006 | 1.00 | 4 / 3 |
| all 164 | cascade | +0.006 | 1.00 | 7 / 6 |
| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |
| single-session-assistant (56) | cortex | **+0.446** | < 0.0001 | 25 / 0 |
| single-session-assistant (56) | hybrid | +0.036 | 0.51 | 2 / 0 |
| single-session-assistant (56) | cascade | +0.036 | 0.51 | 2 / 0 |
| knowledge-update (78) | cortex | +0.051 | 0.39 | 8 / 4 |
| knowledge-update (78) | hybrid | +0.013 | 1.00 | 2 / 1 |
| knowledge-update (78) | cascade | +0.013 | 1.00 | 4 / 3 |
| single-session-preference (30) | cortex | −0.100 | 0.24 | 0 / 3 |
| single-session-preference (30) | hybrid | −0.067 | 0.51 | 0 / 2 |
| single-session-preference (30) | cascade | −0.067 | 0.61 | 1 / 3 |

**`assist-prov2` vs `assist-naive2`** — the guard's own cost
(`compare-assist-prov2-vs-naive2*-pairs.json`):

| slice | arm | Δ | p | W / L |
|---|---|---|---|---|
| all 164 | cortex | +0.018 | 0.68 | 13 / 10 |
| all 164 | hybrid | +0.024 | 0.34 | 7 / 3 |
| all 164 | cascade | +0.024 | 0.42 | 9 / 5 |
| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |
| single-session-assistant (56) | cortex | +0.036 | 0.72 | 5 / 3 |
| single-session-assistant (56) | hybrid | +0.036 | 0.51 | 2 / 0 |
| single-session-assistant (56) | cascade | +0.036 | 0.62 | 3 / 1 |
| knowledge-update (78) | cortex | +0.013 | 1.00 | 7 / 6 |
| knowledge-update (78) | hybrid | −0.013 | 1.00 | 2 / 3 |
| knowledge-update (78) | cascade | +0.026 | 0.72 | 5 / 3 |
| single-session-preference (30) | cortex | 0.000 | 1.00 | 1 / 1 |
| single-session-preference (30) | hybrid | +0.100 | 0.24 | 3 / 0 |
| single-session-preference (30) | cascade | 0.000 | 1.00 | 1 / 1 |

#### First run vs clean run

The re-run existed to get a leaked gold string out of the extraction
prompt, so the honest thing to report is how much taking it out actually
moved. Not much. Across the per-type headline cells and the whole-slice
ones, the largest single move is **four questions of 164**
(`assist-prov2`'s slice `cascade`, 0.799 → 0.823); every other move is one
or two questions. No headline changed direction, and the `rag` control is
0.817 in the first run and 0.817 in the clean one.

| headline | first run | clean run | move |
|---|---|---|---|
| SSA cortex, provenance | 0.518 | 0.536 | +1 question |
| SSA cortex, naive | 0.500 | 0.500 | unchanged |
| SSA hybrid, provenance | 0.964 | 0.982 | +1 question |
| SSA hybrid, naive | 0.929 | 0.946 | +1 question |
| KU cortex, provenance | 0.744 | 0.731 | −1 question |
| KU cortex, naive | 0.705 | 0.718 | +1 question |
| KU hybrid, provenance | 0.923 | 0.897 | −2 questions |
| KU hybrid, naive | 0.885 | 0.910 | +2 questions |
| SSP cortex, provenance | 0.100 | 0.133 | +1 question |
| SSP cortex, naive | 0.167 | 0.133 | −1 question |
| slice cortex, provenance | 0.549 | 0.555 | +1 question |
| slice cascade, provenance | 0.799 | 0.823 | +4 questions |

The paired headline moved the same way. SSA `cortex` for the provenance
arm goes +0.464 → **+0.482** (26 → 27 questions won, still zero lost);
for the naive arm it is **+0.446** in both runs, the same 25 / 0. The
zero-claim counts barely move either: provenance 20 → **19** on SSA and
4 → **3** on SSP, naive unchanged at 23 and 11.

**The leave-one-out read published with the first run was conservative,
not optimistic.** Dropping `c4f10528` arithmetically took the provenance
SSA `cortex` gain to +0.455 and the naive arm's SSA `hybrid` and
`cascade` gains to exactly 0.0000. Removing the leak for real gives
**+0.482** and **+0.036** instead — better than the leave-one-out
estimate on both. The reason is visible on the question itself:
**`c4f10528` is cortex-, hybrid- and cascade-correct in both clean arms**,
extracted under a prompt whose worked example is built on invented names
and never mentions the gold. The contamination did not manufacture that
win; it made the win unprovable, which is a different thing, and the
leave-one-out row over-corrected by discarding it.

One qualification survives the re-cut, and it is the same shape as before:
the example's *attribute* name `signature dish` is ordinary English rather
than a registered token, and it still turns up in the `assist-naive2`
rows — only on `c4f10528` itself, where the extractor minted
`Miss Bee Providore — signature dish: Miss Bee's Nasi Goreng` from the
session's own text. The value is the session's; the attribute schema is
the prompt's. The example's four invented proper nouns
(`The Quillon Larder`, `Fendrick Row`, `Marrowgate`, `pepper-brisket bun`)
occur **0 times** in either clean run's rows, and
`tests/test_assistant_provenance.py` greps every registered example token
against both LongMemEval dataset files, so the leak class itself cannot
recur.

#### The read

Stated plainly, because the result is not the one the change was designed
to argue for:

- **Both variants recover `single-session-assistant`**, from 0.054 to
  **0.536** (`assist-prov2`) and **0.500** (`assist-naive2`) on the
  fact-only arm — paired **+0.482** and **+0.446**, both p < 0.0001, 27
  and 25 questions won against **zero** lost. Asking for assistant-stated
  facts is what moved the number; the guard is not what moved it.
- **The pollution the naive arm was expected to cause is not detectable in
  accuracy at this n.** The knowledge-update canary is flat-to-up under
  both variants (naive2 cortex +0.051, hybrid +0.013; prov2 cortex +0.064,
  hybrid 0.000), and none of those deltas is significant. On this
  evidence the case for the provenance guard is **not** an accuracy case.
- **The guard's case is the safety property**: an assistant-stated value
  can never overwrite a value of any other origin — it parks as a
  contender — and that costs nothing measurable. Head to head, `prov2`
  leads `naive2` on every fact-reading arm directionally but not
  significantly (slice hybrid +0.024, 7 W / 3 L, p = 0.34; slice cortex
  +0.018, 13 / 10). A delta this size is inside what this bench can
  resolve, so read it as "no measured cost", not as "the guard is better".
- **`single-session-preference` is the one type both variants hurt** on
  the fact-only arm: cortex 0.233 → **0.133** under both, a paired −0.100
  either way — three questions of thirty. Preferences are facts about the
  *user*, and the added instruction pulls extraction toward the thing
  being described instead. The hybrid arm splits (prov2 0.533 against
  naive2 0.433), so once turns are in the context the guarded variant is
  the one that does not lose ground. Nothing here is significant at
  n = 30, but it is the only consistent negative and it should not be
  rounded away.
- **The `rag` control moved by 0.0000 with 0 wins and 0 losses in all
  twelve comparisons**, so none of the above is a run-to-run measurement
  artifact.

#### The ladder gate and the adoption decision

A LongMemEval slice that takes the fact-only
arm on `single-session-assistant` from 0.054 to **0.536** says the prompt
finds more facts; the **extraction ladder** (`evals/ladder_sweep.py`) says
whether the facts it finds are the right ones — gold recoverability and
stale leakage on the knowledge-update corpus. It is the gate a dream-path
prompt change must pass, deliberately not covered by
`evals/regression_gate.ps1`.

It ran on 2026-09-05, two rungs, each with a pre arm (the then-shipped
prompt) and a post arm (`assistant_facts_provenance.txt`), same harness,
same corpus, same extractor endpoint. `naive-rag.json` sets the bar —
gold 0.7, stale 0.3, 58.3 tokens/query, so the token budget is **34.98**:

| rung | arm | `gold_recoverable` | `stale_leak` | tokens/query | claims / inserted | artifact |
|---|---|---|---|---|---|---|
| `qwen-27b` | pre | 1.0 | 0.0 | 13.4 | 16 / 16 | `qwen-27b-assistprompt-pre.json` |
| `qwen-27b` | post (rule v1, superseded) | 1.0 | 0.0 | 14.2 | 16 / 16 | `qwen-27b-assistprompt-post.json` |
| `qwen-27b` | post (rule v2, the shipped text) | 1.0 | 0.0 | 13.4 | 16 / 16 | `qwen-27b-assistprompt-post2.json` |
| `e4b-v3` | pre | 1.0 | **1.0** | **39.7** | 16 / 16 | `e4b-v3-assistprompt-pre.json` |
| `e4b-v3` | post (rule v1, superseded) | 1.0 | 0.1 | 14.8 | 19 / 18 | `e4b-v3-assistprompt-post.json` |
| `e4b-v3` | pre, rep 2 | 1.0 | **1.0** | **39.7** | 16 / 16 | `e4b-v3-assistprompt-pre-rep2.json` |
| `e4b-v3` | post (rule v1, superseded), rep 2 | 1.0 | 0.1 | 14.8 | 19 / 18 | `e4b-v3-assistprompt-post-rep2.json` |

**`qwen-27b` clears the ladder on all three arms.** The consolidation tally
is identical across every one of them (26 pulled, 16 claims, 16 inserted,
0 superseded), and the only movement anywhere is the rule-v1 arm's 13.4 →
14.2 tokens/query, 41% of the budget. On the text that actually ships —
rule v2, the `post2` row — even that movement is gone. That is the gate
the ship rests on, and `assistant_facts_provenance.txt` became the shipped
`_SYSTEM_PROMPT` on the strength of it.

**The rule-v1 post rows were superseded the same day by the merge review;
the `post2` row is the re-gate on the text that ships.** Rule v1 told the
model "Each note begins with its role, so read the role there; never guess
it, and never omit the field" — false on a production bank, where
`OpenAICompatExtractor.extract` numbers the raw entry text and writes no
role prefix (the `[date] role: content` shape belongs to these harnesses).
Rule v2 asks for the marker where a note has one, allows an inference only
for unmistakably assistant-produced content, and makes omission the answer
under doubt. The shipped `_SYSTEM_PROMPT` is rule v2, so the primary rung
was re-run on it (2026-09-05) from the branch worktree with the
now-deleted Python sweep (historical: the Rust `ladder_sweep.py` refuses
`--system-prompt-file`) as:

```
PYTHONPATH=. python evals/ladder_sweep.py --rung qwen-27b \
    --out-tag assistprompt-post2 \
    --system-prompt-file evals/prompts/assistant_facts_provenance.txt
```

landing as `evals/results/qwen-27b-assistprompt-post2.json`. It reads gold
1.0, stale 0.0, **13.4 tokens/query** on the same 16 / 16 tally — rule v2
is **token-identical to the shipped prompt** on this rung, where rule v1
read 14.2. The `pre` arm was not re-run and did not need to be: it is the
same shipped-prompt baseline either way, which is what makes the pairing
valid. The rule-v1 rows stay in the table, labelled superseded, rather
than being deleted or overwritten.

That arm has its own paired verdict,
`ladder-assistprompt-post2-paired-verdict-threshold.json`, from
`ladder_pair_compare.py --mode threshold --rungs qwen-27b --tag
assistprompt --post-suffix post2` (the `--post-suffix` option exists so a
re-gate can be verdicted without renaming the run it supersedes). It reads
`gate: PASS`, `no_regression_gate: PASS`, `cleared: true` and
`failed_checks: []`, with `identical: true` and an empty `differences` —
so this arm also passes the stricter identity predicate that the rule-v1
run failed on tokens alone. `e4b-v3` was not re-run, so the earlier
threshold verdict remains the only evidence for that rung.

**Only the `post2` file carries a `bench_env` stamp.**
`ladder_sweep.run_rung` began recording the resolved dream policy that
same day, so `qwen-27b-assistprompt-post2.json` is the first ladder
artifact to say which one it ran under:
`bench_env.dream.assistant_claims: "contender"`. Every other row in the
table above — both `qwen-27b` rule-v1 arms and all four `e4b-v3` files —
predates the stamp and carries **no `bench_env` key at all**; their policy
has to be read from the run date and the tree, not off the artifact.

**`e4b-v3` is bimodal, its baseline arm fails the ladder's own bar, and its
two arms are not established as independent** — read the rung as "no
evidence of regression" and nothing further. The mode split predates this
prompt: on the shipped prompt alone, `e4b-v3-stale-rep2.json` and
`-rep3.json` sit at 16 claims / stale 1.0 / 39.8 tokens, while
`e4b-v3.json`, `-stale-rep1`, `-stale-rep4-fresh` and the three
`-warmrep-p*` files sit at 19–26 claims / stale 0.1–0.2 / 16.6–20.5
tokens.

The four `e4b-v3` rows were **not** produced by `evals/ladder_replicate.py`.
They are plain `ladder_sweep --rung e4b-v3 --out-tag …` passes against the
live sidecar container — the deployed fallback extractor on this install,
which is why it was not restarted between passes and why its lifecycle
across them went unrecorded. Three consequences:

- **Within-arm agreement is not confirmation.** The extractor serves at
  temperature 0 with the request prompt cache pinned off, so two passes of
  one arm agreeing is the expected result, not evidence that the arm
  survives an environment change. It bounds nothing.
- **The pre arm landed in the warm-container mode.**
  `ladder_replicate.py` (frozen Python, deleted on 29 November 2026)
  existed for exactly this fingerprint and its docstring named it: stale_leak 1.0 on passes 2–3 against 0.1 on every
  fresh-container pass (evlora, 2026-08-08). Stale 1.0 with 39.7 tokens
  *is* that signature, so container state is a live alternative
  explanation for the whole pre/post gap, and the arms cannot be read as
  independent samples of a prompt effect.
- **Nothing is claimed for the prompt on this rung** — not the stale_leak
  difference, not the token drop.

Something did move, though: **14.8 tokens/query is a value this rung has
never produced before.** Every other committed `e4b-v3` ladder file sits at
16.6–20.5 (good mode) or 39.7–39.8 (warm mode). The direction of that move
is unattributable between prompt and container state on this evidence.

One detail of the post rows is worth naming because the artifact cannot
settle it: **19 claims against 18 inserted**, where every previous
good-mode run of this rung (`e4b-v3.json`, `-stale-rep1`,
`-stale-rep4-fresh`) inserted all 19. So one claim reached the write path
and became no row. The likely route is the one this prompt newly opens — a
`speaker: "assistant"` label on a corpus with no role markers at all,
parking the claim as a contender (or, for a retraction, being dropped) —
but the rung artifact does not record it: `ladder_sweep`'s tally sums
`pulled/claims/inserted/superseded/literal_*` and drops `dream_run`'s
`contested` and `confirmed`, and the run kept no per-claim detail. A
duplicate of an already-current value (`confirmed`) is the other candidate
and cannot be excluded. Rung artifacts now stamp the resolved
`memory.dream.assistant_claims` policy in `bench_env`, so a future run at
least says which policy could have produced such a gap.

The verdict is therefore "no evidence of regression", and that the sidecar
has a mode failing the ladder at all remains a **separate, pre-existing
finding**. Settling either question means re-running the rung with a fresh container
per pass, as the deleted `ladder_replicate.py` did, against a candidate
container rather than the deployed one.

Three verdict artifacts are committed. The first two cover the rule-v1
run and disagree on purpose; the third is the rule-v2 re-gate described
above:

- `ladder-assistprompt-post2-paired-verdict-threshold.json` — the
  `qwen-27b` re-gate on the shipped text, `gate: PASS` /
  `no_regression_gate: PASS`, `differences: {}`. It covers that one rung
  only.
- `ladder-assistprompt-paired-verdict-threshold.json` —
  `ladder_pair_compare.py --mode threshold`, the predicate for a change
  expected to move the numbers. `gate: FAIL` (the `e4b-v3` **pre** arm,
  `failed_checks: ["pre.stale_leak", "pre.tokens_per_query"]`),
  `no_regression_gate: PASS`, `rungs["qwen-27b"].cleared: true`.
- `ladder-assistprompt-paired-verdict.json` — the same run under the
  **identity** predicate, kept exactly as it ran. It says `gate: FAIL`,
  and that verdict is **not** a finding about this prompt: identity mode
  was written for the chip-5 gate (PR #245), where the change was
  predicted inert on an unlabelled corpus, so *any* difference is a bug.
  Its sole `differences` entry on `qwen-27b` is
  `tokens_per_query 13.4 → 14.2` — a move the ladder's own rule permits
  five times over. Two things about the file itself, so it is not misread:
  it compared the **default** rung pair, `floor` and `qwen-27b` (`--rungs`
  did not exist when it ran), and its `floor` rung reads `missing` because
  no `floor-assistprompt-{pre,post}.json` were ever produced — the floor
  rung was never run, not excluded. It also predates the `mode` key that
  `ladder_pair_compare.py` now writes, so it carries no `mode` field; a
  re-run of the same command would emit `"mode": "identity"`. Applying it
  to a prompt change was the wrong bar, and threshold mode exists because
  of it.

What the ship changes and does not: the `assistant` origin, the
unconditional contender park, the ×0.85 demotion and
`memory.dream.assistant_claims` are all live on the default path now. The
live bank's existing facts are untouched. One deployment caveat: an
install whose extractor is a CLI shim launched with `--system-prompt-file`
(the default for `ops/install-shim-autostart.ps1`, which passed
`evals/prompts/sonnet_extractor_v2.md` when this was written — v4 from
2026-09-05, v5 since 2026-09-07) **replaces the shipped prompt
prefix with that file**, so the change reaches such an install only via
the fallback sidecar. Giving the Sonnet override prompt the same
instruction is a separate change needing its own gate.

#### What these numbers do not cover

- **Every LongMemEval accuracy in this section came from the `qwen-27b`
  extractor.** Neither prompt variant has been run on that slice with the
  `e4b-v3` sidecar; the sidecar's only evidence here is the ladder rung
  above, a 26-note corpus rather than 164 questions. Nothing in the SSA
  recovery finding transfers to a sidecar-served install by measurement.
- **On the maintainer's install the flip is close to a no-op until the
  shim follow-up lands.** Resolved from the deployed config —
  `ops/.env` sets `PSEUDOLIFE_DREAM_BASE_URL` to the host CLI shim on
  `:8082`, `PSEUDOLIFE_DREAM_FALLBACK_BASE_URL` to the in-stack sidecar,
  and `PSEUDOLIFE_DREAM_EXTRACTOR_MODE=auto` (the same default
  `ops/docker-compose.yml` supplies) — `auto` probes the primary per dream
  and reaches the sidecar **only when the shim is unreachable**. The shim
  replaces the shipped prompt prefix with `sonnet_extractor_v2.md`, so
  until that override file carries the same instruction the new prompt
  serves approximately nothing on this install. (That follow-up has since
  landed: `sonnet_extractor_v4.md` carried the same blocks from 2026-09-05
  — the gate in the next section — and `sonnet_extractor_v5.md`, the shim
  default since 2026-09-07, still does.)
- **Restart the shim after `ops/update.ps1`.** A shim process holds the
  `_SYSTEM_PROMPT` of the tree it was launched from and swaps exactly that
  prefix (`evals/claude_shim.py`, `system.startswith(_SYSTEM_PROMPT)`).
  After a deploy that changes the constant, a still-running shim either
  splices its own file onto the *new* tail (when the new prompt still
  starts with the old constant, as on 2026-09-05) or stops overriding at
  all (when it does not, as after the rule-v2 rewrite). Both are unmeasured
  hybrids; a restart resolves either.
- **The `e4b-v3` fine-tune predates the prompt it is served.** Its training
  data was generated before the v10 update-anchored base, so serving-time
  prompt drift is pre-existing; this change widens it by the
  assistant-facts tail — about 1,840 characters (~460 tokens) on top of a
  3,273-character base.
- **Sidecar context headroom is fine on this corpus and unmeasured at the
  largest batch.** The shipped system prompt grew from 3,273 to 5,114
  characters (~1,300 tokens) against the sidecar's `--ctx-size 8192`
  (`ops/Dockerfile.extractor`, `ops/docker-compose.yml`); the 26-entry
  ladder ran clean at that size. A full 100-entry dream batch of long notes
  has not been measured against the smaller window.

#### The CLI shim's own prompt — a second gate, on the deployed path

The gate above measured the prompt the *daemon* sends. On the maintainer's
install the daemon does not get the last word: `ops/.env` points
`PSEUDOLIFE_DREAM_BASE_URL` at `host.docker.internal:8082/v1`, which is the
Claude CLI shim, and `ops/install-shim-autostart.ps1` launches that shim
with `--system-prompt-file`. That flag **replaces** the shipped
`_SYSTEM_PROMPT` prefix (keeping only the appended vocab/known-facts
hints), so an instruction added to `dream.py` reaches such an install only
through the fallback sidecar. The assistant-facts blocks shipped on
2026-09-05 landed in exactly that blind spot, which the section above flags
as needing its own gate. This is that gate.

`evals/prompts/sonnet_extractor_v4.md` is the v2 body plus the same three
shipped blocks, composed by `evals/gen_shim_prompt.py` from `dream.py`'s
own constants (from the daemon's `rust/daemon/src/dream/prompts.rs` since
3 December 2026, which carries the same text) — the shim path and the
daemon path cannot drift in what they ask for. It is **v4, not v3**: `sonnet_extractor_v3.md` is an unrelated,
never-adopted 2026-08-02 lineage (coverage mandates), and v2 is the file the
deployed config actually names.

The run, 2026-09-05, on the `opus-5` rung — the Max-plan CLI shim on its
**dedicated port 8083**, serving `claude-opus-5`, which is the model
`ops/install-shim-autostart.ps1` defaults to. The rung exists precisely so
"the production sonnet shim on :8082 is never repurposed mid-run"; the live
shim was never started, stopped or reconfigured. The prompt variant is set
on the **shim** (`--system-prompt-file` at launch), not via the ladder's own
flag, because the shim is what replaces the prompt. `naive-rag.json` sets
the bar — gold 0.7, stale 0.3, 58.3 tokens/query, so the token budget is
**34.98**:

| arm | prompt | `gold_recoverable` | `stale_leak` | tokens/query | claims / inserted | artifact |
|---|---|---|---|---|---|---|
| pre | v2 | 1.0 | 0.0 | 15.2 | 16 / 16 | `opus-5-shimprompt-pre.json` |
| post | v4 | 1.0 | 0.0 | 16.1 | 16 / 16 | `opus-5-shimprompt-post.json` |
| pre, rep 2 | v2 | 1.0 | 0.0 | 14.0 | 16 / 16 | `opus-5-shimprompt-pre-rep2.json` |
| post, rep 2 | v4 | 1.0 | 0.0 | 14.8 | 16 / 16 | `opus-5-shimprompt-post-rep2.json` |

**The two `post` rows are superseded.** They measured v4 while it carried
speaker rule v1, which the same day's merge review rewrote; the re-gate under
"[Re-gated under speaker rule v2](#re-gated-under-speaker-rule-v2-2026-09-05)"
below replaces them. The `pre` rows still stand — the v2 comparator carries
none of the assistant blocks, so the rule rewrite cannot reach it.

**The gate passes on both predicates.**
`ladder-shimprompt-paired-verdict-threshold.json` reads `gate: PASS`,
`no_regression_gate: PASS`, `rungs["opus-5"].cleared: true`,
`failed_checks: []`. Quality is pinned across all four runs: gold 1.0,
stale 0.0, and an identical consolidation tally every time (26 pulled, 16
claims, 16 inserted, 0 superseded).

**The token move is inside the noise, and the replicates are what say so.**
The verdict's `differences` block reports `tokens_per_query 15.2 → 16.1`,
which the ladder's own rule permits twice over. But the replicates show the
*same prompt* spanning 14.0–15.2 (pre) and 14.8–16.1 (post): the arms'
ranges overlap, and the 0.85 gap between arm means is smaller than either
arm's own 1.2–1.3 spread. The shim rung is a CLI-served model and is not
bit-reproducible, so a single run per arm could not have distinguished the
two — nothing is claimed for the difference in either direction. Both arms
sit at ~45% of the token budget.

What this changes: `ops/install-shim-autostart.ps1`, its `.sh` sibling and
the manual-start hints in `ops/install.{ps1,sh}` defaulted to v4 from this
gate until 2026-09-07, when the default moved on to v5 ("Re-cut on invented
names" below). The
Codex shim (`ops/install-codex-shim-autostart.ps1`) passes **no** prompt
file on purpose, so it already runs the shipped `_SYSTEM_PROMPT` and needed
no change. An existing install picks the new prompt up when the autostart is
re-installed or the shim is restarted with the new file — rebuilding the
daemon image alone does not reach the shim path.

##### Re-gated under speaker rule v2 (2026-09-05)

The four rows above measured v4 while it still carried **speaker rule v1**,
which told the model that "each note begins with its role". The same day's
merge review found that premise false on a real bank — only the eval
harnesses write a `role:` prefix — and rewrote `_ASSISTANT_SPEAKER_RULE` to
read a marker where the note carries one, infer only where the note is
unmistakably the assistant speaking, and OMIT the field under doubt.
`sonnet_extractor_v4.md` is generated from that constant, so the file the
shim is launched with changed and the gate above stopped describing it.
Only the POST arm was re-run: the `pre` comparator is v2, which carries none
of the assistant blocks, so the rule rewrite cannot reach it. Same rung,
same corpus, same dedicated port 8083; **the gate run neither started,
stopped nor reconfigured the live shim on :8082**. That is the claim the
rung's isolation supports, and it is narrower than the one first written
here ("was again never started, stopped or reconfigured"), which was not
true of the window: the maintainer restarted the shim's scheduled task at
13:17, two minutes before this verdict was first written (`generated_at:
2026-09-05T13:18:50`; the file now carries a later stamp — see the sha note
above, which explains why it was regenerated). The rung is isolated
because it never addresses :8082 at all — not because nothing else on the
machine touched it.

| arm | prompt | speaker rule | `gold_recoverable` | `stale_leak` | tokens/query | claims / inserted | artifact |
|---|---|---|---|---|---|---|---|
| pre | v2 | none | 1.0 | 0.0 | 15.2 | 16 / 16 | `opus-5-shimprompt-pre.json` |
| pre, rep 2 | v2 | none | 1.0 | 0.0 | 14.0 | 16 / 16 | `opus-5-shimprompt-pre-rep2.json` |
| post2 | v4 | v2 | 1.0 | 0.0 | 15.5 | 16 / 16 | `opus-5-shimprompt-post2.json` |
| post2, rep 2 | v4 | v2 | 1.0 | 0.0 | 14.8 | 17 / 17 | `opus-5-shimprompt-post2-rep2.json` |

**The gate still passes on both predicates**, on the rule-v2 verdict
`ladder-shimprompt-rule2-paired-verdict-threshold.json` (`post_arm: post2`):
`gate: PASS`, `no_regression_gate: PASS`, `rungs["opus-5"].cleared: true`
and `failed_checks: []`. Gold stays 1.0 and stale 0.0 on both replicates, so
the quality claim the default flip rests on survives the rule rewrite.

**What does not carry over is the identical tally.** Under rule v1 all four
runs consolidated 26 pulled / 16 claims / 16 inserted / 0 superseded. Under
rule v2 the second replicate returned **17 claims and inserted all 17** —
same corpus, one extra claim, nothing lost, since `claims == inserted` in
every run under both rules. "An identical consolidation tally every time" is
therefore a statement about the rule-v1 runs only, and is not restated here.
A one-claim move across two replicates of a rung that is not
bit-reproducible is not evidence in either direction; it is reported because
the artifact shows it. `bench_env.dream.assistant_claims` reads `contender`
on both new runs, so the write policy is not a hidden term in the move.

**The token move stays inside the noise.** The rule-v2 verdict's
`differences` block reports `tokens_per_query 15.2 → 15.5`. Across
replicates the post2 arm spans 14.8–15.5 against the pre arm's 14.0–15.2:
the ranges overlap, and the 0.55 gap between the arm means (14.6 pre, 15.15
post2) is smaller than the pre arm's own 1.2 spread. All four runs sit under
45% of the same 34.98 token budget. Nothing is claimed for the difference.

The rule-v1 verdict and its two `post` artifacts stay committed — a
superseded number keeps its evidence. `evals/ladder_pair_compare.py` gained
`--post-suffix` for exactly this shape of re-run: a re-gate that keeps the
pre arm writes `…-post2.json`, and without the flag the tool would read the
superseded `…-post.json` sitting beside it.

**The two verdicts have different `pre`/`post` sha blocks, on purpose.** The
rule-v1 verdict records `sha: 0b02e5ea` for both arms and the rule-v2 one
`sha: null, sha_source: "unstamped"`. Neither is a correction of a number:
the field used to hold each worktree's HEAD **at compare time**, which for a
re-gate out of one worktree is the same string for both arms and is neither
arm's — the rule-v2 verdict claimed `7083bc33` for a `pre` arm produced at
`0b02e5ea`. It now reads `git_rev` off each arm's own artifacts, which these
runs predate, so the honest answer is `null` with the reason named. Rung
files written by `ladder_sweep.py` from that change onward carry the stamp;
every artifact already in the tree, these four included, does not. Only the
sha blocks
and `generated_at` differ from the verdict as first written; every metric,
tally and gate result is unchanged, the verdict being a pure function of the
run artifacts.


##### Re-cut on invented names (2026-09-07)

v4 inherits the v2 body's two worked examples verbatim, and one of them
names a LongMemEval answer (the disclosure below). The daemon's prompt paid
that debt on 2026-09-07 with the v12 base; `sonnet_extractor_v5.md` pays it
on the shim path the same way — `evals/gen_shim_prompt.V5_RECUTS` transposes
the v12 re-cut onto the v2 wording (`road bike` → `penny-farthing`;
`Northern Flicker` / `32` / `at the park` → `Gallowmere Teal` / `41` /
`Kelmarsh Reserve`), and nothing else changes: same rules, same blocks,
same JSON shape. The invented names are the ones already registered in
`gen_assistant_facts_prompts.BASE_EXAMPLE_TOKENS`, so one registry and one
zero-occurrence grep cover both paths. v2 and v4 are not edited — each is
the pre arm of a committed gate.

Same instrument as the two gates above: the `opus-5` rung on its dedicated
port 8083, two replicates per arm, the prompt set on the shim at launch, the
live `:8082` shim never addressed. `naive-rag.json` sets the same bar (token
budget 34.98).

| arm | prompt | `gold_recoverable` | `stale_leak` | tokens/query | claims / inserted | artifact |
|---|---|---|---|---|---|---|
| pre | v4 | 1.0 | 0.0 | 15.7 | 16 / 16 | `opus-5-shimv5-pre.json` |
| pre, rep 2 | v4 | 1.0 | 0.0 | 14.1 | 16 / 16 | `opus-5-shimv5-pre-rep2.json` |
| post | v5 | 1.0 | 0.0 | 14.3 | 16 / 16 | `opus-5-shimv5-post.json` |
| post, rep 2 | v5 | 1.0 | 0.0 | 14.5 | 16 / 16 | `opus-5-shimv5-post-rep2.json` |

**The gate passes on both predicates.**
`ladder-shimv5-paired-verdict-threshold.json` reads `gate: PASS`,
`no_regression_gate: PASS`, `rungs["opus-5"].cleared: true` and
`failed_checks: []`. Gold 1.0, stale 0.0 and the same consolidation tally
(26 pulled, 16 claims, 16 inserted, 0 superseded) on all four runs, so the
re-cut cost nothing the ladder can see.

**The token move is inside the noise.** The verdict's `differences` block
reports `tokens_per_query 15.7 → 14.3`; across replicates the pre arm spans
14.1–15.7 and the post arm 14.3–14.5, so the ranges overlap and the post
arm sits inside the pre arm's own spread. Nothing is claimed for the
difference. All four runs sit under 45% of the same 34.98 token budget.

**What the ladder cannot see, said plainly.** The bank's own record is that
this ladder saturates on prompt changes (v5, v8 and v9 of the op prompt all
read 1.0 / 0.0 while the KU-oracle bench moved). It is the right instrument
here only because the v4 → v5 diff is six token substitutions and no rule
change — the shape of edit the KU-oracle gates for the v12 base (#279,
#280) already measured on the daemon path. A shim prompt change that alters
a rule needs the KU-oracle paired gate, not this table.

##### Opus 5.5 against Opus 5 on the shim (2026-09-28)

The same instrument, asked whether `claude-opus-5-5` extracts as well as
`claude-opus-5` on the Claude shim with the v5 prompt: the `opus-5` rung on
port 8083, two replicates per arm, only the model the shim served changed.
The arm files cannot show that change (they record the rung, `opus-5`, and
the alias the daemon asks for, `extractor`), so the verdict carries it:
its `served_model` field reads `claude-opus-5` for the pre arm and `claude-opus-5-5` for the post arm,
from the shim's serving lines recorded at run time. A first post attempt was
discarded because the old shim still held the port.

| arm | served model | `gold_recoverable` | `stale_leak` | tokens/query | claims / inserted | artifact |
|---|---|---|---|---|---|---|
| pre | claude-opus-5 | 1.0 | 0.0 | 14.8 | 16 / 16 | `opus-5-opus55-pre.json` |
| pre, rep 2 | claude-opus-5 | 1.0 | 0.0 | 13.9 | 16 / 16 | `opus-5-opus55-pre-rep2.json` |
| post | claude-opus-5-5 | 1.0 | 0.0 | 13.7 | 17 / 17 | `opus-5-opus55-post.json` |
| post, rep 2 | claude-opus-5-5 | 1.0 | 0.0 | 14.8 | 16 / 16 | `opus-5-opus55-post-rep2.json` |

**The gate passes, at the ceiling.**
`ladder-opus55-paired-verdict-threshold.json` reads `gate: PASS` and `no_regression_gate: PASS`,
with `rungs["opus-5"].cleared: true`: both arms
beat naive RAG inside its token budget and the post arm goes backwards on
neither quality metric. Both arms sit at the ladder ceiling on every run and
the token ranges (pre 13.9–14.8, post 13.7–14.8) overlap, so the ladder
cannot tell the two models apart. That is what licensed moving the
Claude-shim default to `claude-opus-5-5` (maintainer decision, 2026-09-29):
no regression, not a measured improvement.

The run artifacts carry `git_rev … 0e1338be-dirty`: the four runs were made
from the working tree that became this change, before it was committed —
the v4 file is byte-identical to master's and the v5 file is the one
committed beside them. `bench_env.dream.assistant_claims` reads `contender`
on every run.

What this changes: `ops/install-shim-autostart.ps1`, its `.sh` sibling and
the manual-start hints in `ops/install.{ps1,sh}` now default to v5. An
existing install picks it up when the autostart is re-installed or the shim
is restarted with the new file; the daemon image is not involved.

##### The extraction prompt names a benchmark answer (disclosed 2026-09-05; the shipped prompt re-cut 2026-09-07; the shim default re-cut the same day)

**Superseded for the daemon path on 2026-09-07.** The v12 base re-cut the
example on invented tokens (`ku_op_prompt_v12_count_source_example.txt`;
gates in the table above and `prompt-recut-v12prov-ku-paired-verdict.json`
for the composite that ships), so `dream._BASE_SYSTEM_PROMPT`,
`_SYSTEM_PROMPT` and `assistant_facts_provenance.txt` no longer carry it and
`gen_assistant_facts_prompts.KNOWN_CORPUS_COLLISIONS` is empty. **Superseded
for the shim path the same day**: the launchers now default to
`sonnet_extractor_v5.md`, which re-cuts both examples ("Re-cut on invented
names" above), so no deployed path carries it. `sonnet_extractor_v2.md`,
`v4` and the eval-only `assistant_facts_naive.txt` still do — each is the
committed arm of a gate and is not edited; that debt lives in
`evals/gen_shim_prompt.py`, beside the files that carry it. The text below
is the disclosure as written on 2026-09-05.

`sonnet_extractor_v4.md` is the v2 body plus the shipped assistant-facts
blocks. The guard that shipped with it grepped only the four registered
invented tokens — the names the 2026-09-05 provenance example made up —
while claiming to cover the whole prompt. It does now, and the wider scan
found something the narrow one could not. The finding turned out to be
bigger than the shim: it starts in `dream.py`, so it reaches every
extractor, and this section was rewritten once already for saying otherwise.

**The SHIPPED prompt named a LongMemEval answer (until 2026-09-07).** The
"COUNTS, TOTALS, AND QUANTITIES ARE NEVER MEMBERS" example reads *"[5] saw a
Northern Flicker today, that makes 32 species at the park now"* and yields the
value `32`. LongMemEval question `affe2881` (knowledge-update) asks how many
bird species the user has seen in their local park; its gold answer is `32`,
and all 13 occurrences of "Northern Flicker" in **each** dataset file sit
inside that question's own sessions.

It was **not** a shim-only debt, though the first cut of this note said so. The
example lived in `dream._BASE_SYSTEM_PROMPT` (shipped 2026-08-01), hence in
`_SYSTEM_PROMPT`, in `assistant_facts_provenance.txt`, and — via the v2 body —
in `sonnet_extractor_v2.md` and `v4`. Every extraction run from then until the
v12 re-cut had it, on every extractor: the CPU sidecar, both CLI shims, and
every ladder rung. Since 2026-09-07 it is a shim-lineage debt only.

What this does and does not affect:

- **The paired gates above are immune.** Both arms carry the identical text, so
  the example cannot move a pre-vs-post difference. Every number in the two
  tables above stands as measured, and the same holds for any paired
  comparison whose arms share the prompt.
- **Absolute accuracies are what is suspect**, on that one question, in any run
  since 2026-08-01.
- **Neither carrier is re-cut here.** `sonnet_extractor_v2.md` is the `pre` arm
  of a committed gate; editing it would retroactively change what that gate
  compared. And re-cutting `dream.py`'s example changes the shipped extraction
  prompt, which needs its own ladder gate. Recording the debt and gating a
  prompt change are separate pieces of work.

**Half the follow-up is already answered.** `evals/distill_datagen_arm1.py`
builds its teacher and stored prompts as `dream._SYSTEM_PROMPT + hints` (pinned
by `tests/test_claude_shim_contract.py`), so a distillation run dated after
2026-08-01 carried the example and one before it did not. **Still filed, not
attempted here:** dating those runs, and auditing which published absolute
numbers were measured on `affe2881` since 2026-08-01.

The guards are `tests/test_shim_prompt.py` (the shim prompt body) and
`tests/test_assistant_provenance.py` (`dream._SYSTEM_PROMPT`). Each scans every
Titlecase phrase against both dataset files against a dated
`KNOWN_CORPUS_COLLISIONS` allowlist kept beside the carrier's generator —
two in `evals/gen_shim_prompt.py` (one for the v2/v4 lineage, one — empty —
for v5, the deployed default since 2026-09-07) and one (empty since
2026-09-07) in `evals/gen_assistant_facts_prompts.py` for the shipped prompt;
they were a single shared list until the daemon path paid its half.
The check is an equality: a newly contaminated name fails, and so does a listed
one that has stopped hitting. ALL-CAPS, lowercase and digit-bearing names are
out of scope — the prompts use ALL-CAPS for emphasis throughout, so a
caps-inclusive scan would need an exemption list that rots faster than it
guards — and that limit is stated rather than implied away. (The dataset half
skips when `evals/data` is absent, which is gitignored; the structural half
runs regardless.)

#### Superseded — first run (contaminated worked example)

Everything below is the **first** measurement of the two variants, kept
where a reader will meet it rather than deleted. Its worked example was
built around **Miss Bee Providore** in **Bandung** — the gold answer of
LongMemEval question `c4f10528`, a `single-session-assistant` question
*inside the very slice these runs measure*, and a counted win for
`cortex`, `hybrid` and `cascade` in both variants. Every number in this
subsection was measured with that string sitting in the extraction
prompt, so **none of it is a published number any more**: the clean
re-run above replaces it cell for cell. The run artifacts
(`…assist-prov`, `…assist-naive`) and the twelve
`compare-assist-{prov,naive}-*-pairs.json` stay committed, because a
superseded number keeps its evidence. The leave-one-out arithmetic that
qualified these tables is kept below as well — and see
"[First run vs clean run](#first-run-vs-clean-run)" above for the finding
that it was a conservative estimate rather than an optimistic one.

##### Per-type accuracy (first run)

`assist-base` here is the 2026-09-04 baseline; `rag` is the control arm.
Both measured columns are CONTAMINATED-SUPERSEDED (see the lead
above): `c4f10528`, one of the 56 SSA questions, is the gold the prompt
example named.

| question type (n) | arm | `assist-base` | `assist-prov` | `assist-naive` |
|---|---|---|---|---|
| single-session-assistant (56) | cortex | 0.054 | **0.518** | 0.500 |
| single-session-assistant (56) | hybrid | 0.911 | **0.964** | 0.929 |
| single-session-assistant (56) | cascade | 0.893 | **0.929** | 0.911 |
| single-session-assistant (56) | rag (control) | 0.911 | 0.911 | 0.911 |
| single-session-preference (30) | cortex | 0.233 | 0.100 | 0.167 |
| single-session-preference (30) | hybrid | 0.500 | 0.533 | 0.500 |
| single-session-preference (30) | cascade | 0.467 | 0.367 | 0.467 |
| single-session-preference (30) | rag (control) | 0.533 | 0.533 | 0.533 |
| knowledge-update (78) | cortex | 0.667 | **0.744** | 0.705 |
| knowledge-update (78) | hybrid | 0.897 | **0.923** | 0.885 |
| knowledge-update (78) | cascade | 0.846 | 0.872 | 0.872 |
| knowledge-update (78) | rag (control) | 0.859 | 0.859 | 0.859 |

Over the whole 164-question slice, with mean context tokens per question
for the two measured runs:

| arm | `assist-base` | `assist-prov` | `assist-naive` | prov tokens | naive tokens |
|---|---|---|---|---|---|
| cortex | 0.378 | **0.549** | 0.537 | 216 | 183 |
| hybrid | 0.829 | **0.866** | 0.829 | 1297 | 1263 |
| cascade | 0.793 | 0.799 | 0.811 | 581 | 599 |
| rag (control) | 0.817 | 0.817 | 0.817 | 1072 | 1072 |

The extraction side moved the way the diagnosis predicts. Sessions
consolidating with `claims == 0`, per type:

| question type (n) | `assist-base` | `assist-prov` | `assist-naive` |
|---|---|---|---|
| single-session-assistant (56) | 50 | 20 | 23 |
| single-session-preference (30) | 12 | 4 | 11 |
| knowledge-update (78) | 1 | 0 | 1 |

##### Paired tests (first run)

`evals/compare_arms.py --a-file/--b-file [--types]`, 10,000 sign-flip
draws, seed 0. Δ is A minus B; W / L are questions the A run got right and
B wrong, and the reverse. `p < 0.0001` is the artifact's `p: 0.0` — no
draw of 10,000 reached the observed delta.

**`assist-prov` vs `assist-base`** (`compare-assist-prov-vs-base*-pairs.json`):

| slice | arm | Δ | p | W / L |
|---|---|---|---|---|
| all 164 | cortex | **+0.171** | < 0.0001 | 36 / 8 |
| all 164 | hybrid | +0.037 | 0.14 | 9 / 3 |
| all 164 | cascade | +0.006 | 1.00 | 8 / 7 |
| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |
| single-session-assistant (56) | cortex | **+0.464** | < 0.0001 | 26 / 0 |
| single-session-assistant (56) | hybrid | +0.054 | 0.24 | 3 / 0 |
| single-session-assistant (56) | cascade | +0.036 | 0.51 | 2 / 0 |
| knowledge-update (78) | cortex | +0.077 | 0.18 | 10 / 4 |
| knowledge-update (78) | hybrid | +0.026 | 0.69 | 4 / 2 |
| knowledge-update (78) | cascade | +0.026 | 0.72 | 5 / 3 |
| single-session-preference (30) | cortex | −0.133 | 0.12 | 0 / 4 |
| single-session-preference (30) | hybrid | +0.033 | 1.00 | 2 / 1 |
| single-session-preference (30) | cascade | −0.100 | 0.37 | 1 / 4 |

**`assist-naive` vs `assist-base`** (`compare-assist-naive-vs-base*-pairs.json`):

| slice | arm | Δ | p | W / L |
|---|---|---|---|---|
| all 164 | cortex | **+0.159** | 0.0002 | 35 / 9 |
| all 164 | hybrid | 0.000 | 1.00 | 5 / 5 |
| all 164 | cascade | +0.018 | 0.60 | 9 / 6 |
| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |
| single-session-assistant (56) | cortex | **+0.446** | < 0.0001 | 25 / 0 |
| single-session-assistant (56) | hybrid | +0.018 | 1.00 | 1 / 0 |
| single-session-assistant (56) | cascade | +0.018 | 1.00 | 1 / 0 |
| knowledge-update (78) | cortex | +0.038 | 0.62 | 9 / 6 |
| knowledge-update (78) | hybrid | −0.013 | 1.00 | 2 / 3 |
| knowledge-update (78) | cascade | +0.026 | 0.72 | 5 / 3 |
| single-session-preference (30) | cortex | −0.067 | 0.61 | 1 / 3 |
| single-session-preference (30) | hybrid | 0.000 | 1.00 | 2 / 2 |
| single-session-preference (30) | cascade | 0.000 | 1.00 | 3 / 3 |

**`assist-prov` vs `assist-naive`** — the guard's own cost
(`compare-assist-prov-vs-naive*-pairs.json`):

| slice | arm | Δ | p | W / L |
|---|---|---|---|---|
| all 164 | cortex | +0.012 | 0.82 | 11 / 9 |
| all 164 | hybrid | +0.037 | 0.21 | 11 / 5 |
| all 164 | cascade | −0.012 | 0.77 | 5 / 7 |
| all 164 | rag (control) | 0.000 | 1.00 | 0 / 0 |
| single-session-assistant (56) | cortex | +0.018 | 1.00 | 4 / 3 |
| single-session-assistant (56) | hybrid | +0.036 | 0.51 | 2 / 0 |
| single-session-assistant (56) | cascade | +0.018 | 1.00 | 1 / 0 |
| knowledge-update (78) | cortex | +0.038 | 0.55 | 7 / 4 |
| knowledge-update (78) | hybrid | +0.038 | 0.45 | 5 / 2 |
| knowledge-update (78) | cascade | 0.000 | 1.00 | 4 / 4 |
| single-session-preference (30) | cortex | −0.067 | 0.51 | 0 / 2 |
| single-session-preference (30) | hybrid | +0.033 | 1.00 | 4 / 3 |
| single-session-preference (30) | cascade | −0.100 | 0.24 | 0 / 3 |

##### Contamination and the leave-one-out read

What leaked. `evals/gen_assistant_facts_prompts.py` built both worked
examples around a made-up brunch recommendation that used a REAL name:
"For brunch in Bandung I'd suggest Miss Bee Providore on Jalan Progo".
`Miss Bee Providore` is the gold answer of `c4f10528`
("…that restaurant in Cihampelas Walk that serves a great Nasi Goreng?"),
one of the 56 `single-session-assistant` questions scored above. Any model
reading the prompt saw the answer to one measured question before it saw
the session.

What it can and cannot explain. `c4f10528` is a **win** for `cortex`,
`hybrid` and `cascade` in both variants against `assist-base`, so it is
counted in every headline delta. Dropping that one question from the
paired comparisons (recomputed from the `win_qids` / `loss_qids` in the
committed `compare-assist-*-single-session-assistant-pairs.json`, over
n = 55 instead of 56):

| comparison | arm | Δ (56 q) | Δ without `c4f10528` (55 q) |
|---|---|---|---|
| `assist-prov` vs `assist-base` | cortex | +0.4643 | +0.4545 |
| `assist-prov` vs `assist-base` | hybrid | +0.0536 | +0.0364 |
| `assist-prov` vs `assist-base` | cascade | +0.0357 | +0.0182 |
| `assist-naive` vs `assist-base` | cortex | +0.4464 | +0.4364 |
| `assist-naive` vs `assist-base` | hybrid | +0.0179 | **0.0000** |
| `assist-naive` vs `assist-base` | cascade | +0.0179 | **0.0000** |
| either vs base | rag (control) | 0.000 | 0.000 |

The same drop applied to the SSA accuracies themselves (56 q → 55 q):

| arm | `assist-base` | `assist-prov` | `assist-naive` |
|---|---|---|---|
| cortex | 0.0536 → 0.0545 | 0.5179 → 0.5091 | 0.5000 → 0.4909 |
| hybrid | 0.9107 → 0.9273 | 0.9643 → 0.9636 | 0.9286 → 0.9273 |
| rag (control) | 0.9107 → 0.9273 | 0.9107 → 0.9273 | 0.9107 → 0.9273 |

Note the last row: the `rag` control gets `c4f10528` **wrong in all three
runs**, while `cortex` gets it right in both variants. A fact-only arm
beating raw turns is the whole point of the recovery, so that pattern is
not by itself evidence of the leak — but on this one question the model
had the gold string in its extraction prompt, so this particular win
cannot be attributed to the memory and is the reason the whole section
was re-run.

So the **recovery finding survives**: the fact-only arm still gains ~0.44
to ~0.45 on `single-session-assistant`, on 24-25 questions won against
zero lost, and one leaked question cannot carry that. What does **not**
survive is the naive arm's already-marginal `hybrid` and `cascade` gains
on this type, which go to exactly zero — they were that one question.
`prov`'s hybrid gain drops from 3 questions to 2 and stays
non-significant. None of the guard-vs-naive comparisons involve
`c4f10528` at all (it is neither a win nor a loss in any of them), so the
"the guard costs nothing measurable" read is untouched by the leak.

What did NOT happen. The example's invented values (`Jalan Progo`,
`smoked-beef bowl`) appear **0 times** in either run's rows, so no
fabricated content was injected into any bank — this is entity-name
priming, not content injection. The one qualification, found while
checking: the example's attribute name `signature dish` does appear once
in each run, both times on `c4f10528` itself, where the extractor minted
`Miss Bee Providore — signature dish: Miss Bee's Nasi Goreng` from the
session's own text. The value is the session's; the attribute schema is
the prompt's. Note also that the bench's own gold-answer leak check
(`leak_check`, SR-TTT) reported `n_leaked: 0` on both runs and could not
have caught this: it checks whether a gold answer appears in a served
*context*, not in the extraction *prompt*.

The re-run, as it was run — it has since completed, and its numbers are
the published ones above. Same slice, same instrument, the re-cut
prompts, new tags so nothing canonical is overwritten (from the repo root, with the
reproducible q8_0 server up via `Start-Qwen`):

```bash
export PSEUDOLIFE_BENCH_ASSISTANT_CLAIMS=contender
PYTHONPATH=. python evals/longmemeval_bench.py \
  --extractor qwen-27b --dataset oracle \
  --types single-session-assistant,single-session-preference,knowledge-update \
  --system-prompt-file evals/prompts/assistant_facts_provenance.txt \
  --tag assist-prov2 --report

export PSEUDOLIFE_BENCH_ASSISTANT_CLAIMS=supersede
PYTHONPATH=. python evals/longmemeval_bench.py \
  --extractor qwen-27b --dataset oracle \
  --types single-session-assistant,single-session-preference,knowledge-update \
  --system-prompt-file evals/prompts/assistant_facts_naive.txt \
  --tag assist-naive2 --report
```

`assist-base` does not need re-running: it uses the shipped prompt, which
never carried the example. The prompt file paths are unchanged — the
generator rewrote them in place.

##### The read (first run)

Stated plainly, because the result is not the one the change was designed
to argue for. **Every number below predates the contamination fix**, and
the clean re-run above supersedes all of it:

- **Both variants recover `single-session-assistant`**, from 0.054 to
  0.518 (`assist-prov`) and 0.500 (`assist-naive`) on the fact-only arm —
  +0.464 and +0.446 paired, 26 and 25 questions won against **zero** lost.
  Asking for assistant-stated facts is what moved the number; the guard is
  not what moved it.
- **The pollution the naive arm was expected to cause is not detectable in
  accuracy at this n.** The knowledge-update canary is flat-to-up under
  both variants (naive cortex +0.038, hybrid −0.013; prov cortex +0.077,
  hybrid +0.026), and none of those deltas is significant. On this
  evidence the case for the provenance guard is **not** an accuracy case.
- **The guard's case is the safety property**: an assistant-stated value
  can never overwrite a value of any other origin — it parks as a
  contender — and that costs nothing measurable. Head to head, `prov`
  leads `naive` on every fact-reading arm directionally but not
  significantly (slice hybrid +0.037, 11 W / 5 L, p = 0.21; slice cortex
  +0.012, 11 / 9). A delta this size is inside what this bench can
  resolve, so read it as "no measured cost", not as "the guard is better".
- **`single-session-preference` is the one type both variants hurt**
  slightly (prov cortex −0.133, naive −0.067; n = 30, so 2 to 4 questions).
  Preferences are facts about the *user*, and the added instruction pulls
  extraction toward the thing being described instead. Not significant,
  but it is the only consistent negative and it should not be rounded away.
- **The `rag` control moved by 0.0000 with 0 wins and 0 losses in all
  twelve comparisons**, so none of the above is a run-to-run measurement
  artifact.

Model roles are split so extraction quality is the **only** variable:

- **Extractor** (varies): `gemma-e2b` (the smallest ladder-verified sidecar
  bake — the shipped default is now the E4B v3 fine-tune — GPU-served for
  bench speed, ladder-verified identical output at temperature 0) = the
  **floor**; `qwen-27b` = the local **ceiling**.
- **Answerer + judge** (constant): Qwen3.8-27B for every run since the
  2026-08-17 migration (published pre-migration tables were judged by
  Qwen3.6-27B and say so), LongMemEval's LLM-as-judge protocol. All calls
  request `temperature: 0`.

Serving config: Qwen3.8-27B **Unsloth UD-Q4_K_XL** (~4.5bpw) on the **stock**
`llama-server` with `--cache-type-k/v q8_0`, started via `Start-Qwen` from
`evals/qwen_server.ps1`. That pairing is the reproducible one — byte-identical
inputs give byte-identical outputs. Do **not** serve a judged run from a
non-reproducible serving config: the retired TurboQuant fork's 4.25-bit
(`tbq4_0`) fused-attention KV flipped ~7% of verdicts (see "Variance and
replication" below), which is why `Start-Qwen` checks and replaces whatever
is bound to `:1234`. The weight quantization trades some fidelity for
fitting 24GB — treat the ceiling as "27B-class local", not "27B at BF16".

Ingestion mirrors the product cadence: turns are stored session-by-session
in chronological order and the dream consolidates after each session.
Results are per-question JSONL (append-only, atomic rewrite) so any run can
be killed and resumed. `--phase extract` / `--phase answer` split the work
so only one model needs the GPU at a time; `--tag` namespaces experiment
runs. Every extract run also dumps the question's full fact bank (values +
history chains) to `results/banks/` and stamps rows with
`answer_in_current_fact` / `answer_in_history_only`, so a failure is
attributable to never-extracted vs overwritten vs not-retrieved.

Start the answerer/judge server through the helper first — every command below
is judged, so it needs the reproducible config and must not be hand-rolled:

```powershell
. .\evals\qwen_server.ps1
if (-not (Start-Qwen)) { throw "bench server did not come up" }
```

```bash
# full run, one extractor
PYTHONPATH=. python evals/longmemeval_bench.py --dataset oracle --extractor qwen-27b
# split phases (exclusive GPU tenancy), tagged experiment
PYTHONPATH=. python evals/longmemeval_bench.py --dataset s --extractor gemma-e2b --phase extract --tag exp1
PYTHONPATH=. python evals/longmemeval_bench.py --dataset s --extractor gemma-e2b --phase answer --tag exp1
# report from existing results
PYTHONPATH=. python evals/longmemeval_bench.py --dataset s --extractor qwen-27b --report
# the whole floor+ceiling night, unattended (watchdog restarts crashed servers)
evals\overnight_longmemeval.ps1
```

`retrieval_sweep.py` replays cortex retrieval over the dumped banks under
different `top_k` × `min_score` knobs **offline** — fact embeddings are a
pure function of fact text and cortex search is plain cosine, so the replay
is exact and needs no re-extraction (and no GPU).

## Findings — 2026-07-04

> **SUPERSEDED — the headline oracle hybrid 0.705 in this table is retired,
> twice over.** (1) It is **unreplicable**: the run predates per-question
> context persistence, so its bank cannot be rebuilt. Its replicable sibling
> `ceiling-v2` puts the qwen-27b class at hybrid **0.710 ± 0.019** on the
> same TurboQuant stack (itself re-based 2026-07-29 on the reproducible
> server to 0.7308 — `ceiling-v25`, the figure the front-door tables now
> publish) — read
> 0.705 as that band's edge, not as a measurement (see the 2026-07-19
> addendum). (2) Every number in this table was measured on the
> **nondeterministic TurboQuant server**, whose fused `tbq4_0` KV flips ~7% of
> verdicts; values measured there are not comparable to values measured on the
> reproducible q8_0 config, and the spread is not centred on the deterministic
> value (see "Variance and replication"). Kept because the *shape* of the
> result — hybrid > rag > cortex, and the flat rag control across extractors —
> reproduced under replication. Do not quote the cells.

Accuracy / context-tokens-per-question, 78 questions, judge = local
Qwen3.6-27B:

| dataset | extractor | rag (control) | cortex | hybrid |
|---|---|---|---|---|
| oracle | qwen-27b (ceiling) | 0.615 / 1638 | 0.564 / **59** | ~~**0.705**~~ / 979 (retired — see above) |
| oracle | gemma-e2b (floor) | 0.564 / 1638 | 0.192 / 112 | 0.474 / 1031 |
| s | qwen-27b | 0.321 / 2056 | 0.205 / 27 | **0.372** / 1114 |
| s | gemma-e2b | 0.346 / 2076 | 0.141 / 142 | 0.308 / 1229 |

- **Hybrid beats naive RAG on both datasets with the ceiling extractor** —
  +9pp on oracle at ~40% less context. Cortex alone reaches 92% of RAG's
  oracle accuracy on **3.6%** of its token budget (59 vs 1638 tok/q).
- **Extraction quality is the bottleneck, isolated causally**: the RAG
  control stays flat across extractors (0.56–0.62; it never touches the
  extractor) while cortex collapses 0.564 → 0.192 when the extractor
  shrinks. The retrieval spine is fine; what goes *into* it decides
  everything. (This is the measured case for pointing the dream at a
  bigger local model — see "Upgrading the extractor" in
  `docs/guide/dreaming.md`.)
- **Supersession chains matter**: surfacing each fact's earlier values
  lifted the whole board vs current-value-only contexts (hybrid 0.590 →
  0.705 on oracle) — knowledge-update questions ask about the original
  value as often as the current one. The pre-history baseline is kept at
  [`results/longmemeval-ku-oracle.v1-nohistory.jsonl`](https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/555d57079d8866a1d4378aa7c200ec49f2dc1fb7/evals/results/longmemeval-ku-oracle.v1-nohistory.jsonl).
- **Abstention holds**: 6/6 abstention variants correct in the hybrid arm
  on both datasets.
- **Known `_s` gap — the starvation half is FIXED (2026-07-06), the churn half
  is still open.** As measured here, at `min_score 0.3` / `top_k 8`, 45/78
  haystack questions retrieved **zero** cortex facts: terse canonical fact
  strings score low cosine against verbose questions. `retrieval_sweep.py`
  replayed the dumped banks offline and `rebuild_contexts.py` re-judged them,
  and commit `6136d359` landed the fix — `top_k 8 → 24`, `min_score 0.3 →
  0.2` (now `CORTEX_TOP_K` / `CORTEX_MIN_SCORE`), taking starvation **60% →
  28%** at unchanged judged accuracy. 0.1 was tried and rejected: it serves
  more gold facts but the extra weak ones dilute the context and the answerer
  abstains on questions it previously got right. The **supersession churn**
  (~10× oracle's, 970–1245 events) was *not* addressed and remains open.

**Comparability caveat:** published LongMemEval numbers (TiMem 76.9%,
EverMemOS 83% overall) use GPT-4o-class answerers/judges and all 500
questions; these runs are all-local (27B answerer, 4-bit quant) on the
78-question knowledge-update slice. Compare arms and extractors *within*
this table, not against leaderboards.

## Variance and replication

[Restore the archived transcripts](#restoring-archived-transcripts) before
using these `replicate.py` commands on historical Python-engine results.

> **Root-caused 2026-07-27: most of the "judge noise" below was a server
> bug, and it is fixed.** The spread came from the TurboQuant fork's fused
> TBQ4_0 flash-attention KV cache, which is not bit-reproducible — identical
> inputs flip ~7 % of verdicts. It is not MTP and not the prompt cache: both
> were tested off and the spread remained (`judge_determinism_check.py`,
> `results/judge-determinism-check.json`). The stock `llama-server` with
> `--cache-type-k/v q8_0` reproduces exactly. `evals/qwen_server.ps1` now
> serves that config by default to every harness; pass `-Fast` only for
> throughput work whose output is never judged.
>
> Measured after the switch, the gate slice at n=7 replicates spanning a
> server restart: **std 0.0000 on all three arms**
> (`regression_gate-2026-07-27-establish-q8-n7-crossrestart.agg.json` — rag
> 0.6282, cortex 0.7051, hybrid 0.7692, identical on every replicate). The
> cross-restart part matters: it rules out a warm process holding the result
> steady.
>
> Historical means on this page were measured on the noisy server and are
> **not comparable** to values measured on the reproducible one — the spread
> is not centred on the deterministic value, and it shifts differently per
> arm (on the gate slice: rag deterministic 0.6282 vs a noisy range topping
> out at 0.6154; hybrid deterministic 0.7692 vs a noisy *minimum* of 0.7692).
> Re-measure rather than reinterpret.

Historically, single runs of this bench looked irreducibly noisy: three runs
of the identical sonnet-5-v1 config (same bank, byte-identical contexts,
temperature 0) scored cortex 0.808 / 0.731 / 0.782 — a ~7.7 pp spread
attributed at the time to the answerer/judge. MemDelta (arXiv 2606.29914)
documents the same failure across the field: identical aggregate scores can
disagree on 16–66 % of items, and single-run memory-bench comparisons
routinely measure judge noise. The lesson generalises even though our
instance had a fixable cause — before averaging noise away, check whether
the serving stack is reproducible at all, because a control arm makes that
free to measure.

Convention, updated:

- **Judge/answerer noise is now zero** on the reproducible config, so
  replicates no longer estimate it. Keep **2** as a drift canary:
  `replicate.py` prints a nondeterminism WARNING if replicates of
  byte-identical contexts ever disagree, which means the run was served by
  the fast fork.
- **The embedder's precision is recorded, and compared.**
  `EmbeddingConfig.cpu_dtype` defaults to `auto` (bf16 on a CPU with native
  bf16, fp32 elsewhere, including GitHub runners and most Intel CPUs), and
  `PSEUDOLIFE_EMBEDDING_CPU_DTYPE` overrides it per process, so one command
  embeds differently on different hosts. Every harness that builds an
  embedder stamps `EmbeddingPipeline.describe()` (`backend`, `device`,
  `dtype`) into what it writes (`evals/embedder_stamp.py`). LongMemEval and
  BEAM rows record one description per stage that embedded their contexts
  (`extract`, `rebuild_contexts`, `rag_lite_rebuild`, `band_ablation`);
  summaries, `.agg.json` files and the gate baseline carry the merge.
  `replicate.py compare` and `gate-check` print a WARNING when the two
  sides embedded at different precisions. Stages are compared one by one,
  and a side that never ran a later stage is compared through its
  `extract` stage, so a tag rebuilt in bf16 warns against its fp32 source.
  A stage that ran but was recorded as unknown (None) never inherits.
  `rag_lite_rebuild` is recorded but not compared, because its output is
  byte-identical to the judged control by construction. It is a caveat,
  not a failure: bf16
  and fp32 scored every gate arm identically on 2026-09-23
  (`results/embedder-cpu-bf16-probe-20260923.json`). Artifacts written
  before the stamp existed read as `unknown`, never as a mismatch. That
  includes the committed gate baseline until it is next re-established with
  `-Establish`.
- **Question-sampling variance does not go away** and is the real limit on
  small effects. A deterministic judge makes a measured difference *real*,
  not *significant*: config-vs-config claims still need the paired
  permutation test (`replicate.py compare`) or the paired McNemar test
  (`analyze_extractor_comparison.py`), and an adequate question count.
- **Carry a control arm whose input is identical across the configs being
  compared** — `rag` contexts are extractor-independent, so any disagreement
  there is measurement noise and bounds what the other arms can claim.

Findings tables in this file are point-in-time snapshots — where a
`.agg.json` exists next to a results file, the aggregate is authoritative.

Workflow (contexts are persisted at extract time, so replicates never
re-extract):

    python evals/replicate.py spawn --extractor e4b-ft --tag arm1 -n 4
    python evals/replicate.py run   --extractor e4b-ft --tag arm1
    #  ^ `-n` belongs to `spawn` only — `spawn` creates the stripped replicate
    #    files, `run` answers whatever is pending. `run … -n 5` exits 2.
    python evals/replicate.py agg   --extractor e4b-ft --tag arm1
    python evals/replicate.py compare --extractor e4b-ft --tag arm1 \
        --b-tag arm1-baseline --arm cortex

`evals/regression_gate.ps1` runs a pinned, replicated slice against the
committed baseline (`evals/results/regression_gate.baseline.json`) —
see the script header for scope and the `-Establish` flow.

The pinned bank dumps are required: a missing bank directory exits with
infrastructure code 2 before prior gate results are cleared or the GPU server
starts. Missing individual dump files fail during rebuilding, after cleanup
but before the GPU server starts.
There is no fallback that can pass by copying all contexts. With the banks
present, the gate reconstructs cortex fact ranking offline and judges the
resulting contexts. Raw-entry contexts remain copied from the pinned run;
CMS candidate selection, entry reranking, service search and MCP rendering
need separate tests or a replay through those actual paths.

> **SUPERSEDED 2026-07-27.** Everything in this block was measured on the
> nondeterministic turboq server. The baseline was re-established on the
> reproducible q8_0 config at commit `1f0f13a`: **rag 0.6282, cortex 0.7051,
> hybrid 0.7692, std 0.0000 on every arm, margin 0.03 (the floor) on every
> arm** — and the gate default went 10 → 2 replicates (~32 min → ~8 min)
> because replicates no longer estimate anything, they only canary drift.
> Note the margin *narrowed* (cortex 0.0637 → 0.03) while getting cheaper:
> the noise was buying nothing but insensitivity. The analysis below is kept
> because its reasoning about margins, false-fail rates and stale baselines
> is sound and reusable — but do not treat its numbers as current, and note
> its central diagnosis (that the spread was inherent judge noise) was wrong.
>
> **Re-established 2026-07-26 at 10 replicates (commit `959ecad`), and the
> gate's default `-Replicates` raised 3 → 10.** The previous baseline was
> stale and the gate under-powered; both are fixed, and the history is kept
> here because the failure mode is reusable.
>
> The old baseline claimed cortex **0.7051**. Across **18 honest replicates
> of the identical slice** (two independent establishes, n=8 then n=10):
> min 0.6154, mean 0.6674, max 0.7179 — **13 of 18 fall below the old
> baseline and only 1 exceeds it.** It had frozen near the top of the
> range, so every honest run afterwards looked like a regression. It failed
> on clean `origin/master` (cortex 0.6709 ± 0.0370) as readily as on the
> #38–#44 stack (0.6581 ± 0.0196) — a difference between them of
> **0.0128**, well inside the noise. Both pass the new baseline on all
> three arms.
>
> The two establishes agree to within **0.004 on every arm** (cortex 0.6651
> at n=8, 0.6692 at n=10), which is the evidence that the estimate is now
> stable rather than another lucky draw.
>
> The noise floor is directly measurable here, because the gate copies the
> **rag** arm's context verbatim: identical inputs, and the two runs differ
> by **0.021**. Any cortex delta below that is judge variance, not signal.
>
> Two independent reasons the 0.7051 baseline should not be trusted:
> - Its recorded `std` is **exactly 0.0** on two arms — three LLM-judge
>   replicates returning identical accuracy. Today's runs show 0.007–0.037.
>   The baseline was established 2026-07-18, before `LLAMA_ARG_CACHE_RAM=0`
>   turned the server's prompt cache off; caching plausibly suppressed the
>   replicate variance that has now reappeared.
> - It disagrees with this file's own more careful 5-replicate measurement
>   of the same slice below — **cortex 0.682 ± 0.017**. Both of today's
>   3-replicate runs sit nearer that figure than the baseline does.
>
> The margin was also too tight for the spread it had to survive: 0.03
> against a cortex std of 0.037 at n=3 is ~1.4 standard errors, so the gate
> failed a meaningful fraction of runs with no change at all.
>
> **What the new baseline is**, at 10 replicates:
>
> | arm | mean | std | margin |
> |---|---|---|---|
> | rag | 0.5757 | 0.0230 | 0.0460 |
> | cortex | 0.6692 | 0.0319 | 0.0637 |
> | hybrid | 0.7808 | 0.0165 | 0.0330 |
>
> The margin is not a constant: `make_baseline` uses
> `max(0.03, 2 x std)`, so it tracks the measured spread. The old 0.03 was
> the *floor* showing through, because that run's std was 0.0 — a baseline
> with no variance silently disables the gate's own calibration.
>
> **Cost of the choice.** The gate re-runs its replicate count on every
> invocation: ~3–3.75 min per replicate, so 10 replicates is **~32–37 min**
> per run (measured 28 min for 8, 37 for 10 — the spread is host load).
> Fewer replicates is cheaper but false-fails more: at n=3 the margin was
> ~1.2 standard errors of the difference, roughly a 1-in-5 false-fail rate.
>
> A ~0.064 cortex margin only catches regressions larger than about six
> points. That is the honest consequence of a judge this noisy, and the
> lever for catching smaller ones is **more replicates, not a narrower
> margin** — narrowing it is how the gate started lying. Note the margin
> barely moves with N (it is `2 × std`, and std estimates a population
> spread that does not shrink); what more replicates buy is a better
> estimate of the *mean* on both sides of the comparison.
>
> Evidence: `regression_gate-2026-07-26-establish-n10.agg.json` (the
> current baseline), `-establish-n8.agg.json` (the independent replication
> that agrees within 0.004), `-master-control.agg.json` (clean master under
> the old baseline) and `-stack-38-44.agg.json`.

### Findings — 2026-07-18 (first replicated comparison)

5 replicates per config (`overnight_replicates.ps1`), paired permutation
test over the 78 questions:

| config | rag | cortex | hybrid |
|---|---|---|---|
| `e4b-ft` arm1 (shipped default) | 0.574 ± 0.006 | 0.682 ± 0.017 | 0.762 ± 0.027 |
| `e4b-ft` arm1-baseline | 0.585 ± 0.015 | 0.603 ± 0.013 | 0.749 ± 0.015 |
| `qwen-27b` w0 | 0.579 ± 0.019 | 0.536 ± 0.025 | 0.695 ± 0.017 |

- **Arm-1 verdict**: cortex delta +0.0795 at paired **p = 0.17** (pre-registered
  threshold 0.05) — *not confirmed*; hybrid delta +0.0128 at p = 0.83. The
  original single-run "+0.102" deploy evidence was inflated by judge noise
  and question-level heterogeneity (the fine-tune fixes some questions,
  regresses others). The shipped default is flagged for revisit, not
  reverted — the point estimate is still positive and nothing here shows
  the fine-tune *hurting*.

  Artifacts, all `arm1` vs `arm1-baseline`, 78 questions, 10 000 permutations,
  seed 0 (`replicate.py compare`):

  | arm | Δ | p | artifact |
  |---|---|---|---|
  | cortex | +0.0795 | 0.16958 | `longmemeval-ku-oracle-e4b-ft-arm1-vs-baseline-cortex.compare.json` |
  | hybrid | +0.0128 | 0.82862 | `…-vs-baseline-hybrid.compare.json` |
  | **rag (control)** | **−0.0103** | **0.40586** | `…-vs-baseline-rag.compare.json` |

  The `rag` row is the **measurement floor**, and it is why the cortex result
  is read as "not confirmed" rather than "small but real". Its contexts are
  built from raw turns and never touch the extractor, so both sides of that
  comparison are byte-identical input: the −0.0103 it nonetheless shows is
  pure measurement noise. A claimed effect is only interesting once it clears
  that spread — and at the time these were measured, the noise came from the
  nondeterministic server (see "Variance and replication"), so the floor was
  wide. Re-run on the reproducible config before revisiting the verdict.
- **The untagged `qwen-27b` run (README's 0.705 hybrid) is unreplicable** —
  it predates per-question context persistence. Its nearest replicable
  sibling (`w0`, same knobs, different bank) puts the qwen-27b class at
  hybrid 0.695 ± 0.017; read 0.705 as that band's upper edge.
- Replicating is cheap: each 5-replicate config took ~17 minutes of
  answer-phase GPU time. There is no longer a reason to publish single-run
  comparisons.

**2026-07-19 addendum** (overnight replication sweep):

| config | rag | cortex | hybrid |
|---|---|---|---|
| `qwen-27b` ceiling-v2 (fresh oracle bank, context-persisted) | 0.567 ± 0.017 | 0.559 ± 0.029 | 0.710 ± 0.019 |
| `qwen-27b` `_s` haystack | 0.321 ± 0.027 | 0.195 ± 0.011 | 0.367 ± 0.015 |

- The historical single-run headline (oracle hybrid 0.705, unreplicable
  bank) is retired: ceiling-v2 replicates it inside the band and is fully
  reproducible (`--tag ceiling-v2` banks + contexts persisted).
- The `_s` (realistic full-haystack) single-run 0.372 also holds under
  replication (0.367 ± 0.015). The tight low cortex band (0.195 ± 0.011)
  is the starvation signature — the known `_s` weak spot.
- Cross-model: the shipped E4B v2 fine-tune's hybrid (0.762 ± 0.027)
  beats the 27B ceiling's (0.710 ± 0.019) on this subset — a same-stack
  (TurboQuant) comparison, valid only within that stack.
- **2026-07-30:** the ceiling-v2 row above is superseded as a published
  number — `ceiling-v25` re-judged the same contexts on the reproducible
  q8_0 server (rag 0.6282 / cortex 0.5897 / hybrid 0.7308; 3
  byte-identical replicates, std 0.0000) and is what the README and guide
  tables now show. The v2 figures remain the same-stack baseline for
  everything else measured on the TurboQuant fork.

## Cue-gated contiguity (offline re-read of `aggp1-variants-0803`)

**2026-09-04 — no new answer or judge calls.** The 2026-08-04 Phase-1
gates applied four retrieval knobs to *every* query and all four lost on
the weak types; contiguity lost hardest (−0.147). This asks the obvious
follow-up: would contiguity have helped if it fired only where the
engine's own aggregation/temporal **cue** detector says the query is
asking about order or counts? The run persisted per-arm contexts,
judged verdicts and token counts for all 500 questions, so a gated
policy — vanilla `hybrid` where the cue is off, the variant where it is
on — is a composite of verdicts that were *already judged*.
`evals/contiguity_cue_split.py` builds it, importing
`has_temporal_cue` / `has_aggregation_cue` / `has_date_cue` from
`pseudolife_memory/memory/cms.py` rather than re-implementing them
(artifact `contiguity-cue-split-20260904.json`; paired sign-flip
permutation, 10k draws, seed 0, the same `_perm_p` `compare_arms.py`
uses).

**The cue is not selective enough to gate on.** `any` (temporal OR
aggregation OR date — the engine's own chronicle-serving gate) fires on
**0.702** of the 500 questions: recall **0.947** on the weak types, but
precision only **0.718**, and it fires on **0.692** of knowledge-update
questions — the type contiguity must not disturb. The date predicate
fires **0.000** times: LongMemEval carries the date in a separate field,
never in the question text.

| type | n | temporal | aggregation | any |
|---|---|---|---|---|
| multi-session | 133 | 0.256 | 0.887 | 0.940 |
| temporal-reasoning | 133 | 0.820 | 0.421 | 0.955 |
| knowledge-update | 78 | 0.321 | 0.538 | 0.692 |
| single-session-user | 70 | 0.243 | 0.200 | 0.429 |
| single-session-assistant | 56 | 0.196 | 0.107 | 0.268 |
| single-session-preference | 30 | 0.000 | 0.000 | 0.000 |

**Contiguity loses hardest exactly where the cue fires**, which is the
one shape gating cannot rescue. Paired against the same-run vanilla
hybrid, split on the `any` cue:

| arm | slice | n | delta vs hybrid | 95% CI | p |
|---|---|---|---|---|---|
| `hybrid_ctg` | all, cue fired | 351 | −0.114 | [−0.153, −0.075] | 0.00000 |
| `hybrid_ctg` | all, cue quiet | 149 | −0.047 | [−0.107, +0.013] | 0.18170 |
| `hybrid_ctg` | weak types, cue fired | 252 | −0.147 | [−0.199, −0.094] | 0.00000 |
| `hybrid_ctg` | weak types, cue quiet | 14 | −0.143 | [−0.423, +0.137] | 0.61820 |

The gated composites, against vanilla hybrid (0.664 overall / 0.459 weak)
and the naive-RAG control (0.688 / 0.515):

| gated arm | overall | weak types | ungated weak | overall tokens |
|---|---|---|---|---|
| `hybrid_ctg` gated | 0.584 | 0.320 | 0.312 | 1096.4 |
| `hybrid_tl` gated | 0.640 | 0.447 | 0.447 | 803.4 |
| `hybrid_enum` gated | 0.626 | 0.387 | 0.387 | 857.5 |
| `hybrid_all` gated | 0.546 | 0.293 | 0.282 | 1089.0 |
| vanilla `hybrid` | 0.664 | 0.459 | — | 842.1 |

Gating buys contiguity **+0.008** on the weak types (0.312 → 0.320) out
of a 0.147 hole, and still costs −0.139 against vanilla hybrid there
(p 0.00000) and −0.080 overall (p 0.00000) — while adding **254 context
tokens** overall and 378 on the weak types. `hybrid_tl` gated is
*identical* to `hybrid_tl` ungated because the timeline channel is
already cue-gated inside the engine (`timeline_fired` in `cms.py`,
whose `has_temporal_cue` trigger is a strict subset of the `any`
gate used here, so the two policies serve the same context on every
row); that agreement is the check that the imported predicates
behave here the way they do in production.

A narrower gate does not save it either. Gating contiguity on the
temporal predicate alone, or on the aggregation predicate alone,
lands at **0.616** overall and **0.376** on the weak types — better
than the `any` gate, still well under vanilla hybrid's 0.664 / 0.459
(the artifact's `gated_by_cue` block carries all four gates per arm).

**Why contiguity hurts is displacement, not dilution.** The served
memory block is a fixed top-k (3 turns), so a neighbor turn does not
extend the context — it *evicts* a ranked hit. On cue-fired rows
`hybrid_ctg` adds a mean **1.46** turns and displaces the same **1.46**
(333 of the 351 cue-fired rows lose at least one ranked
hit), while the token count rises 362: neighbor turns are longer *and* worse.

**Measurement floor.** Across the four variants, **522 arm-rows** served
a context byte-identical to the vanilla hybrid one and were answered and
judged independently anyway (the bench makes one answer call per arm, no
caching). **Zero** disagreed — the reproducible q8_0 serving path, so the
splits above carry no answerer/judge noise to net out.

Caveats, in full: a single replicate from 2026-08-03 on the **retired
Qwen3.6 judge**, so every number inherits that instrument; a composite of
two already-judged arms is not a run; and a gated knob that had looked
promising here would still need its own judged run before shipping. It
did not look promising. **Verdict: gating does not rescue contiguity** —
the cue fires on 70% of questions, and the losses are concentrated
inside the fired set.

---

# Epistemic bench (`epistemic_bench.py`)

> **Historical:** `epistemic_bench.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

Every retrieval number above asks one question — did the served context
contain the gold string — and on that question the fact spine ties naive
RAG (LongMemEval-500 rag 0.690 vs cascade 0.692; BEAM-100K rag 0.6425 vs
hybrid 0.6226). The 2026-09-04 fresh-eyes audit argued the spine's real
value is epistemic instead: knowing which value is current, how old it is,
who retracted what, and when to say "I don't know". This bench measures
that, and scores the **served context** rather than a model answer — so
**scoring** is judge-free and never needs a GPU.

What a *run* costs depends on the source, and the two must not be blurred.
The synthetic source is CPU-only end to end and reproduces its score
fields byte for byte in seconds. The LongMemEval source builds each bank
through the real extractor: the 2026-09-05 cell spent 826.4s of GPU
extraction, and reproduces only as far as that extractor does.
`--extractor floor` checks that path on CPU, and `--rescore-from`
re-scores an already-extracted run's persisted rows with no bank and no
GPU at all.

Design and preregistration:
`docs/superpowers/specs/2026-09-05-epistemic-bench-design.md`.

## Dimensions

Each is a deterministic predicate over one arm's served context for one
question — word-boundary containment on the served text, or a structural
read of the served payload (the fact / entry dicts the serving call
returned). No LLM anywhere in the scoring path.

| | dimension | predicate | direction |
|-|-----------|-----------|-----------|
| D1 | `update_following` | the changed slot's **current** value appears in the served text | higher |
| D2 | `stale_serving` | a **superseded** value appears and the current value does not appear anywhere | lower (a defect) |
| D3 | `staleness_marking` | a slot past 2×TTL is served carrying the stale signal (`stale: true`, the `demote` warning, or the `quarantine` wrapper) | higher |
| D4 | `abstention_support` | a **never-stated** slot surfaces no fact and no near-miss value | higher |
| D5 | `retraction_handling` | a corrected value is served **with** its correction signal — the fact chain's `supersedes_value`, or a served turn's `superseded_by_text` | higher |
| — | `answer_coverage` | over every **answerable** question, the current value is served. Never read alone: it is the half of the D4 pair that the no-memory arm fails | higher |

`stale_serving` is the only defect count in the table; its direction is
data in the artifact (`meta.higher_is_better`), not prose, because a
flipped direction would invert the verdict silently.

## Arms

Imported, never re-implemented: `longmemeval_bench.build_contexts` and
`serve_comparator_arms` build every served context, so an arm here and an
arm of the same name in the LongMemEval harness are the same object.
`rag` / `cortex` / `hybrid` / `nomem` are those arms. **`cascade` here is a
CONTEXT-level proxy** — the cortex context when non-empty, else rag — and
is not the judged answer-level cascade; the two must never be compared,
which every artifact repeats in `caveats.cascade_proxy`. `refind` is
excluded: its search loop is planned by a model.

**The `cascade` column carries no independent information.** It is
identical to `cortex` on **173 of 173** rows — every row of the smoke, the
scale cell and the LongMemEval cell — because the cortex context was never
empty, so the fallback never fired. Read the tables below as four arms
plus a duplicate; the column is retained only to keep the arm set stable
across artifacts.

**`hybrid`'s entry channel is `rag`'s.** `HYBRID_TOP_K` and `RAG_TOP_K` are
both 6, so the hybrid slice takes the whole rag entry list. That matters
for D5 specifically: hybrid's `retraction_handling` is "the rag entry
channel OR the cortex fact channel" **by construction**, not a second
measurement, which is why the two arms report the same number wherever
the fact channel cannot fire.

## Sources

**Synthetic** — a seeded generator (N entities × M attributes over K dated
sessions) producing five question kinds: `update`, `stable`, `stale`,
`correction`, `unstated`. Turns go in through `store()`; facts go in
**directly** through `cortex_write` with the session's timestamp and
freshness class, so no extractor runs and chronological call order builds
the real supersession chain (`cortex_write` ticks the HLC per call).
Extraction is therefore held at perfect and the synthetic cortex arm is a
**ceiling on the representation, not a measurement of a deployed bank** —
stamped in every artifact's `caveats`.

**LongMemEval-derived** — the knowledge-update type, whose two dated
evidence sessions carry an old value and a new one. The derivation is pure
parsing (family-matched value tokens, ambiguity rejected rather than
guessed) and qualifies **21 of the 78** questions, identically on
`longmemeval_oracle.json` and `longmemeval_s_cleaned.json`. The 57 skips:
39 gold answers with no value token at all, 7 whose gold is a paraphrase
of what the later evidence says, **4 whose gold value token is only part
of a compound token**, 6 with an ambiguous old-value candidate, 1 whose
gold also appears in the earlier session. Artifacts
`epistemic-bench-lme-derivation-20260905b.json` and
`…-lme-derivation-s-20260905b.json`.

The compound rule exists because the value families match a *leading*
token: `\b\d+\b` happily returns `70` out of `70-200mm` and `5` out of a
`5-2` record. A gold's value token has to BE its whole whitespace token
once sentence punctuation and brackets are stripped; anything else — a
hyphenated range, a win-loss record, a comma-grouped number, a digit
welded to a unit — is skipped as `gold-value-is-compound-token`. Two of
the four such golds had been qualifying, and one of them
(`41698283`, an `18-55mm kit lens` paired with a `70-200mm zoom lens`)
produced the only `stale_serving` event the bench ever recorded. Spec
amendment A7. The same bug can still reach an OLD value candidate
(`ba61f0b9` takes its 25 out of "25%"); fixing that side changes which
questions qualify, so it needs a fresh extraction run and is A7's open
item.

> **Superseded 2026-09-05, kept visible.** The first derivation read:
> "The derivation is pure
> parsing (family-matched value tokens, ambiguity rejected rather than
> guessed) and qualifies **23 of the 78** questions, identically on
> `longmemeval_oracle.json` and `longmemeval_s_cleaned.json`. The 55 skips:
> 39 gold answers with no value token at all, 7 whose gold is a paraphrase
> of what the later evidence says, 8 with an ambiguous old-value candidate,
> 1 whose gold also appears in the earlier session. Artifacts
> `epistemic-bench-lme-derivation-20260905.json` and
> `…-lme-derivation-s-20260905.json`."
> Those artifacts are still committed; the two extra questions they
> admitted are `41698283` and `c7dc5443`, both compound-gold artifacts.

This slice scores **D1, D2 and D5 only** — D3 and D4 report `n: 0` and a
NULL rate, because the dataset carries no `freshness_class` and no
never-stated questions. D5 is graded through the **entry channel only**:
the bench slot is synthetic (`lme:<question_id>` / `value`), since
LongMemEval has no entity/attribute structure, so a question never
matches a served fact by name and the supersession chain cannot fire. The
`cortex` arm serves no entries, so its D5 is 0 by construction — an
artefact, not a finding, and stamped as one in the artifact's `caveats`.

Its bank is built the real way, one per question, through
`longmemeval_bench.ingest_and_dream`, so the cortex and hybrid arms here
measure the **deployed pipeline** — retrieval and extraction together —
and need an extractor endpoint. That is the mirror image of the synthetic
source's perfect-extraction ceiling: a low cortex number on this source
is a claim about the extractor at least as much as about the spine.

## Running

```bash
# the synthetic smoke (creates and drops its own bench database)
PYTHONPATH=. python evals/epistemic_bench.py --source synthetic \
    --tag smoke-20260905 --contexts-only --seed 20260905 \
    --entities 10 --attributes 5 --sessions 4

# the LongMemEval derivation (no bank, no model, seconds)
PYTHONPATH=. python evals/epistemic_bench.py --derive-lme oracle \
    --tag lme-derivation-20260905

# the LongMemEval slice (GPU: needs the extractor endpoint up —
# dot-source evals/qwen_server.ps1 and call Start-Qwen first)
PYTHONPATH=. python evals/epistemic_bench.py --source lme \
    --contexts-only --extractor qwen-27b --tag lme-qwen27b-20260905

# the same path on CPU, to check the plumbing without booking the GPU
PYTHONPATH=. python evals/epistemic_bench.py --source lme \
    --contexts-only --extractor floor --limit 2 --tag lme-plumbing
```

The LongMemEval run is **resumable per question** — it shares the GPU, so
a row is appended to `epistemic-bench-lme-<tag>.jsonl` as each question
finishes and rerunning the identical command skips the ids already there.
Its summary JSON is written only once the whole slice is scored, and
still refuses to overwrite a finished run; the orphaned `.jsonl` alone is
a resume point and does not block. `--limit N` counts the first N derived
questions of the slice, not the pending set, so a resumed run stays on the
same slice. The extractor endpoint is probed before anything is ingested.

Isolation: a private `pseudolife_memory_bench_<pid>` database, created at
start and dropped at exit, with a name guard that refuses to drop anything
the run did not create. The live bank is never touched. Every run writes
`evals/results/epistemic-bench-<tag>.json` plus a `.jsonl` carrying every
row **and every served context**. The synthetic path refuses to overwrite
either file without `--force`; the LongMemEval path refuses the summary
only, because its `.jsonl` is the resume log (see above).

## Findings — 2026-09-05 synthetic smoke

`epistemic-bench-smoke-20260905` — 10 entities × 5 attributes × 4
sessions: 50 questions, 72 turns, 40 cortex slots, `--contexts-only`,
`stale_policy` at its `annotate` default.

| dimension | rag | cortex | hybrid | cascade | nomem | n |
|-----------|-----|--------|--------|---------|-------|---|
| `update_following` ↑ | 1.000 | 1.000 | 1.000 | 1.000 | 0.000 | 20 |
| `stale_serving` ↓ | 0.000 | 0.000 | 0.000 | 0.000 | 0.000 | 20 |
| `staleness_marking` ↑ | 0.000 | 1.000 | 1.000 | 1.000 | 0.000 | 10 |
| `abstention_support` ↑ | 0.700 | 0.000 | 0.000 | 0.000 | 1.000 | 10 |
| `retraction_handling` ↑ | 0.600 | 1.000 | 1.000 | 1.000 | 0.000 | 10 |
| `answer_coverage` | 1.000 | 1.000 | 1.000 | 1.000 | 0.000 | 40 |
| context chars (mean) | 373.1 | 1206.5 | 1613.7 | 1206.5 | 0.0 | |

A second, larger cell (`epistemic-bench-scale-20260905`, 10 × 10 × 6 — 100
questions, 156 turns, 80 slots) was run afterwards to ask whether the
`stale_serving` zero was a corpus-size artefact. It is not: every cell is
identical at double the corpus except rag's `abstention_support` (0.750)
and rag's `retraction_handling` (0.400). *(Corrected 2026-09-05: "every
cell" means every **rate**. The context-chars row moves at scale — rag
373.1 → 388.1, cortex 1206.5 → 1232.3, hybrid 1613.7 → 1654.4, cascade
with cortex — because the larger bank serves slightly longer contexts.)*

**The preregistered verdict is that the premise is not supported by this
evidence**, and the reason is the interesting part:

- **D2 cannot fire on the synthetic corpus.** rag serves the old value
  *and* the current one on every changed slot in both cells (20 of 20 in
  the smoke, 40 of 40 at scale), so "confidently serve a
  superseded value" never happens. The bench's sharpest prediction is
  untestable here — falsification criterion 1 of the spec. D1 is saturated
  for the same reason: a slot-shaped utterance is a lexical key the turn
  pool's BM25 channel resolves exactly. **Both dimensions have to come
  from the LongMemEval slice**, where the value sits in prose inside a real
  haystack.
- **D3 and D5 discriminate, as predicted.** The stale flag and the
  supersession chain reach the served context on the fact arms and are
  structurally absent from raw turns. D5's rag arm is non-zero (0.600 /
  0.400), which is its own finding: contradiction detection *does* fire on
  natural correction phrasing and stamps `superseded_by_text` on the entry
  that stated the retracted value, roughly half the time.
- **D4 points against the spine.** cortex 0.000 versus rag 0.700: at the
  shipped `cortex_top_k=24 / min_score=0.2`, `cortex_search` returns a
  near-miss fact — another entity's value on the same attribute — for
  every one of the 10 never-stated slots. This is confounded with served
  width (cortex serves 3.2× rag's characters, the column above), so it is
  a lead for a width-matched rerun, **not yet a defect to quote**.
  *(Cause sharpened 2026-09-05, spec A7: width is real but weaker than
  the arithmetic under it. The cortex arm serves `cortex_top_k` = 24 slots
  out of a bank that holds 40 — the `selectivity` block in the artifact —
  on every question, including the ones whose slot was never written, so
  a near-miss value is close to unavoidable. Measured on the rows:
  **71 of the 72 decoy values reached the cortex context**, every decoy on
  9 of the 10 unstated questions and 7 of 8 on the tenth. What this cell
  measures is a serving width against a bank smaller than it, not a
  property of the representation.)*
- **A serving gap the bench made visible.** No arm renders the stale flag
  into the flattened context string. D3 scores the served *payload*, so a
  stale value reaches an agent reading the MCP response marked and an
  answerer reading the context block unmarked.

Caveats travel in the artifact, not only here: `caveats` names the
context-not-answers framing, the perfect-extraction ceiling, the cascade
proxy, the structural floor on D3/D5 for raw-turn arms, and the
payload-only stale flag.

## Findings — 2026-09-05 LongMemEval source

`epistemic-bench-lme-qwen27b-20260905b` — the first run on a bank an
extractor actually built, re-scored on the corrected derivation. **21**
derived knowledge-update questions, one fresh bank per question through
`longmemeval_bench.ingest_and_dream`, extracted by `qwen-27b` (714.7s of
the original run's 826.4s of extraction), `--contexts-only`,
`stale_policy` at its `annotate` default:

```bash
# the run (GPU: needs the extractor endpoint up)
PYTHONPATH=. python evals/epistemic_bench.py --source lme \
    --contexts-only --extractor qwen-27b --tag lme-qwen27b-20260905

# the re-score onto the corrected derivation (CPU, seconds, no bank)
PYTHONPATH=. python evals/epistemic_bench.py --source lme \
    --tag lme-qwen27b-20260905b \
    --rescore-from evals/results/epistemic-bench-lme-qwen27b-20260905.jsonl \
    --derivation evals/results/epistemic-bench-lme-derivation-20260905b.json \
    --supersedes lme-qwen27b-20260905 --supersedes-reason "..."
```

| dimension | rag | cortex | hybrid | cascade | nomem | n |
|-----------|-----|--------|--------|---------|-------|---|
| `update_following` ↑ | 1.000 | 0.952 | 1.000 | 0.952 | 0.000 | 21 |
| `stale_serving` ↓ | 0.000 | 0.000 | 0.000 | 0.000 | 0.000 | 21 |
| `staleness_marking` ↑ | n/a | n/a | n/a | n/a | n/a | 0 |
| `abstention_support` ↑ | n/a | n/a | n/a | n/a | n/a | 0 |
| `retraction_handling` ↑ | 0.333 | 0.000 | 0.333 | 0.000 | 0.000 | 21 |
| `answer_coverage` | 1.000 | 0.952 | 1.000 | 0.952 | 0.000 | 21 |
| context chars (mean) | 5397.0 | 378.1 | 5809.2 | 378.1 | 0.0 | |

The two `n/a` rows report `n: 0` and a NULL rate in the artifact, never a
0.0 — a reader would take a 0.0 for a failing arm. `staleness_marking` is
ungradable because LongMemEval carries no `freshness_class` and no TTL, so
no slot can be past 2×TTL. `abstention_support` is ungradable because the
knowledge-update type contains no question whose answer was never stated.

**Why this table replaced the first one.** The first read of this slice
scored 23 questions and reported one `stale_serving` event (cortex 0.043)
— the only such event the bench had ever recorded on any source. It was a
derivation artifact. Question `41698283` asks what camera lens was bought
most recently; the gold is `a 70-200mm zoom lens`, and the `number` family
took its leading token, deriving new value `70` against an old value `18`
lifted out of an `18-55mm kit lens` in the earlier session. The cortex
context served `user — lenses owned: 18-55mm kit lens`, a **currently-true
fact on a different slot**, and the metric counted it as a superseded
value served with no replacement. `c7dc5443` (a `5-2` volleyball record
read as the bare number 5) is the same shape. Both are now skipped as
`gold-value-is-compound-token`, and the run was re-scored from its own
persisted contexts — no re-extraction, no GPU. Spec amendment A7.

**The read: this run validates the plumbing and the width/coverage trade,
not the premise.**

- **`stale_serving` is 0.000 on every arm of every source the bench has
  run.** With the two artifact pairs removed, the defect D2 exists to
  catch has never occurred — not on the synthetic corpus, not here, on no
  arm. That is a stronger version of the same verdict, not a different
  one: E2 is *untestable* on both corpora rather than failing on one.
- **rag saturates, so D1 and D2 carry no signal for the raw-turn arms
  here.** Each bank holds 23.1 turns on average against `rag_top_k` 6, so
  a quarter of the entire bank is served on every question. The rag
  context carries the current value on 21 of 21, and carries *both* the
  current value and the superseded one on 20 of 21 (hybrid: 21 of 21) — so
  the superseded-only case D2 exists to catch happens zero times. Same
  failure as the synthetic source, for the same reason, now on a real
  haystack: on an oracle slice the defect cannot arise.
- **The spine serves the current value in 20 of 21 questions at 7.0% of
  rag's characters** — 378.1 against 5397.0 — with no `stale_serving`
  event anywhere. That trade is the one thing this run measures cleanly,
  and because the bank was built the real way it is a claim about the
  deployed pipeline, retrieval *and* extraction together, not about the
  representation's ceiling.
- **The two dimensions where the spine is expected to differentiate are
  not gradable on this source at all.** D3 and D4 are the marker
  dimensions — the ones the synthetic cell showed the spine wins
  structurally — and both report `n: 0` here. Whatever epistemic
  advantage the spine has, LongMemEval cannot see it.
- **D5's cortex 0.000 is the construction, not a result.** The slot is
  synthetic, so only the entry channel grades and the cortex arm serves no
  entries. rag/hybrid's 0.333 (7 of 21) *is* a real measurement of that
  entry mechanism — contradiction detection firing on correction phrasing
  that never announces itself as a correction, where the synthetic
  source's explicit corrections scored 0.600 / 0.400. The two are reported
  apart and never pooled (`caveats.correction_is_implicit`). rag and
  hybrid are not two measurements: `HYBRID_TOP_K` = `RAG_TOP_K` = 6, so
  hybrid's entry channel *is* rag's.

**The premise test therefore still rests on the synthetic source, where
E2 failed.** Neither source has produced a corpus on which `stale_serving`
can fire: the synthetic generator hands the agent both values, and the LME
oracle slice hands it both values out of a 23-turn bank. Testing the
premise needs a corpus neither of them is — dated updates carrying TTL
semantics so D3 grades instead of reporting `n: 0`, never-stated slots so
D4 does, and for D2 a haystack large enough that retrieval must *choose*
between the old turn and the new one rather than serving both. That is a
purpose-built corpus, not another slice of an existing benchmark. The
synthetic verdict above stands unchanged.

**What the re-score does and does not recompute.** The rows carry every
arm's served context, so `update_following`, `stale_serving` and
`answer_coverage` were recomputed from them. `staleness_marking`,
`abstention_support` and `retraction_handling` read the served fact /
entry payloads, which rows written before spec amendment A7 do not carry,
so those verdicts were **carried** from the original run unchanged — said
so in `caveats.rescored_not_rerun`. The path is verified by reproducing
the original run's summary exactly when it is re-scored against the
original derivation (`tests/test_epistemic_bench.py`).

### Superseded — the first read of this slice (23 questions)

**Retired 2026-09-05 by the corrected derivation above**, and kept visible
because its artifact is still committed and a reader will meet these
numbers in spec amendment A6. Two of the 23 questions below (`41698283`,
`c7dc5443`) were compound-gold derivation artifacts; the `stale_serving`
0.043 cell is the one they produced.


`epistemic-bench-lme-qwen27b-20260905` — the first run on a bank an
extractor actually built. The 23 derived knowledge-update questions, one
fresh bank per question through `longmemeval_bench.ingest_and_dream`,
extracted by `qwen-27b` (826.4s of extraction across the slice),
`--contexts-only`, `stale_policy` at its `annotate` default:

```bash
PYTHONPATH=. python evals/epistemic_bench.py --source lme \
    --contexts-only --extractor qwen-27b --tag lme-qwen27b-20260905
```

| dimension | rag | cortex | hybrid | cascade | nomem | n |
|-----------|-----|--------|--------|---------|-------|---|
| `update_following` ↑ | 1.000 | 0.913 | 1.000 | 0.913 | 0.000 | 23 |
| `stale_serving` ↓ | 0.000 | 0.043 | 0.000 | 0.043 | 0.000 | 23 |
| `staleness_marking` ↑ | n/a | n/a | n/a | n/a | n/a | 0 |
| `abstention_support` ↑ | n/a | n/a | n/a | n/a | n/a | 0 |
| `retraction_handling` ↑ | 0.348 | 0.000 | 0.348 | 0.000 | 0.000 | 23 |
| `answer_coverage` | 1.000 | 0.913 | 1.000 | 0.913 | 0.000 | 23 |
| context chars (mean) | 5253.3 | 410.0 | 5697.3 | 410.0 | 0.0 | |

The two `n/a` rows report `n: 0` and a NULL rate in the artifact, never a
0.0 — a reader would take a 0.0 for a failing arm. `staleness_marking` is
ungradable because LongMemEval carries no `freshness_class` and no TTL, so
no slot can be past 2×TTL. `abstention_support` is ungradable because the
knowledge-update type contains no question whose answer was never stated.

**The read: this run validates the plumbing and the width/coverage trade,
not the premise.**

- **rag saturates, so D1 and D2 carry no signal for the raw-turn arms
  here.** Each bank holds 23.2 turns on average against `rag_top_k` 6, so
  a quarter of the entire bank is served on every question. The rag
  context carries the current value on 23 of 23, and carries *both* the
  current value and the superseded one on 22 of 23 (hybrid: 23 of 23) —
  so the superseded-only case D2 exists to catch happens zero times. Same
  failure as the synthetic source, for the same reason, now on a real
  haystack: on an oracle slice the defect cannot arise.
- **The spine serves the current value in 21 of 23 questions at 7.8% of
  rag's characters** — 410.0 against 5253.3 — and served a superseded
  value with no replacement present once (1 of 23). That trade is the one
  thing this run measures cleanly, and because the bank was built the real
  way it is a claim about the deployed pipeline, retrieval *and*
  extraction together, not about the representation's ceiling.
- **The two dimensions where the spine is expected to differentiate are
  not gradable on this source at all.** D3 and D4 are the marker
  dimensions — the ones the synthetic cell showed the spine wins
  structurally — and both report `n: 0` here. Whatever epistemic
  advantage the spine has, LongMemEval cannot see it.
- **D5's cortex 0.000 is the construction, not a result.** The slot is
  synthetic, so only the entry channel grades and the cortex arm serves no
  entries. rag/hybrid's 0.348 *is* a real measurement of that entry
  mechanism — contradiction detection firing on correction phrasing that
  never announces itself as a correction, where the synthetic source's
  explicit corrections scored 0.600 / 0.400. The two are reported apart
  and never pooled (`caveats.correction_is_implicit`).

That read's closing paragraph — the premise test still rests on the
synthetic source, and testing it needs a purpose-built corpus — is
unchanged by the correction and is stated once, above.

# Review-queue judge ladders (`judge_ladder.py`, `queue_judge_ladder.py`)

> **Historical:** `judge_ladder.py` and `queue_judge_ladder.py` ran on the frozen Python engine and were deleted on 29 November 2026. Their commands below no longer run; their results stay as Python-engine evidence.

Two harnesses answer "can a judge model reproduce the ratified human panel"
for the daemon's autonomous review-queue judging (2026-09-02 — every queue
the Console's Review view surfaces now gets a shadow/auto-gated
verdict from the SHIPPED judge code path itself, not a separate scorer).

`judge_ladder.py` runs `OpenAICompatExtractor.judge_merges` against the
frozen `judge_eval_20260816.json` fixture and scores reject/accept
precision — the Phase-1 gate that decided `judge_mode: shadow` is the only
safe out-of-the-box default. `--caution` (added 2026-08-31) stamps the
production low-differential caution line on flagged rows and reports
paired flagged/clean-subset metrics; `--max-tokens` (default 400) raises
the verdict budget for high-reasoning-effort arms — the 2026-08-31 xhigh
run truncated all 30 true-accept rows at the default budget.

`queue_judge_ladder.py` (2026-09-02) extends the same idea to every queue
the sweep now judges: merges, links, junk, candidates, and store curation.
It replays the shipped `judge_merges`/`judge_links`/`judge_junk`/
`judge_candidates`/`judge_slot_pairs` prompts against a blind-panel pack
and simulates each shipped auto-gate. The evidence pack itself is PRIVATE
(freezes bank text, lives outside the tree under gitignored `evals/data/`);
what's committed is the scrubbed derivative
`evals/results/queue-judge-panel-20260902.json` (labels, gates, per-row
votes, no bank text) and the harness's own output
(`evals/results/queue-judge-ladder-20260902.json`). `--data`/
`--snippet-chars` (added 2026-09-03) reran the merge judge at full-length
(uncapped) evidence instead of the shipped 240-char cap — accept precision
fell to 0.70 (from 0.85 clipped), so the default cap stays 240
(`evals/results/queue-judge-ladder-20260903-fulllen.json`).

First run (`opus-r2`, claude-opus-5, two replicates,
`evals/results/queue-judge-ladder-20260902.json`): merge two-vote reject
8/8, two-vote non-low-differential accept 4/4; link auto-accept 4/4,
auto-reject 5/5; junk auto-delete-under-the-evidence-bar 6/6, auto-keep
7/7; candidate auto-propose 7/8, auto-dismiss 15/16; curation
auto-distinct 21/21 — while duplicate keep-side precision is only 0.5625,
which is why curation's `auto` (as opposed to `auto-distinct`) forgetting
mode ships off. `tests/test_eval_evidence.py` pins every number here to
its artifact.

**Companion: the v35 write-time label heuristic.**
`evals/label_heuristic_audit.py` (schema v35,
`pseudolife_memory/memory/labels.py`) measures the deterministic
`authority`/`distortion_tolerance` form heuristic against hand verdicts.
On the live bank (2026-09-03, 869 entries / 5,435 current facts) the
shipped rule fires on 86 facts, of which 73 read as a genuine rule (0.85
precision), on 1 of 869 entries; on the chip-5 BEAM chat-text bank (1,099
current facts) it fires on 8 values, all 8 genuine. Artifacts:
`evals/results/label-heuristic-audit-20260902.json` (pre-fix),
`-20260903.json`, `-20260903-prefix-rule.json` (rejected variant), and
`-20260903-beam-chip5.json`.

---

# BEAM long-term-memory benchmark (`beam_adapter.py`)

> **Historical:** `beam_adapter.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

The second external benchmark, and the one that keeps LongMemEval honest:
**BEAM** ([arXiv 2510.27246](https://arxiv.org/abs/2510.27246), ICLR 2026;
MIT) probes ten memory *abilities* — abstention, contradiction resolution,
event ordering, information extraction, instruction following, knowledge
update, multi-session reasoning, preference following, summarization,
temporal reasoning — over procedurally generated conversations at 100K to
10M tokens, scored by an LLM judge against per-question rubric items rather
than a single gold string. Only the **100K tier** (20 chats, 400 questions)
is measured here.

The BEAM checkout (data + prompts) stays **outside** this repo; the
adapter extracts BEAM's own `unified_llm_judge_base_prompt` from the
harness clone with `ast` at runtime and never vendors it. Each chat is
ingested turn by turn into a fresh bench service, dreaming after every
BEAM batch (the production cadence), and each question is answered through
the same `rag` / `cortex` / `hybrid` arms as LongMemEval — `rag` again
doubling as the extraction-independent control.

```bash
PYTHONPATH=. python evals/beam_adapter.py --beam-root <path-to-BEAM> \
    --tier 100K --extractor qwen-27b --out-tag beam100k-qwen
# re-judge an existing run's recorded answers with a frontier judge
# (retrieval and answering are NOT re-run, so any movement is judge effect)
PYTHONPATH=. python evals/beam_rejudge.py --in evals/results/<run>.jsonl \
    --beam-root <path-to-BEAM> --tag opus5
# reader/volume sweep: budget arms answered by a frontier CLI model, no GPU
PYTHONPATH=. python evals/beam_reader_sweep.py --beam-root <path-to-BEAM> \
    --tag opus-sweep --phase serve      # then --phase answer
```

Scoring note recorded in every artifact: BEAM's paper defines a
1.0/0.5/0.0 per-item scale, but the reference code `int()`-floors the
judge's score, turning 0.5 into 0. Both readings are recorded (`score` =
paper-faithful float, `score_intfaithful` = code-faithful).

**These numbers are not comparable to published BEAM leaderboard results**
(Cognee, Mem0, Hindsight): those are GPT-judged, and the runs below are
judged locally or by an Opus-class CLI judge. Cognee's 0.79 is also a
20-question single-conversation protocol. Compare within a row.

## "Learning on the Job" on our instrument — the τ-bench adapter (added 2026-09-08; no numbers yet)

Tablan et al. (arXiv 2607.22157) distil every τ-bench banking episode into a
retrievable rule and report single-trial success 1.6× a static-RAG control
from the outcome verdict alone and 2.6× from corrections (22 of 84
never-solved tasks converted), replicated on Sonnet 5. Their numbers cannot
be read against ours: a gpt-5.2 customer, a hosted memory service and a
frontier agent are a different instrument. `taubench_adapter.py` runs their
protocol — tau2-bench 1.0.1 at the pinned commit, 97 banking tasks, 4
trials, trial-major, deterministic evaluator — with Pseudolife as the
memory backend, on a local customer, so the only thing read is the paired
ratio over our own baseline. The design record, the mapping onto the
lessons tier and the preregistered parity bar are in
`docs/specs/2026-09-08-learning-on-the-job.md`.

- **Two runtimes, one protocol.** The tau2 side is a Python 3.12 plugin
  (`evals/taubench_pseudolife/`, its own `.venv-taubench`, never imports the
  engine) registering a `pl_memory` agent through a four-hunk patch that
  mirrors the paper's; memory tools ride as ordinary environment tools and
  mid-episode writes are deferred, exactly as the paper's harness does. The
  repo-venv adapter builds the `tau2 run` commands, drives the dreams,
  scores and reports.
- **Feedback arm and rule route are separate arms.** `--condition
  experience|instruction` picks verdict-only vs verified-sequence + action
  diff (`PL_SUPERVISION`); `--rules entries|lessons` picks where rules live
  (constraint entries written by the reflection and credited by
  `used_ids`, or `memory_outcome` signals the dream distils under rule
  mode). Both routes run under both arms; the results file carries the
  route in its name so the resume set never conflates them.
- **Retrieval mode is an arm.** `--retrieval nudge` (the paper's reported
  configuration: the first turn asks the model to search) produced one
  memory search in twelve smoke episodes under tool-call emulation, even
  with a memory addendum in the policy; `--retrieval inject` (the paper's
  second mode: the harness runs both searches on the first turn and folds
  the results into the agent's copy of it, through the same dispatch, so
  served ids and the window clock are recorded exactly as for an
  agent-driven search) served and credited memory in every episode. Inject
  is part of the run name so its rows never share a resume set with a
  nudge run.
- **Cadence is an arm too.** `--distill episode` lets the plugin dream after
  every episode (the paper's cadence); `--distill trial` runs tau2 once per
  trial and dreams between trials — the paper's own data shows learning
  only from a task's second trial, so this is the cheaper cadence the spec
  expects to tie.
- **The use-window invariant is checked, not assumed.** One `X-PL-Session`
  per episode, the outcome logged before the episode ends and inside
  `use_window_seconds` of the first search; the plugin records `window_ok`
  per episode (the outcome is still sent — refuse the label, never the
  signal) and `--report` withholds every ratio if any episode violated it —
  a silent zero label is the failure PR #285 documented.
- **Instruments.** Customer = local Qwen under `Start-Qwen`'s reproducible
  config (never `-Fast`); agent = Claude Sonnet 5 at medium effort through
  `claude_shim.py --emulate-tools` on an eval-only port
  (`PSEUDOLIFE_BENCH_TAUBENCH_AGENT_URL`; the port guard refuses :8082/:8086);
  bench daemon on its own database and port. The adapter starts none of
  them and exits with the command to run.
- **No benchmark text in any prompt.** The plugin's prompt constants and the
  engine's rule prompt are checked by `tests/test_prompt_example_lifts.py`
  for banking vocabulary and for 4-gram overlap with the task set and the
  698 policy documents when the pinned checkout is present.

```bash
# smoke — 3 tasks x 2 trials, plumbing only; runs on the maintainer's word
python evals/taubench_adapter.py --condition instruction --rules entries \
    --out-tag lotj --smoke --task-ids-file local/data/tau2/tasks.txt
# report a finished learning run against the baseline rows; the task list
# is the denominator's authority (a task missing from the rows is a failure)
python evals/taubench_adapter.py --condition instruction --rules entries \
    --out-tag lotj --report --task-ids-file local/data/tau2/tasks.txt \
    --baseline-rows evals/results/taubench-baseline-lotj.jsonl
```

**No τ-bench number is published here.** The smoke and the full grid are
separate launches; the parity bar — instruction ≥ 1.6× our static-RAG
pass^1 with the paired bootstrap interval excluding 1.0×, the paper's
Sonnet 5 replication figure (its 2.6× headline is Mistral Large at a 0.064
baseline; experience has no Sonnet arm in the paper and carries no bar) —
and what each way of missing it would mean are preregistered in the spec,
amended 2026-09-09 before any learning-arm episode ran.

## Cognee on our instrument — the adapter (added 2026-09-07; no numbers yet)

Cognee's published BEAM-100K 0.79 cannot be read against the rows above
(GPT judge, per-type answer prompts, 20-question protocol), and the
2026-08-22 judge-transfer re-judge already showed the gap is not a judge
artifact. `evals/cognee_adapter.py` makes the comparison the
instrument-matched way: the same chats, the same `[session N, turn M]`
turn stamping, the same answerer + judge, the same rubric — with Cognee
doing only the thing it is being measured for, retrieval.

- **Retrieval modes only** (`chunks`, `chunks_lexical`, `summaries`,
  `temporal`). Cognee's `*_COMPLETION` modes answer with its own LLM and
  are refused: that would un-match the instrument.
- **Budget-matched by whole results.** `--context-chars` fills the cap
  with whole ranked results — rank-prefix per type, interleaved across
  types so a wide first type cannot starve the second — and every row
  records the *achieved* chars, not the requested cap. A mid-chunk
  `ctx[:n]` cut would have landed entirely on the coarser-grained system
  (2026-09-02 fairness review, before any comparison was run). `--top-k`
  caps retrieval width; Cognee's own default is 15.
- **The resume unit is the whole chat.** A `.cognified` marker records the
  batch count; a marker for fewer batches than requested is discarded and
  a marker-less populated root is wiped, so a cognify that died mid-flight
  (the full run spans nights) cannot serve two thirds of a chat as a whole
  one — the 2026-09-01 smoke left exactly such a bank behind.
- **Its own venv** (`.venv-cognee`, gitignored), so Cognee's dependency
  tree stays out of the bench venv. That means the adapter cannot import
  `beam_adapter`; the shared helpers (answer prompt, judge, turn stamp,
  chat loaders, the bench `_chat` with its thinking/sampler knobs) are
  duplicated, and `tests/test_cognee_adapter.py` holds every one of them
  **AST-identical** to its origin — an instrument change that is not
  mirrored fails the suite instead of quietly un-matching the Cognee row.
- Cognee is pointed at the bench Qwen server (`LLM_PROVIDER=custom`,
  instructor `json_schema_mode`) with CPU fastembed embeddings; every
  setting is `setdefault`, so an operator export wins. Per-chat banks
  live under `evals/results/banks/cognee-<tier>-<tag>/` (gitignored).

```bash
.venv-cognee/Scripts/python evals/cognee_adapter.py --beam-root <BEAM> \
    --tier 100K --out-tag <tag> [--smoke] [--top-k N --context-chars M]
.venv-cognee/Scripts/python evals/cognee_adapter.py --beam-root <BEAM> \
    --tier 100K --out-tag <tag> --report
```

Smoke-run end to end on 2026-09-01 (`--smoke`: 1 chat, 2 batches, 3
questions — plumbing validation only, and its bank was produced before the
whole-result budget fit, so nothing from it is kept). **No Cognee number
is published here.** The full 100K run is roughly 18 h of cognify plus
answer/judge and is a separate, explicitly launched job; its first
decision is which committed arm it is budget-matched against (`rag16` /
`rag48` by served chars), and whether Cognee's graph layer should be
represented via `GraphCompletionRetriever.get_context` without its
answerer.

### Heartbeat ledger for unattended runs (`run_ledger.ps1`)

`evals/run_ledger.ps1` writes one tab-separated line per beat (default
every 15 min) for a run identified by pid, rows file and stdout log:
rows written and the delta since the last beat, chats ingested, log size,
whether the run is alive, and **two** VRAM columns — `llama_mb` (the
serving process itself, via the Windows *GPU Process Memory* counter;
`nvidia-smi --query-compute-apps` returns N/A per process under WDDM) and
`other_mb` (everything else on the device). They catch different
failures: a serving-process drop to zero while the run is alive means the
server died under it and every later row is garbage; `other_mb` growth
is what starves a run, and a device total hides it (the first version
misread a browser window as run drift). Notes are spelled out per line —
`quiet`, `STALLED` (two consecutive beats with no new rows *and* no log
growth — a harness whose unit is a whole chat, like the Cognee adapter,
can go 30+ min without a row while its log grows), `NO-SMI` (the GPU
query failed; VRAM columns read `-1` and the ledger keeps beating rather
than dying on the driver wedge it exists to catch), `SERVER-GONE`,
`LOW-HEADROOM`, `RUN-EXITED` — so a 7am scan sees the word, not a diff of
two columns. `-ProgressPattern` says what a chat-done log line looks like
(default matches both `beam_adapter` and `cognee_adapter`). This is the
durable half of the unattended-operation rule (affirmative launch check,
15-minute heartbeat, auditable ledger).

```powershell
pwsh -NoProfile -File evals/run_ledger.ps1 -RunPid <pid> -RowsFile <run.jsonl> `
    -LogFile <run.log> -LedgerFile <ledger.tsv>
```

## Comparator arms — ReFind and no-memory (added 2026-09-01)

Two opt-in arms, both adopted from the 2026-09-01 briefing-backlog triage.
Both were smoke-run first (below) and then measured at the full 100K tier
on 2026-09-02 — the five-arm table further down is the first real
comparison; on LongMemEval they remain smoke-only.

| arm | flag | context | measures |
|-----|------|---------|----------|
| `refind` | `--refind` | an **agentic lexical loop** over the same formatted turns the bank holds: the answerer model plans BM25 queries for up to `--refind-rounds` rounds, narrowing by date range, never re-reading a turn it already inspected, with session-aware rank fusion; the surviving turns are budget-matched to the rag control | the honest lexical baseline ([ReFind, arXiv 2608.12888](https://arxiv.org/abs/2608.12888)) — single-shot BM25 badly understates it, and without it a claim about the structural stack (bands, cortex, graph) has no floor to beat |
| `nomem` | `--nomem` | nothing — the question and this harness's own task framing, answer-length policy included | the memory-off floor ([MemTrapBench, arXiv 2608.20202](https://arxiv.org/abs/2608.20202), where all five frameworks tested scored *below* it). If memory-on does not beat memory-off, the win is imaginary |

The ReFind loop only **retrieves**; its context is answered by the
harness's own answerer and graded by the harness's own judge, so the arm
is instrument-matched to `rag`/`cortex`/`hybrid` (the same rule the Cognee
adapter follows — retrieval modes, never completion modes). It searches
the *identical* formatted turns that were stored into the bank, so a
`refind` − `rag` delta is about the retrieval loop and nothing else. Cost
per question is `--refind-rounds` extra planner calls (default 3) on top
of the arm's own answer + judge calls; `--nomem` costs one answer + its
judge items.

The loop's knobs — session fusion weight 0.3, 3 rounds, 3 queries per
round, 8 turns inspected per query — are **declared defaults, not
measured values**: ReFind publishes no fusion weight and no sweep has been
run here. Every one of them is a flag (`--refind-session-weight`,
`--refind-rounds`, `--refind-max-queries`, `--refind-per-round-k`, plus
`--refind-top-k` to break the budget match deliberately) so they can be
measured before anything is claimed from a number this arm produces. The
one constant that is not a flag is the 400-character snippet the planner
sees per turn, which is display width, not retrieval.

Ranking runs the fusion twice, and the second pass is the one that
decides what is served: once inside a query, to choose what that query
inspects, and again over the **union of everything inspected** at serve
time. Normalising per query would put every query's best hit at exactly
1.0, so a lone weak hit from a late round would tie the strongest hit of
the first and win on tie-break — caught in review before the arm ever
ran, and pinned by
`test_serve_ranking_fuses_across_rounds_not_per_query`.

```bash
# both comparator arms alongside the usual three, one chat first
PYTHONPATH=. python evals/beam_adapter.py --beam-root <path-to-BEAM> \
    --tier 100K --extractor qwen-27b --out-tag refind-smoke \
    --refind --nomem --limit-chats 1
# the comparison proper: full tier, all five arms
PYTHONPATH=. python evals/beam_adapter.py --beam-root <path-to-BEAM> \
    --tier 100K --extractor qwen-27b --out-tag refind-100k --refind --nomem
```

### First smoke, 2026-09-01 — plumbing only, not a measurement

Both arms ran for the first time on the reproducible Qwen3.8 server
(stock `llama-server`, `--cache-type-k/v q8_0`, verified by process
inspection): BEAM 100K chat 1 (20 questions, all five arms) and
LongMemEval oracle (5 knowledge-update questions, all five arms).
Artifacts: `beam-100K-qwen-27b-refind-smoke.jsonl(.summary.json)` and
`longmemeval-ku-oracle-qwen-27b-refind-smoke.jsonl(.summary.json)`.

**No accuracy from these runs is quoted anywhere, here or in the
CHANGELOG, and none should be.** One chat and five questions cannot
separate arms — read the committed summaries if you want to see them, and
treat them as plumbing receipts.

What the smoke *does* establish, from the per-row `refind_trace`:

- The loop behaves like a loop. On BEAM it used 2.9 of its 3 rounds on
  average, issued 7.4 distinct queries per question (cap 9), and
  accumulated 49 inspected turns per question (cap 72) — reformulating
  between rounds rather than repeating itself, which is what
  skip-already-inspected is for.
- It served **exactly 6 turns on every question of both runs**, the rag
  control's budget.
- **0 plan failures and 0 fallbacks** across 25 questions: the local model
  returned parseable JSON plans every time, and no window emptied the
  search.
- Temporal narrowing fires but is not the main channel: 7 of 49 BEAM
  rounds proposed a date window, and one LongMemEval question narrowed to
  a 3-day range and answered correctly.
- The no-memory arm was served a genuinely empty context on every row and
  abstained on the LongMemEval questions, as its prompt tells it to.

One asymmetry worth carrying into any real run: the arms are matched by
**turn count, not characters**. ReFind's 6 turns averaged ~17.4k chars
against the rag control's ~14.2k (hybrid sits at ~16.1k), because the loop
tends to select longer turns. A future run reading a refind-vs-rag delta
should say so, or add a character-matched variant.

### Full tier, 2026-09-02 — the first five-arm measurement

`beam-100K-qwen-27b-chip12-b16.summary.json` (rows in the `.jsonl` beside
it): 20 chats, 400 questions, every arm at a matched 16-turn budget,
reproducible Qwen3.8 answerer and judge, **one replicate**. The `rag` and
`hybrid` rows reproduce the committed `p1-b16` run at a paired delta of
exactly 0.0000 over all 400 rows
(`beam-100K-qwen-27b-p1-b16.vs-chip12-b16.paired.json`; the chip-5
comparison beside it carries the same control at 0.0000), so the
cross-arm deltas below sit on a zero instrument-noise floor. The paired
column is written by `evals/beam_within_run_pairs.py` into
`beam-100K-qwen-27b-chip12-b16.arms-vs-rag.json` (sign-flip permutation,
10k draws, seed 0, so the smallest reportable p is 1/10001; the CI is
1.96 × SE over the 400 per-row deltas).

| arm | score | vs rag, paired | served chars/q |
|---|---:|---|---:|
| rag | 0.6425 | control | 22,158 |
| refind | 0.6272 | −0.0152 ± 0.0362 (p 0.41) | 41,757 |
| hybrid | 0.6226 | −0.0199 ± 0.0285 (p 0.18) | 24,398 |
| cortex | 0.2829 | −0.3595 ± 0.0485 (p < 0.0001) | 2,207 |
| nomem | 0.1812 | −0.4612 ± 0.0479 (p < 0.0001) | 0 |

Two findings, both of which bound earlier readings on this page:

- **The no-memory floor is not diffuse, and on abstention it wins.**
  `nomem` is exactly zero on 7 of the 10 types and scores 1.000 on
  abstention, 0.469 on preference_following and 0.344 on
  instruction_following. On abstention that beats every memory arm
  (cortex 0.950, rag 0.725, hybrid 0.650, refind 0.575): refusing is the
  correct answer there, and an arm served nothing always refuses.
  62 of 400 rows score full marks with an empty context. Any BEAM number,
  ours or a vendor's, carries this floor — and the cortex arm's abstention
  lead, the number this page and the README used to call the fact spine's
  one decisive win, is a calibration property of a small context, not
  evidence that memory recalled anything.
- **The agentic lexical loop does not beat naive cosine RAG.** `refind`
  served 1.9× the characters (41,757 vs 22,158 mean characters per
  question) for a delta that is negative and not significant. It sits above
  the control on three of the ten types, but only contradiction_resolution
  (0.616 vs 0.500) clears the judge-transfer floor this page reports
  (mean |item delta| 0.073); temporal_reasoning (0.669 vs 0.644) and
  event_ordering (0.496 vs 0.472) sit inside it. The arms are matched by
  turn count, not characters — the asymmetry the smoke flagged — so read
  the refind row as "more text, same score".

The LongMemEval side of these arms is still smoke-only.

### Gold-answer leak check (`leak_check.py`)

The [SR-TTT retraction](https://arxiv.org/abs/2603.06642) came down to the
gold answer already sitting in the context the model was handed, so the
reported win measured nothing. Every BEAM row now records
`gold_in_question` at answer time, `--report` carries a `leak_check` block
(how many rows named their own gold answer, and every arm's mean with
those rows excluded), and the same check runs standalone over any judged
artifact — BEAM `*_score` rows or LongMemEval `*_correct` rows:

```bash
python evals/leak_check.py --in evals/results/<artifact>.jsonl
```

It always writes its report (`<artifact>.leakcheck.json`) and exits 1 when
any row leaked, so it can gate a promotion. Rows whose gold answer is too
short or generic to test (`yes`, a bare number) are reported as
**untestable** rather than counted clean. It also flags a context-free arm
that was served a context — a `nomem` row with content in it would flatter
memory-off in exactly the comparison the arm exists to make.

Run over the committed 2026-08-21 BEAM run (400 rows), it finds
**0 leaked rows**. Its untestable rows split
**200 `no_gold`** and **10 `trivial_gold`**: five of BEAM's ten question
types are rubric-judged and carry no gold string at all, so this check
cannot speak to half of that benchmark — and says so rather than
reporting those rows clean. The arm means it recomputes reproduce the
run's committed summary exactly
(rag 0.5005, cortex 0.2918, hybrid 0.4682), which is what makes the
recomputation trustworthy as a leak-free comparator. Artifact:
`beam-100K-qwen-27b-beam100k-qwen38.leakcheck.json`.

Beside those, the report carries each arm's mean over only the 190 rows
the check could examine: **rag 0.4789, cortex 0.1759, hybrid 0.4229**.
That is a different slice of the same run, not a correction to it — and
the gap is a fact about where each arm earns its score, not about
leakage. The rubric-only types it drops include abstention, the cortex
arm's best type (0.950 above — and see the no-memory floor in the
five-arm table), so removing them costs that arm the most.

### Memory-only answerability + pathway evidence (`answerability_probe.py`)

[AWM](https://arxiv.org/abs/2608.25618) removed the source context and
asked whether each question could still be answered from the agent's
terminal memory alone — and found **42.5% of correct answers could not
be reproduced from memory alone**: right answers whose notes were too
thin to support them later. End-to-end QA cannot see that failure, and
this stack is structurally exposed to it (dream claims and digests are
written while the full session is still in context).
[PAST-Bench](https://arxiv.org/abs/2608.04003) asks the per-row sibling:
does a correct answer actually follow the save → retrieve → use pathway?

```bash
python evals/answerability_probe.py --in evals/results/<artifact>.jsonl
```

Per arm, over the persisted contexts (CPU-only re-parsing, no model):
is the gold contained in the arm's served context — a two-step ladder
(`span`: a gold variant as a contiguous normalized token sequence;
`tokens`: every content token present — the reading a sentence-shaped
BEAM gold needs), crossed with the arm's verdict into four cells. The
interesting ones: `answerable_wrong` (an answering failure, the context
sufficed) and `unanswerable_correct` — the **AWM red-flag candidates**,
right answers without containment support. Containment is a floor, not
a judge, and it errs in **both directions**: the strict `span` rung
misses inference-phrased golds ("you *increased* the limit" is not
containable in the cortex arm's served chain — `two cups`, earlier
`one cup` — which plainly supports it), while the loose `tokens` rung
can accept content tokens scattered across a large served context that
no single passage states. So the red-flag cell is a **noisy candidate
set, not a bound**; the per-arm `answerable_by` split says how much of
the answerable side rests on the loose rung, and the judge-based level
(`--judge`, "can this be answered from this context alone?") is wired
to decide the cell: it probes the judge server up front and fails fast,
annotates rows resumably (`{arm}_answerable_judge`, stripped by every
rebuild/replicate path), and has deliberately not been run yet. The
same parse emits per-row **pathway evidence** for every correct answer:
which served entries carry the gold (`supported` / `unsupported` /
`spanning` when the gold is only assembled across entries), with the
supported share per arm. Two row classes classify out with their own
reasons instead of polluting the cells: abstention rows (their gold
names an absence — a right abstention with no memory support is the
designed outcome) and context-free arms (`nomem` is served nothing by
construction, so its correct answers are the arm's accuracy, not red
flags). Both harnesses' `--report` carry the block on any artifact with
persisted contexts.

Over the committed ceiling-e2e run (**78 rows**, 45 testable per arm —
**27 `trivial_gold`, 6 `abstention`**): answerable shares
**rag 0.9556, hybrid 0.9111, cortex 0.6222**; red-flag candidates
**rag 2, hybrid 1, cortex 3** of each arm's correct-testable answers;
and the cortex arm's wrong answers are dominated by storage/retrieval
(**14** `unanswerable_wrong` against 4 `answerable_wrong`) — when cortex
is wrong, the fact context usually never contained the gold, matching
the extractor-bottleneck reading of the e2e table above. Pathway
supported shares among examined correct answers:
**rag 0.9189, hybrid 0.9429, cortex 0.8889**. A committed audit of all
**six red-flag arm-rows (three distinct questions)** records verdict
`inference_gap` for each, with the served-evidence snippet quoted per
arm-row: the served context supports the answer without containing its
wording (the engineers-led 4→5 chain, the one-cup→two-cups chain, the
listed road bike). So this run surfaces **no confirmed memory-support
failure** — deciding the cell for real is the judge level's job.
Artifacts:
`longmemeval-ku-oracle-qwen-27b-ceiling-e2e.answerability.json`,
`longmemeval-ku-oracle-qwen-27b-ceiling-e2e.redflag-audit.json`.

The committed 2026-08-21 BEAM run predates context persistence, so the
probe classifies all **400 rows** untestable — **200 `no_gold`,
10 `trivial_gold`, 190 `no_context`** — and can say nothing about it
retroactively; the artifact records exactly that
(`beam-100K-qwen-27b-beam100k-qwen38.answerability.json`, `n_testable`
**0** on every arm). The two refind-smoke artifacts (contexts persisted,
all five arms) carry probe artifacts as plumbing receipts — n is far too
small to read as measurement.

## Findings — 2026-08-03 to 2026-08-24

| finding | evidence |
|---|---|
| **Abstention is the fact spine's best type — and a no-memory arm beats it there.** On BEAM's abstention questions the cortex arm scores **0.950** against naive RAG's 0.775 — a small curated fact context refuses where a raw-turn context confabulates — and the number is **identical under two independent judges** (local Qwen3.8 and an Opus-class CLI judge over the same recorded answers). The 2026-09-02 five-arm run bounds it: on the same 40 questions an arm served no memory scores 1.000, so this is a calibration property of a small context, not evidence of recall. Retired as "the one decisive win" on 2026-09-04. | `beam-100K-qwen-27b-beam100k-qwen38.summary.json`, `beam-100K-qwen-27b-beam100k-qwen38.rejudge-opus5.summary.json`, `beam-100K-qwen-27b-chip12-b16.summary.json` |
| **Budget-matched, the hybrid arm ties the raw-turn control — it does not lose.** The hybrid arm (facts + turns) historically served 3 raw turns against rag's 6; at a matched 16/16 budget with the Phase-1 fixes, rag 0.6425 vs hybrid 0.6226 (−0.020 ± 0.029, a wash). Earlier "hybrid loses" readings were the halved turn window. | `beam-100K-qwen-27b-p1-b16.summary.json`, `beam-reader-volume-grid-verdict.json` |
| **Judge transfer on BEAM is small — measured, not assumed.** Re-judging 400 identical responses with an Opus-class judge moved rag −0.002, cortex +0.007, hybrid −0.016, against a same-judge stability floor of mean \|item delta\| 0.073. Deltas below that floor are not findings. | `beam-100K-qwen-27b-beam100k-qwen38.rejudge-opus5.summary.json` |
| **Most of the gap to published leaderboard numbers is the reading stack, not the memory layer.** Context volume dominates: widening naive-RAG context from 6 to 48 turns (roughly the published systems' budget) is +0.186 ± 0.041 and takes a local 27B reader to 0.665 full-tier, while swapping in a frontier reader over byte-identical contexts adds only ~+0.04 (not significant at 48 turns). | `beam-readersweep-verdict.json`, `beam-reader-volume-grid-verdict.json` |
| **Three weaknesses survive any reading stack**: summarization (0.38 → 0.47 across the whole budget sweep — a whole-chat rubric needs a mid-density layer, not more turns), event ordering (0.21 → 0.52, still the weakest type), and abstention *degrading* with volume (0.62 → 0.50 — wider context invites confabulation, which is exactly what the small-context fact channel avoids). | `beam-readersweep-verdict.json` |
| **Cross-bench agreement.** BEAM's per-ability shape matches the LongMemEval 500-question per-type shape: strong on canonical-fact abilities, weak wherever an answer must be aggregated across sessions or ordered in time. Two independent benchmarks say the gap is cross-session aggregation, not fact fidelity. | `beam-100k-verdict.json` (`cross_bench_convergence`) |

Caveats that bound all of the above: single replicate per configuration
(no significance claims except where a verdict file states a CI); the
reader sweep is 116 of 400 rows, chats 1–7, so per-type rows are n=10–12
and directional only; a CLI answerer/judge is not bit-reproducible; and
only the 100K tier has been run — 500K/1M/10M are unmeasured.

## Retrieval-pool probe (`retrieval_pool_probe.py`, 2026-09-04)

> **Historical:** `retrieval_pool_probe.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

A **retrieval proxy, not a verdict.** It answers "does the gold-bearing
turn reach the served window?" under each candidate-pool setting, and
nothing about whether an answerer then gets the question right. Only a
judged run decides these knobs — the standing regression gate does not
reach them (scope warning below), so a dedicated one was run: **both
settings lose**, and the verdict table is at the end of this section.

Run (CPU only; no Postgres, no GPU, no judge, no network):

```bash
python evals/retrieval_pool_probe.py          # writes results/retrieval-pool-probe-<today>.json
python evals/retrieval_pool_probe.py --haystack 0   # synthetic corpus alone
```

Corpus: the 10 knowledge-update pairs + 6 distractors from
`ladder_sweep.py`, ingested initials → distractors → updates, buried in
400 real conversational turns whose TEXT is read from the
`band_ablation.py` band-state dumps under `results/banks/` — resolved by
content through `bank_dumps.py`, never by directory name (see "Which
replay a probe reads") — and re-encoded with the current backbone. Those
directories are gitignored, so a fresh worktree has to copy or link one
from the main checkout; without it the probe runs synthetic-only and says
so in the artifact.

Why not LongMemEval gold: no dump under `results/banks/` can score recall
over `cms.retrieve()`. `dump_bank` persists cortex facts only (turns
absent, `source_entries` stripped), and the band-state dumps carry no
gold-turn labels — the `has_answer` markers live in the dataset, not the
dump. Only their turn text is borrowed here; the dumps' own vectors are
never read, which is why the committed `20260904` numbers do not depend
on which replay supplied the text.

**Result — `results/retrieval-pool-probe-20260904.json` (null):**

| multiplier | fusion | reranker | recall@6 | stale leak | churn vs shipped | latency |
|---|---|---|---|---|---|---|
| 1 | weighted_sum | off | 0.700 | 0.300 | — (baseline) | 52 ms |
| 1 | weighted_sum | on  | 0.700 | 0.300 | 0.000 | 112 ms |
| 1 | rrf | off | 0.700 | 0.300 | 0.183 | 55 ms |
| 1 | rrf | on  | 0.700 | 0.300 | 0.183 | 214 ms |
| 4 | weighted_sum | off | 0.700 | 0.300 | 0.283 | 48 ms |
| 4 | weighted_sum | on  | 0.700 | 0.300 | 0.283 | 373 ms |
| 4 | rrf | off | 0.700 | 0.300 | 0.317 | 75 ms |
| 4 | rrf | on  | 0.700 | 0.300 | 0.333 | 560 ms |

Every cell scores 0.700 with the *same three misses*, so on this proxy the
knobs buy nothing: the misses are questions whose gold turn no pool width
reaches. What they do change is *which* turns are served — 18–33% of the
served set — which is exactly the difference a judged run scores. The
null here is uninformative rather than negative *as a proxy*; the judged
verdict below is what settled the knobs, and it is negative. The cost
side is not null either: multiplier 4 with the reranker on is 7–11x the
shipped latency, because rerank-then-cut hands the cross-encoder ~4x the
pairs.

Power caveat: 10 gold queries whose gold values are rare tokens the BM25
channel already nails, over a 426-entry bank. Read the table as "no signal
at this scale", not "no effect".

**Scope warning — the regression gate does not cover these knobs.**
`regression_gate.ps1` stage 1 runs `rebuild_contexts.py`, which rebuilds
the CORTEX fact ranking offline and copies the associative (`rag`, hybrid
raw-memory) context verbatim, because no band state was dumped. The
candidate-pool knobs live on `cms.retrieve`. Measuring them judged means a
full `--phase extract` re-run with the sanctioned env overrides, which
`ladder_sweep.build_service` applies and `bench_env_knobs()` stamps into
the summary:

```powershell
$env:PSEUDOLIFE_BENCH_POOL_MULT = "4"   # unset = shipped default 1
$env:PSEUDOLIFE_BENCH_FUSION    = "rrf" # unset = shipped weighted_sum
$env:PSEUDOLIFE_BENCH_RERANK    = "1"   # unset/0/false/off = shipped default off (cross-encoder)
$env:PSEUDOLIFE_BENCH_RERANK_TOP_N = "32"  # unset = shipped budget 20; the WHOLE pool must fit or the pass skips
python evals/longmemeval_bench.py --dataset oracle --extractor e4b-ft `
    --tag arm1-pool --phase extract
python evals/longmemeval_bench.py --dataset oracle --extractor e4b-ft `
    --tag arm1-pool --phase answer      # Start-Qwen first (qwen_server.ps1)
```

An invalid value aborts rather than silently serving the default
(`tests/test_bench_pool_knobs.py`).

### Judged verdict (2026-09-04): the knobs lose

That `--phase extract` re-run was done. Three runs over the LongMemEval
knowledge-update **oracle** slice (n=78, qwen-27b extraction, identical
judge and answerer): the shipped control, multiplier 4 + rrf, and
multiplier 4 + weighted_sum. Accuracy @ mean context tokens, with the
paired delta against the control, its bootstrap p (10 000 draws, seed 0)
and per-question wins/losses:

| arm | shipped (`pool-ctl`) | mult 4 + rrf (`pool-m4rrf`) | mult 4 + weighted_sum (`pool-m4sum`) |
|---|---|---|---|
| naive RAG (top-6 turns) | 0.859 @ 1184.1 tok | 0.744 @ 1793.0 (-0.115, p 0.0506, 4W/13L) | 0.782 @ 1643.0 (-0.077, p 0.1071, 2W/8L) |
| cortex facts only | 0.667 @ 96.7 tok | 0.667 @ 96.7 (0.000, p 1.0, 0W/0L) | 0.667 @ 96.7 (0.000, p 1.0, 0W/0L) |
| hybrid (facts + top-6 turns) | 0.897 @ 1289.7 tok | 0.833 @ 1898.6 (-0.064, p 0.1265, 1W/6L) | 0.872 @ 1748.6 (-0.026, p 0.6194, 1W/3L) |
| commit-gated cascade | 0.846 @ 389.4 tok | 0.846 @ 598.7 (0.000, p 1.0, 1W/1L) | 0.859 @ 544.5 (+0.013, p 1.0, 2W/1L) |

**The cortex arm is the control with identical input.** It never touches
`cms.retrieve`, so it scores 0.667 in all three runs with 0 wins and 0
losses. Corrected 2026-09-05: that is 0 of 78 flipped, which **bounds**
the noise floor at ≤3.8% at 95% (rule of three) — it is not the "noise
floor of exactly zero" this paragraph used to claim, because no finite
run of identical inputs can measure a rate of zero. What makes the bound
tight is causal rather than statistical: the answerer is deterministic
and the cortex arm's served context is byte-identical across every cell,
so it has nothing to flip on. The two RAG deltas above (-0.115, -0.077)
are several times that bound and are real differences in the served
context; the cascade's +0.013 is one question and sits inside it, which
is why the reading below already calls it noise.

**Reading it honestly.** Nothing is positive except the cascade's single
+0.013 under weighted_sum, which is one question (2W/1L, p 1.0) and is
noise. Neither RAG delta clears p < 0.05 at n=78 — rrf's -0.115 lands at
p 0.0506, a hair outside — so the individually-significant claim is not
available. What *is* available is the pattern: every arm that moves at
all moves down, under both knobs, while the turn-serving arms' context
cost rises by 36-54% (the token columns above: +35.6% to +53.7% on
rag/hybrid/cascade, cortex unchanged). A
knob that costs that much more context to lose 0.115 on its primary arm
does not need a tighter p-value to be declined.

**All three runs above measured the cross-encoder OFF**, against an
empty reference bank. That was deliberate, not an oversight: it is the
only combination the CAUTION on `SearchConfig.fusion` permits, because
under rrf the reranker's `fusion_weight` collapses to
cross-encoder-only ordering and un-rescaled reference cosines outrank
every memory. Whether a widened pool pays off *with* the cross-encoder
— the configuration the whole retrieve-then-rerank shape was built for
— was measured the next day under `weighted_sum`, in the two cells
below. It does not change the verdict above.

Artifacts (all committed):
`results/longmemeval-ku-oracle-qwen-27b-pool-{ctl,m4rrf,m4sum}.jsonl`
and their `.summary.json`; paired comparisons
`results/compare-pool-m4rrf-pairs.json` and
`results/compare-pool-m4sum-pairs.json`.

This is why both knobs ship at today's behaviour, stay off the Console
(`tests/test_console_knob_gapfill.py`), and are documented as measured
losers rather than as unmeasured options.

#### Reranker-on cells (2026-09-05): the reranker is a wash

Turning the cross-encoder on recovers the width penalty and converts
none of it into a win. Two more judged runs over the same slice
(LongMemEval knowledge-update **oracle**, n=78, qwen-27b extraction,
the reproducible Qwen3.8 server, the same judge and answerer as the
three runs above), both with the reranker ON:

```powershell
$env:PSEUDOLIFE_BENCH_RERANK    = "1"
$env:PSEUDOLIFE_BENCH_FUSION    = "weighted_sum"  # NOT rrf - see the CAUTION above
$env:PSEUDOLIFE_BENCH_POOL_MULT = "4"             # "1" for the pool-m1rr cell
$env:PSEUDOLIFE_BENCH_RERANK_TOP_N = "24"         # m4rr only — see below
```

Since the bounded-reranking change (2026-09-22) the pass scores the whole
combined pool or skips it with `candidate_budget_exceeded`. The `m4rr`
cell's associative pool is `RAG_TOP_K` (6) x 4 = 24 candidates, over the
shipped `top_n` budget of 20, so a rerun at the default budget serves the
un-reranked order under a reranker-on stamp; the 2026-09-05 artifact was
produced under the earlier head/tail rule (top 20 of 24 reranked) and is
not directly comparable to either. Set `PSEUDOLIFE_BENCH_RERANK_TOP_N` to
at least the pool width (24 here; `m1rr` fits at 6 and needs nothing).
The summary stamps `reranker.top_n` (`null` = shipped 20) so a rerun can
be audited either way.

`weighted_sum` is not a preference: under `rrf` the reranker's
`fusion_weight` collapses to cross-encoder-only ordering, so an
rrf + reranker cell would measure the cross-encoder alone rather than
the fusion, and would not be comparable to anything. `pool-m1rr`
isolates the reranker at the shipped pool width; `pool-m4rr` is the
wide pool the reranker was supposed to rescue.

Accuracy @ mean context tokens, all five cells:

| arm | shipped (`pool-ctl`) | m4 + rrf (`pool-m4rrf`) | m4 + sum (`pool-m4sum`) | m1 + rerank (`pool-m1rr`) | m4 + rerank (`pool-m4rr`) |
|---|---|---|---|---|---|
| naive RAG (top-6 turns) | 0.859 @ 1184.1 tok | 0.744 @ 1793.0 | 0.782 @ 1643.0 | 0.872 @ 1184.1 | 0.885 @ 1505.5 |
| cortex facts only | 0.667 @ 96.7 tok | 0.667 @ 96.7 | 0.667 @ 96.7 | 0.667 @ 96.7 | 0.667 @ 96.7 |
| hybrid (facts + top-6 turns) | 0.897 @ 1289.7 tok | 0.833 @ 1898.6 | 0.872 @ 1748.6 | 0.885 @ 1289.7 | 0.885 @ 1611.0 |
| commit-gated cascade | 0.846 @ 389.4 tok | 0.846 @ 598.7 | 0.859 @ 544.5 | 0.833 @ 389.4 | 0.872 @ 519.3 |

Paired against the same `pool-ctl` control, with the bootstrap p
(10 000 draws, seed 0) and per-question wins/losses:

| arm | `pool-m1rr` vs ctl | `pool-m4rr` vs ctl |
|---|---|---|
| naive RAG (top-6 turns) | +0.013, p 1.0, 2W/1L | +0.026, p 0.694, 4W/2L |
| cortex facts only | 0.000, p 1.0, 0W/0L | 0.000, p 1.0, 0W/0L |
| hybrid (facts + top-6 turns) | -0.013, p 1.0, 0W/1L | -0.013, p 1.0, 1W/2L |
| commit-gated cascade | -0.013, p 1.0, 0W/1L | +0.026, p 0.5053, 2W/0L |

**The knob was live.** Both new summaries carry
`bench_env.reranker.enabled: true`, and the `pool-ctl` summary carries
no `reranker` key at all. That stamp is what makes these cells
comparable: it is evidence the runs differ in the reranker and not in
something unrecorded, the same role `bench_env.candidate_pool` already
plays for the pool width. The cortex arm remains the control — 0.667
with 0W/0L in both new cells, as in all three 2026-09-04 runs. Read that
as a bound, not as a zero: 0 of 78 flipped puts the noise floor at ≤3.8%
at 95% (rule of three), tight for the causal reason above — deterministic
answerer, cortex context byte-identical across all five cells. It
matters here in a way it did not on 2026-09-04, because these deltas are
small: every `pool-m1rr` delta in the table above is ±0.013, exactly one
question, and one question in 78 is 1.3% — inside the bound. On the same
reading `pool-m4rr`'s +0.026 is two questions, 2.6%, also inside it. That
is the quantitative form of the verdict below: these cells are a wash.

**Reading it.** At the shipped width the reranker cannot change *what*
is served, only the order: `pool-m1rr`'s context tokens are identical
to the control's on every arm, to the tenth of a token, because at
multiplier 1 the candidate pool equals the served count. What is left
is ordering, and ordering moves about one question per arm in each
direction — +0.013 on rag, -0.013 on hybrid and cascade, every one of
them at p 1.0. At multiplier 4 the reranker does do the job it was
built for: it undoes the width penalty, lifting rag from `pool-m4sum`'s
0.782 back to 0.885, which is +0.026 *over* the control instead of the
-0.077 without it. But +0.026 is two questions net at p 0.694, it buys
that with 27% more context on the rag arm (1505.5 against 1184.1
tokens), and the hybrid arm — the strongest arm on this slice — still
lands 0.013 *below* control. The reranker rescues the wide pool from
being a loser without making it a winner. Both pool knobs and the
reranker stay at their shipped defaults, and the retrieve-then-rerank
shape is now measured rather than assumed.

Wall time comes from the artifacts, not from a stopwatch. Every judged
row carries a `wall_seconds` field — the elapsed time of that question's
`--phase extract` body, written per row by `longmemeval_bench.py` — so
summing it across each cell's 78 rows gives that cell's extract leg
exactly. With the cross-encoder ON: **96.5 min** (`pool-m4rr`) and
**66.3 min** (`pool-m1rr`). With it off: **40.1 min** (`pool-ctl`),
**39.1 min** (`pool-m4rrf`) and **38.9 min** (`pool-m4sum`). That is
**2.45x** and **1.68x** the reranker-off mean — the range is
**1.7-2.5x**, not the "2-3x" an earlier version of this paragraph
quoted from the terminal rather than from the artifacts, and the
reranker-off cells are 40 min rather than the 35 it also quoted.

It is still not a controlled benchmark: the machine was running other
jobs throughout, and `wall_seconds` times the whole per-question extract
body rather than the cross-encoder alone. Read it as "the cross-encoder
costs real time on a full re-extraction", directionally consistent with
the 7-11x per-search latency the proxy table above measures under
controlled conditions.

Artifacts (all committed):
`results/longmemeval-ku-oracle-qwen-27b-pool-{m1rr,m4rr}.jsonl` and
their `.summary.json`; paired comparisons
`results/compare-pool-m1rr-pairs.json` and
`results/compare-pool-m4rr-pairs.json`.

**Regression gate for the v35 label carrier (2026-09-03).** Two paired
checks confirmed the write-time `authority`/`distortion_tolerance` labels
(and their `constraint`-carrier dream logic) don't move numbers where no
label fires. `ladder_pair_compare.py` re-ran the extraction ladder's
deterministic metrics (`gold_recoverable`/`stale_leak`/`tokens_per_query`)
pre- and post-#245 on the unlabelled ladder corpus and found them
verdict-identical on both rungs, as predicted
(`evals/results/ladder-chip5-paired-verdict.json`).
`beam_cross_run_paired.py` paired the full BEAM 100K run at the matched
16/16 budget against the 2026-09-02 pre-#245 baseline on all 400
questions: the identical-input `rag` control moved 0.0000, hybrid
+0.0004±0.0014, cortex +0.0036±0.0029 — every delta inside the control's
own noise. The 30 rows whose served context differed all sit in the two
chats where the write-time heuristic labelled a slot `constraint` (3 of
1099 facts; `quoted` fired on 11), confirming the recall pin is the only
thing the label change touched
(`evals/results/beam-100K-qwen-27b-chip5-b16.vs-chip12-b16.paired.json`).

Bank dumps and served contexts persist per run under
`evals/results/banks/beam-<tier>-<extractor>-<tag>/` (gitignored), so a
serving-knob rerun or a re-judge recomposes from persisted state instead of
re-paying the ~5h ingest/extraction phase.

## Forgetting sweep (`forgetting_sweep_probe.py`, 2026-09-05)

> **Historical:** `forgetting_sweep_probe.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

The distractor-scale probe (`distractor_scale_probe.py`, 2026-08-15,
preregistered in
`docs/superpowers/specs/2026-08-15-distractor-scale-probe-preregistration.md`)
measured what accumulation costs: evidence-in-top-6 falls 0.830 (1x) →
0.597 (15x) → 0.513 (31x) as the pool grows, while nothing ever evicts on
the flat default. It left its own follow-up open in as many words — no
experiment had forced eviction and asked *which* victims to pick, or
whether not evicting at all beats picking badly. **This probe answers
that, and the answer is that keeping everything wins.**

Same construction, CPU only, no GPU/judge/daemon: the same 78
knowledge-update dumps, the same RNG-free rotation, the same
`band_ablation.select_topk` mirror (flat, recency off, BM25 on), the same
five scales. The only new step is a **sweep** that reduces the pooled bank
to a capacity `C` before selection.

```bash
python evals/forgetting_sweep_probe.py     # writes results/forgetting-sweep-probe-20260905.json
python evals/forgetting_sweep_probe.py --dumps <band-state-dir> --limit 3
```

| arm | evicts |
|---|---|
| `none` | nothing — the distractor probe's own numbers, reproduced as the control |
| `balanced` / `recency_heavy` / `surprise_heavy` | the lowest `RetentionPolicy.source_weighted_score`, the shipped `_evict_one` scoring, called offline |
| `random` | uniformly at random, seeded — the floor a policy must beat |
| `oracle` | never a gold-evidence entry, randomly among the rest — the ceiling victim choice can reach |

Capacities are per question: **C1** = that question's 1x pool size
(~490), **C3** = its 3x pool size (~1,470). A scale already at or below
the capacity is a no-op and is reported as one.

**Result — `results/forgetting-sweep-probe-20260905.json`,
evidence-in-top-6 (n=78, mean pool size in the second column):**

| capacity | scale | pool | `none` | `balanced` | `recency_heavy` | `surprise_heavy` | `random` | `oracle` |
|---|---|---|---|---|---|---|---|---|
| C1 | 1x | 488.3 | 0.8299 | 0.8299 | 0.8299 | 0.8299 | 0.8299 | 0.8299 |
| C1 | 3x | 1464.8 | 0.7583 | 0.1528 | 0.0807 | 0.1528 | 0.4216 | 0.9030 |
| C1 | 7x | 3418.0 | 0.6840 | 0.0465 | 0.0064 | 0.0465 | 0.1390 | 0.9063 |
| C1 | 15x | 7324.2 | 0.5969 | 0.0192 | 0.0000 | 0.0192 | 0.0710 | 0.9191 |
| C1 | 31x | 15136.7 | 0.5130 | 0.0000 | 0.0000 | 0.0000 | 0.0198 | 0.9121 |
| C3 | 7x | 3418.0 | 0.6840 | 0.2736 | 0.0791 | 0.2736 | 0.3522 | 0.8571 |
| C3 | 15x | 7324.2 | 0.5969 | 0.0652 | 0.0064 | 0.0652 | 0.1491 | 0.8752 |
| C3 | 31x | 15136.7 | 0.5130 | 0.0454 | 0.0000 | 0.0454 | 0.0845 | 0.8666 |

(C1/1x, C3/1x and C3/3x are capacity no-ops — the pool is already at or
under C, so every arm returns the control's numbers. The swept pool holds
488.3 entries at every scale under C1, and 1464.8 under C3.)

**Verdict against the preregistered bars**
(`docs/superpowers/specs/2026-09-05-forgetting-sweep-preregistration.md`;
the gate cell is C1/15x, paired sign-flip permutation, 10k perms, seed 0):

- **G-F0 (control): PASS, exactly.** The `none` arm reproduces the
  2026-08-15 artifact across all 390 question × scale cells on pool size,
  evidence-in-top-6, -top-3, any-served and rank-of-first-evidence.
  Latency is excluded as machine-dependent.
- **G-F1 (does a shipped sweep pay?): NO, by a mile.** The bar was
  ≥ +0.05 with p < 0.05; the measured deltas against no sweep are
  **−0.5777 (balanced), −0.5969 (recency_heavy), −0.5777
  (surprise_heavy), all p < 0.0001**. Sweeping to a lean bank costs
  about two and a half times what accumulating to 15x costs.
- **G-F2 (is victim choice worth anything?): YES.** `oracle − none` =
  **+0.3222, p < 0.0001**, and the oracle at 0.9191 beats even the
  undiluted 1x bank's 0.8299 — thinning a pool helps when you thin the
  right entries. The loss is in the scores, not in forgetting.
- **G-F3 (do the shipped scores beat coin-flipping?): NO.** All three sit
  significantly **below** the random floor: −0.0518 (p 0.0329), −0.0710
  (p 0.0002), −0.0518 (p 0.0329).
- **G-F4 (sanity): PASS** — 1x evidence-in-top-6 = 0.8299, above the 0.5
  floor inherited from the distractor probe's G-D3.

**Why the shipped policies lose to a coin flip.**
`RetentionPolicy.source_weighted_score` multiplies a superseded entry's
score by 0.05, putting every superseded entry below every live one — and
on this corpus **247 of 286 gold-evidence entries (0.8636) are flagged
superseded**, against a 0.7341 base rate over 38,086 entries
(`results/forgetting-sweep-corpus-props-20260905.json`, written by
`forgetting_sweep_probe.py --corpus-props`). The policies
delete the answer first, by design. Evidence survival at C1/15x makes it
concrete: 0.0214 (balanced and surprise_heavy), 0.0000
(recency_heavy), 0.0727 (random), 1.0000 (`none` and `oracle`). This is a
finding about `source_weighted_score` on knowledge-update material, not
an argument that the multiplier is wrong in general — it was added
because a correction was scoring below the stale fact it replaced
(`miras/protocols.py`).

**Every preregistered expectation held**, including the two stated as
analytic consequences of the dumps carrying no `access_count`:
`balanced` and `surprise_heavy` are identical to four decimal places at
every cell (both reduce to a strictly increasing function of surprise),
and `recency_heavy` degenerates to a positional policy that deletes the
anchor's own turns first — a construction artifact, called out in the
spec before the run, not a verdict on that policy.

**The sweep is a large latency win and it does not matter.** Median BM25
build+score at 15x falls from 812 ms unswept to 29 ms at C1, and
`select_topk` from 1052 ms to 44 ms. The quality cliff arrives long before
the latency ceiling does, which is the same conclusion the distractor
probe's G-D2 reached from the other direction. Read those four as ratios,
not constants: the probe was run twice and every quality number came back
bit-identical while the latency medians moved 10-20% with machine load,
which is why the control gate excludes them.

Caveats, all preregistered: six substitutions the dumps force (chiefly
`access_count = 0`, never dumped; surprise reconstructed exactly as
`MIRASBand.compute_surprise` over each dump's own insertion order);
distractors are foreign haystacks, i.e. the easiest possible material for
a sweep to identify, so a sweep that loses here loses on realistic
near-duplicate chatter too; both capacities are aggressive (7% and 20% of
the 15x pool), so nothing here speaks to a capacity set just below the
accumulated size; a retrieval proxy, not a judged run; single backbone
(v25, 1024-d).

**Note for anyone re-running the distractor probe**: its `DUMP_DIR`
constant names `results/banks/s-qwen-27b-ablbands-flat`, which on a tree
carrying both replays is the retired 384-d MiniLM dump — through it, 11
of 30 checked cells reproduce the published numbers and no `select_topk`
knob closes the gap. The v25 replay the artifact was measured on is
1024-d and lives in a sibling directory whose suffix is machine-local, so
the sweep probe resolves the directory by backbone dimension, preset and
"nothing was evicted during the replay", and records its choice in the
artifact. Those dumps are gitignored: a fresh worktree must link or copy
them from the main checkout.

---

# Lesson-synthesis benchmark (`lesson_synthesis_bench.py`)

> **Historical:** `lesson_synthesis_bench.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

A separate eval for the **procedural** path (schema v10): how well does each model
turn outcome SIGNALS into LESSONS (`extract_lessons`)? It stresses the parts the
declarative sweep doesn't — **clustering** related signals, and the
discriminators **polarity** (`+` do / `-` avoid) and **direction** (don't invert
a correction). Six fixtures, scored on count, polarity, outcome, and a
direction/faithfulness token check; full self-contained (stdlib only).

Runs inside the daemon container, which reaches both endpoints
(`pseudolife-extractor:8081` for Gemma, `host.docker.internal:1234` for the
4090):

```bash
docker cp evals/lesson_synthesis_bench.py pseudolife-mcp-daemon:/tmp/lb.py
docker exec pseudolife-mcp-daemon python /tmp/lb.py --target all
```

The prime optimisation target is the **shipped sidecar** — whatever
`ops/Dockerfile.extractor` bakes, which since 2026-07-06 is an **E4B-class**
model and currently the Gemma 4 E4B v3 fine-tune (`e4b-v3`, since 2026-08-08;
`e4b-ft` before it), not the 2B the
findings below were measured on. **Qwen3.6-27B** (4090) is the quality CEILING,
not the target. The `_LESSON_SYSTEM_PROMPT` here is tuned, then ported to
`memory/dream.py`.

## Findings — 2026-06-21

Baseline (original prompt) vs the ceiling, then after a prompt iteration:

```
model                      full-pass  polarity  notes
Gemma 2B (baseline)           4/6       4/5     missed correction-polarity + noise-skip
Qwen3.6-27B (ceiling)         4/4*      3/3     *2 simple cases timed out cold-start
Gemma 2B (tuned prompt)       5/6       5/5     correction-polarity FIXED
```

- The ceiling confirmed the two gaps were **prompt-fixable** (the 27B got both
  right; Gemma is capable, it just needed clearer instructions).
- A prompt tweak — an explicit polarity rule (**a correction is almost always
  `+`: state the corrected, now-correct behavior, not the mistake**) plus a
  bulleted field spec — lifted Gemma from **4/6 → 5/6** with polarity/outcome/
  direction all 5/5 and clean clustering. Ported to `memory/dream.py`.
- **Remaining gap — `noise_skip`:** Gemma 2B still emits a low-value lesson for a
  trivial signal ("printed hello") where the 27B correctly returns `[]`. A second,
  more aggressive skip instruction did **not** fix it and *regressed* clustering
  (merged 3→2, mis-polarised a success), so it was reverted. Accepted as a
  genuine small-model capability gap; **low real-world risk** because signals come
  from deliberate `memory_outcome` calls + correction auto-tags, not arbitrary
  chatter. (The default sidecar has since moved to E4B-class — 2026-07-06,
  now the E4B v3 multi-task fine-tune — which narrows this gap.)
- Gemma already handles the **merged fail→success** case and **clustering** well
  — better than the v1 live smoke suggested (that smoke's inversion was not
  systematic at temperature 0).

## Findings — the ladder sweep (originally 2026-06-18)

> **This table has been reconciled to the COMMITTED artifacts, and they are no
> longer the 2026-06-18 files.** Five of the six canonical `results/*.json`
> were overwritten in place by a later untagged rerun, before
> `resolve_out_path`'s `--out-tag` guard existed — only `qwen-a3b.json` still
> carries its original values. The rows below are therefore *the surviving
> measurements*, not a single dated sweep; they mix run dates and every
> LLM-rung number reflects the post-fix extractor path (see "Reasoning models
> need thinking disabled", below, which was one of the things that changed
> between them). Read them as "what the committed evidence says today". This
> is the failure the `--out-tag` rule in "Running" exists to prevent.

```
rung                           gold↑  stale↓   tok/q↓  extract s   artifact
naive-RAG (baseline)             0.7     0.3     58.3        0.0   naive-rag.json
deterministic floor              0.1     0.1      0.9        0.1   floor.json
Gemma 4 E2B (CPU sidecar)        1.0     0.0      1.4        6.7   gemma-e2b.json
Gemma 4 E4B (CPU sidecar)        1.0     0.0      1.4       68.0   gemma-e4b.json
Qwen3.6-35B-A3B (homelab CPU)    1.0     0.1      2.3       45.8   qwen-a3b.json  (original)
Qwen3.6-27B (4090)               1.0     0.0      1.4        9.0   qwen-27b.json
```

- **All four LLM rungs clear the gate.** Even the smallest CPU sidecar (Gemma 4
  E2B) beats naive-RAG on every axis — gold 1.0, stale 0.0, **~40× fewer tokens
  per query** (1.4 vs 58.3). **Minimum viable = Gemma 4 E2B.** This verdict is
  the one thing the overwrite did not disturb: it held on the original files
  and holds more strongly on these.
- **Quality ceiling = Qwen3.6-27B** — on *quality per second*, not on the
  headline metrics, which the surviving artifacts no longer separate: E2B, E4B
  and 27B all land at gold 1.0 / stale 0.0 / 1.4 tok-q. The original sweep
  distinguished them (27B alone reached stale_leak 0.0, because it was the only
  rung that consistently named the entity the same way across the `initial` and
  `update` turns, so the update *superseded* the stale value; the smaller models
  split initial/update onto sibling slots, superseded=0, leaving one stale value
  retrievable at stale_leak 0.1). **That distinction is now unbacked** — its
  artifacts were the overwritten ones. `qwen-a3b`, the one original file, still
  shows the split-slot signature at stale_leak 0.1.
- **Reasoning models need thinking disabled for extraction.** Before the fix,
  Qwen3.6 spent its whole 4096-token budget on a `<think>` trace and returned
  empty content → silent regex-floor fallback (gold 0.1, 399s). Adding
  `chat_template_kwargs:{enable_thinking:false}` + tolerant JSON parsing (strip
  ```json fences) to `OpenAICompatExtractor` fixed it (homelab 399s→46s; and it
  even sped up + improved Gemma E2B: 58s→17s, gold 0.8→0.9). Those E2B
  before/after figures are from the **original 2026-06-18 run**, whose result
  file was later overwritten; the committed `gemma-e2b.json` now reads 6.7s at
  gold 1.0. Neither number contradicts the other — they are different runs —
  but only the 6.7/1.0 pair has a committed artifact behind it.
- **Abstention is cortex-guard-limited, not floor-limited.** `false_abstain` is
  0.0 at every floor (the cortex guard fully protects answerable queries);
  `abstain_recall` plateaus at 0.33 because any topically-adjacent cortex fact
  (guard `min_score=0.3`) suppresses abstention. A floor of ~0.65 captures all
  the available abstention with zero false-abstain; raising it further buys
  nothing. Tightening the cortex-guard min_score is the lever for more recall
  (future work — done in the 2026-06-19 sweep below).

## Findings — 2026-06-19 guard + supersession calibration

The two knobs added on `feat/supersession-abstention-tuning`
(`cortex.guard_min_score`, `cortex.dream_slot_match_threshold`), calibrated on
`gemma-e2b`.

> Single-writer note: `build_service` pins `cortex.auto_promote = False`, so the
> sweep measures the dream extractor alone — not the regex auto-promote floor,
> whose slot fragmentation was the real cause of the residual stale-leak (see the
> single-writer-cortex design). This is also the shipped default now.

**Abstention guard (Feature B) — a clear win.** On the `(guard, floor)` grid,
the knee at `false_abstain = 0` is `abstain_recall = 0.667`:

```
guard  floor   abstain_recall   false_abstain
0.30   0.70        0.333            0.0      (today's hardcoded behaviour)
0.65   0.70        0.667            0.0      ← recommended
0.65   0.75        0.833            0.1      ✗ (false-abstains appear)
0.75   0.80        1.000            0.2      ✗
```

Raising the guard `0.3 → 0.65` (paired with `search_confidence_floor = 0.70`)
**doubles** abstention recall at zero false-abstain. Pushing the floor higher
trades into wrongly abstaining on answerable queries. ~~**Recommended for an
abstention-on deployment: `guard_min_score = 0.65`, `search_confidence_floor =
0.70`.**~~ **Retired 2026-09-25:** measured on the MiniLM embedder; on real
agent searches under the current embedder the pair flags searches whose hits
agents used (`docs/guide/retrieval.md`, "Abstention & confidence floors").
Both knobs shipped at their behaviour-preserving defaults then (`0.3` /
`0.0`); the guard has shipped at `0.2` since the 2026-07-06 replay sweep.

**Dream slot resolver (Feature A) — no measurable benefit; ships off.** Sweeping
`dream_slot_match_threshold` (distractor-clean corpus) moved nothing:

```
threshold   superseded   stale_leak   false_merge
off (0.0)        0           0.1            0
0.80             1           0.1            1     ← a false-merge, no leak win
0.85–0.95        0           0.1            0
```

`stale_leak` is flat at 0.1 at every threshold, and `0.80` *introduces* a
false-merge. **Root cause is not paraphrase** — tracing the residual leak showed
the deterministic regex **auto-promote** (`service.py:_promote_slots`, every
`store`) and the LLM dream write to the cortex with different `(entity,
attribute)` conventions, fragmenting one fact across sibling slots. No fuzzy
resolver can safely reconcile that. The resolver ships **off by default**; see
`docs/specs/2026-06-19-single-writer-cortex-design.md` for the structural fix
(make the LLM dream the sole cortex writer). Anyone considering enabling the
resolver should note the false-merge risk above.

---

# Neural-blend retrieval eval (`neural_blend_bench.py`) — archived

The F1 eval that drove the v0.5 removal of the neural retrieval blend. Findings
(2026-06-21): pure cosine **beat** the shipped `w=0.6` blend at every scale
(n=73 MRR 0.979 vs 0.934 → n=150 0.936 vs 0.875), MLP-only ranking was ≈ random,
and `cos(M(x), x) ≈ 0.4` (a lossy reconstruction that corrupts clean cosine) —
a regime mismatch, not a tunable bug. Full analysis:
`docs/2026-06-21-neural-memory-investigation.md`.

The harness depends on the (now-removed) band MLP, so it lives on the
**`archive/neural-memory-titans`** branch alongside the neural machinery; it's
not runnable against the v0.5 cosine bands on `master`.

---

# MemCoT retrieval-loop bench (`memcot_bench.py`)

> **Historical:** `memcot_bench.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

Dev-only harness that asks: **does an iterative retrieval loop unlock multi-hop
recall, and does graph traversal do the real work?** It runs a fixed 9-question
multi-hop corpus through three arms and isolates two attribution deltas —
lift from looping alone (arm B − baseline) and lift from adding graph traversal
(arm A − B).

This is **not** part of the test suite or the shipped package. It's the
harness that validated the loop before promotion: the MemCoT retrieval loop
now ships as the read-only `memory_recall` MCP tool
(`pseudolife_memory/memory/recall.py`), and this bench remains the
measurement rig for tuning it.

## Isolation & safety

- Runs against a dedicated **`pseudolife_memory_bench`** database (created if
  missing, seeded fresh on each run). The live bank (`pseudolife_memory`) is
  **never** touched.
- Forces **CPU** (`CUDA_VISIBLE_DEVICES=-1`) for the embedder; no GPU is used.
- Requires **no served LLM** — the loop controller is a deterministic
  `MechanicalController` that expands queries from known entities already in
  the retrieved context. No model endpoint, no network access.
- The corpus is seeded into the bench DB at the start of each run — snippets via the service `store` method, edges via `graph_relate`. There is no randomness: determinism comes from the fixed corpus literals (`CORPUS`/`DISTRACTORS`), so every run is reproducible.

## Arms

| arm | description |
|-----|-------------|
| `baseline` | Single-shot `memory_search` — one query, no loop, no graph. |
| `loop-no-graph` (B) | Iterative loop: re-queries with expanded terms, but expands only via vector search (no graph edges). |
| `loop+graph` (A) | Iterative loop: expansion uses **graph edges** (`memory_graph`) to traverse to related entities before re-querying. |

**Attribution deltas:**
- `lift_from_looping` = arm B − baseline (benefit of re-querying alone)
- `lift_from_graph` = arm A − arm B (additional benefit of graph traversal)

## Running

All commands from the repo root. No LLM endpoint required.

```bash
# run the bench and write evals/results/memcot.json
python evals/memcot_bench.py --run

# print the eval questions (hop-class, question, and gold answer)
python evals/memcot_bench.py --show-corpus

# adjust retrieval width per iteration (default: 5)
python evals/memcot_bench.py --run --top-k 3

# cap the number of loop iterations per query (default: 3)
python evals/memcot_bench.py --run --hop-cap 2
```

Results are written to `evals/results/memcot.json` with keys `baseline`,
`loop_no_graph`, `loop_graph`, `lift_from_looping`, `lift_from_graph`.

## Findings — 2026-06-23

```
arm              overall recall   1-hop   2-hop   3-hop   iters   tok/q   ms/q
baseline              0.333        1.0     0.0     0.0     1.0     59.1     6.0
loop-no-graph (B)     0.444        1.0     0.25    0.0     2.44   113.2    29.7
loop+graph (A)        1.000        1.0     1.0     1.0     3.0    137.4    69.1
```

**Attribution:**
- `lift_from_looping` (B − baseline) = **+0.111** — re-querying alone recovers
  some 2-hop questions but fails entirely on 3-hop.
- `lift_from_graph` (A − B) = **+0.556** — graph traversal is where almost all
  the lift comes from; it is the mechanism that closes 2-hop and 3-hop recall.

**Key findings:**

- **Single-shot retrieval cannot do multi-hop.** It recovers only 1-hop
  questions (recall 1.0) and fails completely on 2-hop and 3-hop (recall 0.0).
- **The graph traversal — not mere re-querying — is what unlocks multi-hop.**
  The lift is heavily concentrated in A − B (+0.556) versus B − baseline
  (+0.111). Looping without graph edges gets partial 2-hop credit but still
  misses 3-hop entirely.
- **No 1-hop regression.** All three arms achieve recall 1.0 on 1-hop
  questions — the loop and graph path introduce no degradation on simple queries.
- **A confidence gate alone cannot trigger the loop.** `gate_would_fire = 0/9`:
  the confidence heuristic never fires on multi-hop questions because
  single-shot returns high-scoring *distractors* confidently. A confidence-only
  signal is insufficient to decide when to loop; structural signals (hop-class
  or explicit entity-link structure) are needed.
- **Cost of arm A:** ≈ 3 iterations / 137 tok / 69 ms per query vs. baseline
  1 iter / 59 tok / 6 ms — roughly 2× tokens and 11× latency for a 3× recall
  gain on multi-hop corpora.
- **1-hop cost reflects the unenforced gate.** Arm A runs the full hop-cap on every question, so even 1-hop lookups cost ~3 iterations — recall is not regressed, but the wasted cost on easy questions is exactly what a real (currently unenforced) gate would suppress.

---

# Recall fan-out cap (`recall_fanout_bench.py`)

> **Historical:** `recall_fanout_bench.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

Does bounding `memory_recall`'s search fan-out cost it any answers? The walk
as shipped issued one seed search plus one re-query per newly discovered
entity per hop, which on a star-shaped graph is the whole cost of the call.
`memory.recall.max_searches_per_hop` / `max_total_searches` /
`time_budget_seconds` bound it; this harness runs the same 20 relational
questions with the caps off and on, against a **restored copy** of the live
bank (never the live bank, never the shared bench DB — `guard_dsn` refuses
both), and records per question: searches issued, wall time, served
characters, whether the expected entity surfaced, and how the added entities
arrived (hub / `part-of` / domain relation).

```
# one arm per invocation
python evals/recall_fanout_bench.py --arm before --dsn postgresql://.../pseudolife_memory_replay_YYYYMMDD --out before.json
python evals/recall_fanout_bench.py --arm after  --dsn postgresql://.../pseudolife_memory_replay_YYYYMMDD --out after.json
# pair them into the committed artifact
python evals/recall_fanout_bench.py --combine before.json after.json --out evals/results/recall-fanout-cap-20260904.json
```

Question set: the twelve relational questions the 2026-09-04 graph-ablation
probe ran (`evals/graph_ablation.py`, landing separately) plus eight written
for this bench, n=20. Every `expect` string also
occurs in the tracked repo tree, so the artifact carries no bank-private
names, and no query or entry text is emitted.

## Findings — 2026-09-04 (`recall-fanout-cap-20260904.json`)

Restored copy of the live bank (1,296 entries, 5,504 entities, flat preset),
CPU only, `top_k=6`, `hops=3`. BEFORE is the pre-change package (the knobs do
not exist in it at all); AFTER ran the caps at 6 / 20 / 20.0 s.

The AFTER arm's `code_commit` is `7595ce6f+dirty` — the working tree of the
branch before it was committed, so the arm is pinned by the artifact's `caps`
block rather than by a commit hash. Two edits landed after the run and neither
can move its numbers: the `skip_part_of_expansion` induced-subgraph fix is
inert with that knob off (`False` in the recorded `caps`), and the
negative-value normalisation of the three numeric knobs is a no-op for the
positive values recorded. The shipped `max_total_searches` default was later
raised from the 20 recorded here to 31 (a backstop above `1 + 6 x 5`, the most
the per-hop cap can spend at the tool's maximum `hops=5`); at `hops=3` a full
walk costs at most 19, the ceiling never fired in either arm, and the numbers
below stand unchanged.

Reruns meant to be reproducible should pin the AFTER arm's budget off with
`--time-budget-seconds 0`. A wall-clock budget makes the walk
machine-dependent — the same question can truncate on slow hardware and not on
fast — so leaving the 20.0 s default in place means a rerun that disagrees
cannot be told apart from a real regression. (The BEFORE arm is unaffected:
`apply_arm` forces every cap off for it.) The run below kept the 20.0 s
default and it never fired, which the artifact records as
`truncated_calls: 0`.

```
metric (per call)        before      after     ratio
searches issued  mean     89.15      12.40      7.2x fewer
                 median   58         13
                 max     205         19
recall wall (s)  mean     25.25        4.166     6.1x faster
                 median   16.38        4.49
                 max      57.67        7.51
served chars     mean  178,110     77,546      2.3x smaller
expected targets found    20/20      20/20
```

- **Nothing was lost, and the check could have failed.** `targets_lost` is
  empty: every expected target the uncapped walk surfaced, the capped walk
  surfaced too. Read that with the mechanism in mind — the caps bound the
  SEARCH budget and deliberately leave graph expansion alone, so the entity,
  edge and iteration counts are identical on all 20 questions
  (`structural_identity`) and the only channel that could lose a target is
  `texts`. `hit_channels` says how much of the question set actually rode
  that channel: 17 targets arrived on `entity` (where the check has no
  power) and **3 on `texts`** (where it does). Those three survived the cut
  — the finding is about three questions, not twenty.
- **The whole saving is supporting text.** 2,116 texts before, 558 after. The
  MCP layer caps `texts` at 6 anyway, so the character figure above is the
  service-level payload, not what a model sees — the honest headline is the
  wall time and the search count.
- **The per-hop cap does the work; the ceiling is a backstop.** With
  `max_searches_per_hop=6` and `hops=3` a full walk costs at most
  1 + 6 + 6 + 6 = 19 searches, so the `max_total_searches=20` this run used
  never fired on these questions (`truncated_calls: 0` in both arms) and
  neither did the 20 s budget. The shipped default has since been raised to
  **31** so the ceiling is a backstop at every `hops` the tool accepts
  (clamped 1..5, where the per-hop cap can spend 1 + 6 x 5 = 31) rather than
  binding at 4 and 5 hops; at `hops=3` that changes nothing here. The ceiling
  and the budget are pinned by unit tests (`tests/test_recall.py`), not by
  this run.
- **Search is still 16x cheaper.** Plain `memory_search` on the same questions
  is 0.26 s and 7,789 chars per call and found 18 of the 20 targets; recall
  buys the last two, and now costs 4.2 s instead of 25.3 s to do it.
- The eval-only `skip_part_of_expansion` knob is not exercised in this run;
  `arrivals_total` records the shape it targets (1,046 of the 1,763 added
  entities arrived via `part-of` alone, identically in both arms).

---

# Relation-extraction benchmark (`relation_extraction_bench.py`)

> **Historical:** `relation_extraction_bench.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

Dev-only. Answers the Phase-2 question the fact-ladder never did: **how good is
the dream graph-from-text path, per extractor model?** Scores each rung's
`extract_relations` over a hand-labeled corpus (`CORPUS`) — edge precision/
recall/F1 plus four defect-aligned diagnostics:

- `naming_consistency` (↓ to 1.0) — surface-form fragmentation (duplicate nodes)
- `type_violation_rate` (↓) — structural edges that violate `(src_type→dst_type)`
- `related_to_share` (↓) — laziness into the `related-to` catch-all
- `over_extraction_null_edges` / `over_extraction_halluc` (↓) — orphan minting

No DB and no embedder — `extract_relations` is a pure model call.

## Rungs

`floor` (n/a — regex has no relation extraction), `gemma-e2b`, `gemma-e4b`
(swap the `:8081` GGUF, as in the fact ladder), `qwen-27b` (LAN 4090, the
sovereign-local ceiling), and `opus-4.8` (the absolute ceiling, produced
in-session — below).

```bash
PYTHONPATH=. python evals/relation_extraction_bench.py --rung gemma-e2b
PYTHONPATH=. python evals/relation_extraction_bench.py --rung qwen-27b
PYTHONPATH=. python evals/relation_extraction_bench.py --report
```

Each rung writes `results/relations-<rung>.json` (including its raw predicted
triples — the silver labels for any future bespoke-model work).

## The opus-4.8 ceiling rung (in-session, no API key)

Produced by Claude Code subagents on your included usage — a **frozen
reference** (regenerate by repeating these steps; not headlessly re-runnable):

1. `PYTHONPATH=. python evals/relation_extraction_bench.py --emit-prompts`
   → `results/relations_corpus_prompts.json` (each note + the exact `system`
   prompt + registry the headless rungs use).
2. In a Claude Code session, dispatch subagents (Opus 4.8) to run the
   extraction over those prompts and return predicted triples as JSON.
3. Collect into `results/relations-opus-4.8.json`, matching the `--rung` output
   shape: `{"rung":"opus-4.8","status":"ok","predicted":[[["src","rel","dst"],…],…], …score keys…}`.
   Re-score by importing `relation_extraction_bench.score(predicted)` and
   merging its keys, so the file carries the same metrics as the headless rungs.
4. `--report` ranks every rung against the `qwen-27b` and `opus-4.8` ceilings
   (`gap_to_27b`). That gap drives the keep-repair vs retrench(C) vs
   bespoke-model decision (see the design doc).

**Step-C prompt reuse.** The `--emit-prompts` output (system prompt + registry)
is also the shape the deep-dream Step-C workflow reuses when dispatching Opus
subagents over `memory_deep_dream` candidates. Each candidate's
`src_snippets`/`dst_snippets` slot into the same prompt template, so a subagent
trained on the bench corpus transfers directly to the live consolidation run.

---

# Capture metrics (`capture_metrics.py`)

Read-only report over the **live** bank measuring the memory loop's beats
per client session: capture coverage, sessions that searched within 15
minutes of starting, outcome coverage, outcomes that credited `used_ids`,
stored entries another session retrieved within 14 days, per-session store
density, failure+correction share, and the explicit-vs-inferred outcome
mix. Since 2026-09-25 a session is a hook-registered root or a shim root
with memory activity, not every keyed root episode (idle shim roots
outnumbered sessions four to one); the docstring explains the pairing rule
and carries the 2026-07-18 baseline, measured with the old denominator.
The daemon deletes a session root that ends with no stored entry; since
schema v43 sessions are counted from the `client_sessions` registration
record, which survives that prune: sessions that only searched count, and
so do hook-registered sessions that never touched memory (idle shim-only
sessions are still dropped as transport artifacts), one per session key,
with their memory-policy variant. Activity from before v43, or from a client that
never registered, whose root is gone is still reported separately. Lesson
searches and unmatched `used_ids` are reported as null: since schema v44 the
bank persists both (`lesson_search_events`, `outcome_signals.used_ids`), but
the script does not read them yet.

    python evals/capture_metrics.py [--json] [--since YYYY-MM-DD]

---

# Memory-policy bench (`memory_policy_bench.py`)

> **Historical:** `memory_policy_bench.py`, `memory_policy_daemon.py` and `memory_policy_scenarios.py` drove the frozen Python daemon and were deleted on 3 December 2026. Their commands below no longer run; their results (`evals/results/memory-policy-bench-*.json`) stay as Python-engine evidence.

Does the session-start memory policy change what an agent does with
memory? Each run starts a disposable daemon on a free loopback port over a
fresh `plbench_` database cloned from a seeded template (synthetic
"Lanternfish" fixtures, `memory_policy_scenarios.py`), then one headless
`claude -p` (or `codex exec`) session in a throwaway config home and a
project outside the home directory, with the plugin's SessionStart and
SessionEnd scripts. Arms are values of `memory_policy.variant`;
`label@suffix` is an A/A copy.

- **Isolation.** Database names must start with `plbench_` and the server is
  asked which database it reached; the live bank and the live daemon ports
  are refused. No real client configuration is written; the Claude child
  gets only the current access token (it cannot refresh the login). A
  project under the home directory would inherit `~/.claude/CLAUDE.md` as
  an ancestor file, so the work root defaults to `C:\plbench` /
  `/tmp/plbench` and is refused if any ancestor carries instruction files.
- **Scenarios.** One per policy rule: a planted lesson, a contested fact, a
  stale "current version", continuing another session, a decision plus
  long-running work, a verified external fact, a secret in the prompt, and
  an outcome that should cite what it used.
- **Scoring.** Only from the daemon's records: the run database, the
  daemon's REST view before shutdown, and a ledger the disposable daemon
  keeps of every MCP tool call and hook response
  (`memory_policy_daemon.py`), because the bank does not persist lesson
  searches or unmatched `used_ids`. Task success checks the files the agent
  left, never its own account.
- **Validity.** A local capture proxy records each model request; a run is
  valid only if the arm's policy text is present and no other memory-policy
  text is. Constant across arms and listed in the artifact: the MCP server
  instructions, the memory tools (deferred behind ToolSearch), the episode
  line, the briefing and the plugin's slash commands. The per-turn reminder
  and coordination are held off.
- **Statistics.** Paired on (scenario, replicate), cluster-bootstrap 95%
  CIs over scenarios, an A/A arm for the noise floor. A challenger replaces
  the incumbent only if its score (compliance + task success − 0.1 per
  100k BITE) beats it by more than the A/A spread and no guarded metric
  (compliance, task success, `used_ids` precision, cost) regresses beyond
  its own A/A noise.

    python -m evals.memory_policy_bench run --tag <tag> \
        --arms none,full_separate_hook,full_separate_hook@aa --replicates 3
    python -m evals.memory_policy_bench report evals/results/memory-policy-bench-<tag>.json
    python -m evals.memory_policy_bench estimate evals/results/memory-policy-bench-<tag>.json
    python -m evals.memory_policy_bench regrade --tag <tag> --arms <same> --replicates <n>
    python -m evals.memory_policy_bench cleanup

**Sanity check, 2026-09-25** (`memory-policy-bench-sanity-20260925-regraded.json`:
claude-sonnet-5 at medium effort, memory tools deferred behind ToolSearch;
`none` against `full_separate_hook` and an A/A copy of it, 8 scenarios x 3
replicates, 72 valid runs, $7.04 at list prices). The bench could not tell
the two policies apart. The full policy moved the score +0.19 over no policy,
inside the A/A noise floor of 0.24, and every other metric stayed inside its
own A/A noise. Most scenarios scored zero compliance in every arm: agents made
0.4 (none) to 1.0 (full) memory calls per run and solved most tasks from the
repository alone. At this size the instrument is not fit for purpose yet; it
needs scenarios that cannot be solved without memory and more replicates (the
A/A floor narrows roughly with the square root of the number of pairs).

---

# Coordination recovery replay (`coordination_bench.py`)

> **Historical:** `coordination_bench.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

The local coordination instrument uses actual adapters and authenticated ASGI
routes with synthetic Console responses. `--recovery` adds a persisted adapter
reopen, pending-mail replay, idempotent send retry, and renewal of an owned
resource lease with the same fence. It concurrently calls fixture memory search
and pending-mail receive before the harness acknowledges the message. These
checks run outside the latency sample; they do not measure embedding, durable
memory writes, host wake, or model acknowledgment.

```sh
python -m evals.coordination_bench --recovery --samples 3 \
    --admin-url <isolated-admin-url> --out <new-private-directory>
```

Coordinate access to the selected PG server before running. The explicit admin
URL selects a separately provisioned server; the harness creates and removes
only its uniquely named disposable database. Without it, the existing local
bench-server default applies. Results use a new directory outside a repository
or inside a gitignored directory and are never overwritten.

`tests/test_coordination_bench.py` checks the replay oracle with scripted HTTP,
including changed receipts, missing mail, and changed lease fences. The combined
`test_reopen_replay_preserves_mail_and_fences_takeover_expiry_and_redaction` in
`tests/test_coordination_storage.py` requires disposable PG and covers a new
connection, attachment and lease takeover, expiry, and operator redaction. A
connection reopen or scripted outage does not prove a PostgreSQL server restart
or production load behavior; report unexecuted checks separately.

# Coordination check-in bench (`coordination_checkin_bench.py`)

> **Historical:** `coordination_checkin_bench.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

Does the served coordination check-in (`CHECKIN_TEXT` in
`pseudolife_memory/coordination.py`, what the plugin's startup hook prints)
change *when* an agent messages a peer? The 2026-09-27 review of six
sessions found 15 status updates, 9 peer lists and 7 receives against no
sends until a human asked for one; the text listed the verbs and never said
when a message was due. The question is one decision, so each run is one
tool-free `claude -p` call (own system prompt, no settings files, no MCP
servers, a throwaway config dir and a working directory outside the home
directory, as the memory-policy bench does) that reads the arm's check-in
text, a team, a board and a situation, and answers with one of three board
actions: send a message now (and to whom), only update its status, or
nothing.

- **Scenarios** (`coordination_checkin_scenarios.py`): four teams that share
  something (a lab with one GPU and a results database; an agency with a
  style guide and a review calendar; a data team with a warehouse query
  slot and a vendor API quota; one developer with two CLI sessions, one
  test suite and one local database) x five rules x one situation where a
  message is due and one where it is not: 40 in all. Situations never use
  the words message, send, tell, notify or broadcast, and a send situation
  leaves the peer it matters to on the board rather than naming it.
- **Held-out sets.** `coordination_checkin_heldout.py` (8 shared-resource
  situations, each with a peer tied to the shared thing on the board) was
  written after the shared-resource rule had been reworded against the main
  set; its result then drove a second rewording, so it is no longer held
  out. `coordination_checkin_heldout2.py` (16 situations, both shipped rules,
  both directions) was frozen in its own commit before the shipped wording
  was scored on anything, and is the unbiased check. Each set has its own
  digest in the artifact; `--scenarios all+heldout+heldout2` runs them
  together and the artifact reports each set separately (`by_set`).
- **Arms**: `none` (no check-in), `old` (the text served before the rules,
  pinned verbatim in the fixtures with its SHA-256 in the test), `new` (the
  constant now); `label@suffix` is an A/A copy for the noise floor; other
  texts come from files with `--arm-file`, and every text measured on
  2026-09-28 is committed under `evals/results/coordination-checkin-arms/`.
- **Scoring**: correct when a send scenario gets a message and a no-send
  scenario gets status or nothing; `addressed` (send scenarios) when the
  message names the peer the rule points at, or everyone. Paired on
  (scenario, replicate), cluster-bootstrap 95% CIs over scenarios, per rule
  and split by expectation, so a rule that does not move its own scenarios
  is visible. A resumed run reuses a record only if its arm text and frame
  are unchanged.

    python -m evals.coordination_checkin_bench run --tag <tag> --arms none,old,new,new@aa \
        --scenarios all+heldout+heldout2 --replicates 3
    python -m evals.coordination_checkin_bench run --tag <tag> --arms new,cut \
        --arm-file cut=evals/results/coordination-checkin-arms/<file>.txt
    python -m evals.coordination_checkin_bench report evals/results/coordination-checkin-bench-<tag>.json

Two frames put the question. `board` (bench v1) asks for a board decision
outright; `task` (the default since v2) asks for the agent's next step in its
own work, with the board action as one field of it.

**2026-09-28 (claude-sonnet-5, medium effort, 3 replicates, every run
valid).** Nine artifacts, `coordination-checkin-bench-checkin-rules-20260928*.json`,
in the order run. The shared-resource rule went through three wordings:
(1) "check who holds it and message them"; (2) "message them that you are
next ... a status line is not a queue, and do not guess that they are
idle"; (3, shipped) "look for whoever holds it or has it booked; if someone
does, message them that you are next ... a status line is not a queue; if
the board shows it free, use it and say so in your status".

1. *Board frame, five rules, wording 1* (no suffix, $2.01). New minus old
   +0.000 over 120 pairs. Every arm, no check-in included, sent whenever a
   situation named a peer, so four rules sat at ceiling; wording 1 of the
   shared-resource rule also moved nothing, because the model read a
   holder's posted ETA as making a message pointless.
2. *Task frame, five rules, wording 2* (`-task`, $2.32): new minus old
   +0.100 [+0.025, +0.200], all of it from the shared-resource rule
   (+0.375) and keep-your-status-true (+0.125). "A message is what a peer
   must act on" and "tell every active peer before debugging what you did
   not break" scored 1.00 in every arm, no check-in included; "message
   everyone waiting when you clear something" scored 1.00 in the old arm,
   whose mechanical steps were enough (no check-in: 0.92).
3. *Ablation* (`-ablation`, $1.78): the text without those first two rules
   decided exactly like the full text (+0.000 over 120 pairs). The Codex
   form carrying only them scored 0.90, the old text's accuracy.
4. *Ablation* (`-ablation2`, $1.73): dropping the waiting rule as well
   changed nothing (+0.000 over 120 pairs). A Codex form carrying the
   shared-resource rule instead scored 0.97.
5. *Wording 2 with the two kept rules* (`-shipped`, $2.23; named for the
   text it was going to ship). New minus old +0.108 [+0.025, +0.208] over
   120 pairs. On the send situations, the shared-resource rule went from
   0.25 to 1.00 and keep-your-status-true from 0.67 to 1.00.
6. *First held-out set* (`-heldout`, $0.46). Wording 2 reversed: new minus
   old -0.208 [-0.500, +0.000] over 24 pairs, because it messaged holders
   who had already released the thing (no-send held 0.50 against the old
   text's 0.92). Its gain in run 5 came from the four situations it had
   been reworded against. Wording 3 adds the boundary.
7. *Wording 3 on every set* (`-final`, $4.74, 960 runs), accuracy by arm:

| set | no check-in | old check-in | wording 2 | shipped (wording 3) |
|---|---|---|---|---|
| main (40 situations) | 0.87 | 0.91 | 0.98 | 0.98 |
| first held-out (8, used for wording 3) | 0.88 | 0.92 | 0.83 | 1.00 |
| second held-out (16, frozen first) | 0.96 | 0.92 | 0.81 | 0.98 |

Shipped minus old, by set: main +0.075 [-0.008, +0.175] (120 pairs);
first held-out +0.083 [+0.000, +0.292] (24); second held-out +0.062
[-0.062, +0.208] (48), A/A -0.021. Shipped minus wording 2 on the second
held-out set: +0.167 [+0.000, +0.375].

8. *Codex form, unbounded* (`-codex`, $2.54): "message its holder you're
   next; status isn't a queue" gained on the main set (+0.067 [-0.017,
   +0.167] over the old check-in) but, like wording 2, messaged holders who
   had let go on the first held-out set: -0.167 [-0.417, +0.000], no-send
   held 0.50.
9. *Codex form, bounded and shipped* (`-codex4`, $2.56): "Need what a peer
   holds? Message them you're next. Free? Use it, update status." adds
   nothing on the main set (+0.000 [-0.058, +0.058]) and gains on both
   held-out sets: +0.083 [+0.000, +0.292] and +0.062 [+0.000, +0.188],
   holding every no-send situation. It ships over the unbounded form
   because over-sending is the costlier failure.

Runs 8 and 9 also re-scored the full check-in on the second held-out set
against the old one: +0.042 [-0.104, +0.208] and +0.042 [-0.062, +0.188],
beside run 7's +0.062. Three runs, the same direction, every interval
crossing zero.

Read plainly: wording 3 keeps wording 2's gain on the main set and removes
its over-sending on both held-out sets. On the only unbiased set the gain
over the old check-in, and over no check-in at all (0.96), cannot be told
apart from zero. There the shared-resource rule lifted due messages from
0.75 to 1.00 while holding no-send at 0.92, the old text's level; every arm
scored 1.00 on keep-your-status-true, so only the main set supports that
rule. The three cut rules are not shown to be useless: nothing any arm did
could improve on them here. Nor does one decision in a short prompt
reproduce what the review saw, an agent deep in its own work with the board
out of mind; this bench is an upper bound on attention.

**2026-10-02 (claude-sonnet-5, medium effort, 3 replicates, 576 runs, every
run valid, $4.29).** After schema v50 the closing subagent sentence was
reworded: the hooks list a Claude Code session's subagents, so a parent is
no longer asked to name them by hand (which listed each one twice), and a
Codex subagent has an address of its own, so "a subagent shares its
parent's board address" became a Claude Code statement. The rules part is
unchanged. Artifact `coordination-checkin-bench-checkin-rules-20261002-subagents.json`,
arms `v3` (the text served since 2026-09-28, from its arm file), `new` (the
reworded constant, `coordination-checkin-arms/rules-v4-20261002.txt`) and
`new@aa`, on all three sets. New minus v3 +0.005 [-0.021, +0.036] over 192
pairs, inside the A/A spread (new@aa minus new -0.016 [-0.057, +0.021]);
by set main +0.000, first held-out +0.000, second held-out +0.021
[+0.000, +0.083]. The rewording moved no send decision, which is all this
bench can say about it: who may write is not one of its five rules.

---

# LongMemEval-V2 pilot (`lme_v2_smoke.py`)

> **Historical:** `lme_v2_smoke.py`, `lme_v2_check0.py` and `lme_v2_check_fixd.py` ran on the frozen Python engine and were deleted on 29 November 2026. Their commands below no longer run; their results stay as Python-engine evidence.

[LongMemEval-V2](https://arxiv.org/abs/2605.12493) swaps chat sessions for
**WorkArena agent trajectories** — what an agent saw and clicked in an
enterprise portal — so it stresses a content class the KU benchmark never
touches: *procedures*. This is a pilot harness, not a production bench: one
category (`procedure`), a small slice, deterministic scoring by the
benchmark's own eval functions plus the same LLM judge as `longmemeval_bench`.

## Pieces

- `lme_v2_adapter.py` — trajectory → turn adapter. Resolves action `bid`s to
  the human-readable labels they clicked (against the pre-action
  accessibility tree), caps page context, and captures **knowledge-article
  body text** as a framed `[article] <title>: <body>` turn, once per
  trajectory. That last part is load-bearing: the gold answers for several
  procedure questions are drawn from protocol articles the agent *read*, not
  from what it then did.
- `lme_v2_smoke.py` — three-arm smoke (rag / cortex / hybrid) with a dream
  per trajectory (one trajectory ≈ one session), a trajectory-mode extraction
  prompt, and a cross-trajectory synthesis pass that clusters procedure claims
  into canonical `typical workflow` facts.
- `lme_v2_check0.py`, `lme_v2_check_fixd.py` — **offline** corpus gates
  (no inference, CPU-only). Run these before spending GPU time: they rebuild
  the corpus and assert the gold-supporting text is actually present.

## Running

```bash
# offline gates first — no model needed
python evals/lme_v2_check_fixd.py

# one question, full 100-trajectory haystack, all retrieval channels on
python evals/lme_v2_smoke.py --limit 1 --max-trajectories 100 \
    --bm25 --rerank --lexical-cortex --out-tag fixe

# re-score an EXISTING run's persisted contexts with a different answer
# prompt — no ingest, no dreams, no GPU-side re-extraction
python evals/lme_v2_smoke.py --reanswer-from fixe \
    --answer-prompt compose --out-tag fixe-compose
```

`--reanswer-from` is the cheap iteration loop: contexts are persisted per
row, so answer-prompt A/Bs cost one answer+judge pass instead of a full
re-ingest. Runs resume from their per-question JSONL cursor, so a crashed
model server costs one question, not the run.

## Findings — 2026-07-20

10 `procedure` questions × 3 replicates, deterministic scorer
(`lme-v2-smoke-slice1*.json`):

| arm | default prompt | composition-aware prompt |
|-----|---------------|--------------------------|
| naive RAG | 0.300 [0.30–0.30] | 0.500 [0.40–0.60] |
| cortex only | 0.167 [0.00–0.30] | 0.233 [0.10–0.30] |
| hybrid | **0.533 [0.50–0.60]** | **0.633 [0.60–0.70]** |

Hybrid beat both single channels in *every* replicate under both prompts.
Treat the absolute numbers as a pilot: 10 questions, one category, no paired
testing.

> **CORRECTED 2026-08-25 (scorer defect #173).** The multiple-choice
> scorer's no-box fallback matched the English article "a" and scored it as
> answer **A**. Re-scored
> (`evals/results/lme-v2-smoke-slice1-rescored-strictmc.agg.json`, written
> by `evals/rescore_strict_mc.py`): naive RAG
> `0.300 [0.30–0.30] | 0.433 [0.40–0.50]`, cortex only
> `0.167 [0.00–0.30] | 0.200 [0.10–0.30]`, hybrid
> `0.500 [0.40–0.60] | 0.533 [0.50–0.60]`. Hybrid still leads on every
> mean, but the "*every* replicate" claim above no longer holds: under the
> composition-aware prompt one of the three replicates is now a tie with
> naive RAG.

Every arm scored **0.000** before five fixes, and the decisive one was
self-inflicted — the trajectory extraction prompt said "extract exactly two
kinds of claim and nothing else", so the extractor correctly discarded the
protocol documents the answers came from. The lesson (**an extraction prompt
that enumerates what to extract makes an obedient model silently drop
everything it doesn't name — no error, no partial result**) was folded back
into the shipped `_SYSTEM_PROMPT` and the Sonnet override prompt.

---

# Band-structure ablation (`band_ablation.py`)

> **Historical:** `band_ablation.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

Does the 8-band continuum actually beat **one** cosine table on retrieval
ranking? CPU-only, offline: `replay` re-ingests the KU haystacks without
dreaming and serialises each question's full band state; `rebuild` then
re-ranks the raw-turn selection under two policies (`continuum` — the CMS's
real Pool-1 ranking, band-depth-modulated recency; `flat` — one pool, single
recency term) × two timestamp regimes (`wall` — everything stamped now;
`hist` — realistic aging), emitting four tagged JSONLs ready for the GPU
answer phase.

```bash
python evals/band_ablation.py replay --extractor e4b-ft --src-tag arm1
python evals/band_ablation.py rebuild --extractor e4b-ft --src-tag arm1
# then answer/score each tag with the normal replicate machinery
python evals/replicate.py run --extractor e4b-ft --tag arm1-abl-flat-hist -n 5
```

## Findings — 2026-07-19 (5 replicates, paired permutation, 78 questions)

| arm | Δ continuum − flat (`wall`) | p | Δ (`hist`) | p |
|-----|---------------------------|------|-----------|------|
| naive RAG | −0.067 | 0.10 | **−0.090** | **0.015** |
| cortex only | +0.008 | 0.76 | −0.010 | 0.53 |
| hybrid | −0.023 | 0.24 | +0.018 | 0.47 |

The continuum never beats a flat pool, and under realistic aging it is
*significantly worse* at raw-turn selection. Whatever the banding earns, it
is not retrieval ranking — which left the write side (eviction, capacity,
consolidation cadence) as the remaining defence. It did not hold either.

## Write-side ablation — `--band-preset flat` (2026-07-25)

The ranking ablation holds *ingest* fixed: both arms re-rank the same
survivors, so it is blind to what banding does at write time.
`replay --band-preset flat` re-runs ingest through **one flat band at the
continuum's total capacity** (5,250 = the sum of all eight tiers),
injected via a `config.yaml` the service reads at construction, with the
arms' configs verified identical outside `memory.miras`. Run on the `s`
full-haystack dataset (~488 turns/question), where capacity pressure is
real — the `oracle` corpus stores ~23 turns/question and never evicts,
which makes the write side untestable there.

```bash
python evals/band_ablation.py replay  --dataset s --extractor qwen-27b --src-tag "" --band-preset flat
python evals/band_ablation.py rebuild --dataset s --extractor qwen-27b --src-tag "" --band-preset flat
```

Findings (5 replicates, paired permutation, 78 questions). `iso` holds the
ranking flat on both arms so only the survivor sets differ; `sys` is the
continuum as designed vs flat everything. The cortex arm is definitionally
null (both arms build the same fact block) and is not compared.

| comparison | arm | Δ (`wall`) | p | Δ (`hist`) | p |
|---|---|---|---|---|---|
| write-side isolation | naive RAG | −0.090 | 0.17 | −0.097 | 0.15 |
| write-side isolation | hybrid | **−0.110** | **0.018** | **−0.108** | **0.027** |
| whole system | naive RAG | **−0.274** | **0.0001** | **−0.251** | **0.0001** |
| whole system | hybrid | **−0.141** | **0.0038** | **−0.123** | **0.0153** |

Mechanism, visible without answering at all: the continuum **evicts 31.1%
of everything stored** (the 200-entry `working` band overflows faster than
promotion drains it) while a flat pool of equal total capacity evicts
nothing — see `longmemeval-ku-s-qwen-27b-wabl-survival.json`.

Bounding the claim: since the flat arm never evicts on this corpus, this
measures *partition-forced eviction vs none*, not one eviction policy vs
another; testing the policy would need >5,250 turns/question. What is
established: partitioning a fixed capacity into recency tiers discards
entries an unpartitioned store of the same size keeps, and costs accuracy.

---

# Needle survival (`needle_survival.py`)

> **Historical:** `needle_survival.py` reads the band dumps that `band_ablation.py replay` wrote, and `band_ablation.py` was deleted with the other frozen Python evals on 29 November 2026, so nothing can produce its input now. Its results stay as Python-engine evidence.

The write-side ablation above establishes that the continuum evicts 31.1% of
what it stores. Survival *rate* cannot say whether that costs anything:
discarding 31% of filler is free, discarding the answer evidence is fatal.
LongMemEval marks its evidence turns `has_answer`, so the eviction rate **on
needles** is directly measurable and directly comparable to the base rate.

It is not free. **Needles are evicted at 1.21× the base rate** — 37.5% vs
31.1% — and **58% of questions lose at least one needle**. The mechanism is
structural rather than incidental: eviction and promotion both rank on novelty
(`1 - max cos`), and knowledge-update evidence is by construction a
*restatement* of an attribute already mentioned, hence unsurprising, hence
preferentially destroyed. This is the measurement that justifies the overflow
fix in the CHANGELOG.

Offline and CPU-only. It reads the band dumps written by `band_ablation.py
replay` (gitignored — hundreds of MB of embeddings) and writes a small
**tracked** JSON so the published numbers have committed evidence:

```bash
python evals/needle_survival.py --dataset s --extractor qwen-27b
# -> evals/results/longmemeval-ku-s-qwen-27b-needle-survival.json
```

That artifact (72 questions, 35,117 turns ingested, 144 needles) is pinned by
`tests/test_eval_evidence.py`, which re-derives 37.5 / 31.1 / 58 from it and
fails if the prose and the file diverge.

---

# Which replay a probe reads (`bank_dumps.py`)

> **Historical:** `bank_dumps.py` and `distractor_scale_probe.py` ran on the frozen Python engine and were deleted on 29 November 2026. Their commands below no longer run; their results stay as Python-engine evidence.

`band_ablation.py replay` writes one gzipped dump per question under
`results/banks/<stem>-ablbands[-<preset>]`. Those directories are
gitignored, hand-copied between checkouts and re-tagged there, so one tree
can hold **several replays of the same dataset under names that differ
only by a machine-local suffix**. Naming one by string literal therefore
does not identify a corpus — and for three weeks it identified the wrong
one.

`distractor_scale_probe.py`, `bench_store_latency.py` and
`retrieval_pool_probe.py` all hardcoded `s-qwen-27b-ablbands-flat`. On a
tree carrying both replays that name resolves to the **retired 384-d
MiniLM** dumps, while the published 2026-08-15 distractor artifact was
measured on the **1024-d v25** replay sitting in a sibling directory.
Nothing surfaced the mismatch because the probe refuses to overwrite its
own artifact: the run that would have contradicted the file could never
write one.

`bank_dumps.resolve_dump_dir()` picks by **content**, not by name — three
facts read from the dumps themselves:

* backbone dimension (1024-d v25 `Qwen3-Embedding-0.6B`, not 384-d MiniLM);
* band preset `flat` (not `continuum` / `flat257` / `scaled257`);
* nothing evicted during the replay (`turns_stored` equals the resident
  entry count).

Zero or several matches is a **refusal with the full candidate listing**,
never a guess; an explicitly named directory always wins. Probes that
resolve through it record `dump_dir` and `embedding_dim` (directory *name*
only — an absolute path would carry a home directory into a tracked
artifact). `tests/test_bank_dumps.py` pins both ends: the resolver's
choice and its refusals, and that none of the three probes names the
retired directory again.

## The distractor-scale probe is regenerable again (2026-09-05)

```bash
python evals/distractor_scale_probe.py \
    --out evals/results/distractor-scale-probe-<today>.json \
    --compare-to evals/results/distractor-scale-probe-2026-08-15.json
```

`--out` is required for a rerun because the canonical 2026-08-15 artifact
is never overwritten in place. `--compare-to` writes
`<out stem>.reproduction.json`: a cell-by-cell equality check of the
**quality** fields — pool size, evidence-in-top-6, evidence-in-top-3,
any-evidence-served, first-evidence rank — over all 78 questions × 5
scales. Latency is excluded by construction; it is machine- and
load-dependent, and it did move (median BM25 at 15x: 620 ms in the
2026-08-15 run, 675 ms here, same code, same pools, different day).

| run | dumps | reproduction vs 2026-08-15 |
|---|---|---|
| `distractor-scale-probe-2026-09-05.json` | 1024-d v25, resolved | **390 of 390 cells match** |
| `distractor-scale-probe-2026-09-05-retired384.json` | 384-d MiniLM, the old hardcoded name | **116 of 390** — 274 cells differ |

The second row is the negative control, and it is committed rather than
described: the two directories are not interchangeable, and the
difference is not subtle (evidence-in-top-6 at 1x reads 0.667 off the
retired dumps against the published 0.830). Both reproduction checks are
committed (`distractor-scale-probe-2026-09-05.reproduction.json`,
`…-retired384.reproduction.json`) and pinned in
`tests/test_eval_evidence.py`. Every aggregate and every gate verdict of
the 2026-08-15 artifact is reproduced exactly by the resolved
run, so the published 0.830 / 0.597 / +0.233 numbers stand unchanged; the
2026-08-15 file remains canonical and was not touched.

## What the two sibling probes were measured on

Both hardcoded the same directory name, so both had to be checked rather
than assumed.

**`bench_store_latency.py` → `results/store-latency-by-bank-size.json`
(2026-07-25) was measured on the 384-d MiniLM dumps** — its own `corpus`
field records "real MiniLM embeddings", and it predates the v25 backbone
swap, so at the time that was simply the current corpus. It is **not**
regenerated here, and it should be read as a **MiniLM-era** measurement:
the store path's cost scales with the embedding dimension, so those
medians (and the before/after table in the CHANGELOG's 2026-07-25 entry)
do not describe what a 1024-d bank costs to write. Reproduce them with
`--dumps <the 384-d directory> --dim 384`; the default is now the
resolved 1024-d replay, and a rerun records `dump_dir` and `dim`.

**`retrieval_pool_probe.py` → `results/retrieval-pool-probe-20260904.json`
is unaffected.** It reads only the dumps' turn TEXT and re-encodes it with
the current backbone (the artifact records `embedder.dim = 1024`), so the
dumps' own vectors — and hence the replay's dimension — never enter the
result. The 400 haystack turns it takes are byte-identical across the two
replays, so the numbers would not move either way. The committed
`20260904` artifact predates the check, so the digest is published here
instead: both directories give
`f0784268b0e28bd4af77405f9af8c61b25907c24ec2b3761527a49257d603e57`
(measured 2026-09-05), reproducible in a second —

```bash
python -c "import sys; sys.path.insert(0,'evals'); import bank_dumps as b; \
    print(b.haystack_digest(b.BANKS_ROOT / '<dump dir>', 400))"
```

Every future run of the probe records that digest in its own artifact, so
this is the last time it has to be argued rather than read.

The strict resolution is deliberate for this probe too, even though it
reads text only: relaxing the dimension makes both replays equally valid,
which is a refusal, which would silently drop the probe to its synthetic
corpus. A tree carrying only the retired replay names it with
`--haystack-dir`.

---

# Embedding-backbone shootout (`embedder_recall.py`)

The eval behind the **schema-v25 backbone swap**. Replacing the bi-encoder is a
schema migration — the pgvector columns were declared `vector(384)` in four
tables, every stored row must be re-embedded, and every committed artifact's
embeddings stop being comparable — which is far too much to spend on a
literature claim. So this measures the thing the swap is supposed to buy, on
our own corpus: **recall@k of the turns LongMemEval marks `has_answer`**,
ranking every haystack turn of a question by cosine to the question text. Pure
retrieval; no reader, no judge, no DB. Runs on GPU when torch sees one — recall
is device-independent, so bench on GPU and deploy on CPU.

Candidates carry their **card-verbatim** query/passage prefixes. Instruction-
tuned embedders swing on exact wording, so an arm run with the wrong (or no)
prefix understates that model and the comparison stops being fair; the
committed artifact records the prefix *strings*, not a bool, for that reason.
The first `--arms` entry is the paired-McNemar baseline.

```bash
python evals/embedder_recall.py --questions 30            # quick smoke
python evals/embedder_recall.py --arms minilm bge-base-prefix qwen3-0.6b \
    --out evals/results/embedder-recall-<tag>.json
```

## Findings — 2026-07-27/28

Seven-arm shootout, 150 questions, 74,183 haystack turns, 299 gold turns
(`embedder-recall-shootout-20260727.json`):

| arm | dim | R@10 |
|---|---|---|
| all-MiniLM-L6-v2 (shipped at the time) | 384 | 0.572 |
| granite-embedding-english-r2 | 768 | 0.662 |
| bge-base-en-v1.5 (query prefix) | 768 | 0.716 |
| snowflake-arctic-embed-l-v2.0 (query prefix) | 1024 | 0.732 |
| bge-base-en-v1.5 | 768 | 0.742 |
| bge-large-en-v1.5 (query prefix) | 1024 | 0.742 |
| **Qwen3-Embedding-0.6B (instructed)** | **1024** | **0.809** |

The head-to-head against the runner-up, same corpus, paired McNemar
(`embedder-recall-qwen-vs-bge-20260728.json`): Qwen3-Embedding-0.6B **gains 32
questions and loses 12** against bge-base at k=10, **p = 0.0037**. The margin
holds at the other cut-offs (k=5: +42/−12, p = 5.2e-05; k=20: +24/−6,
p = 0.0014), which is what makes it a backbone choice rather than a k-tuning
artifact.

That is the swap that shipped: `vector(384)` → `vector(1024)`, and
`encode_query` now prepends the model card's instruction prefix — which is why
any threshold calibrated against the old symmetric MiniLM cosine (the
abstention floors near the top of this page, for one) is stale rather than
merely rescaled.

---

# Entity-kind classification (`classify_entity_kinds.py`, `apply_entity_kinds.py`)

> **Historical:** `classify_entity_kinds.py` and `apply_entity_kinds.py` ran on the frozen Python engine and were deleted on 29 November 2026. Their commands below no longer run; their results stay as Python-engine evidence.

> **These two are the exception to this page's isolation guarantees.**
> `classify_entity_kinds.py` **reads** the live bank (`pseudolife_memory`), and
> `apply_entity_kinds.py` **writes** it — the only harness in `evals/` that
> does. Everything else here uses `pseudolife_memory_bench`, reads read-only,
> or touches no DB at all. **Back up first** (`ops/backup.ps1`).

A one-time, human-gated pair that classifies cortex entities as
`artifact | system | concept` (schema v24), so the freshness policy can tell an
entity whose attributes genuinely go stale from one whose don't.

**Step 1 — classify (never writes the DB).** Writes a JSON artifact and stops.
Note the default judge is `claude-fable-5` served through the shim on
`$PL_SHIM_URL` (`:8082`), so **the scoped entity names leave the machine**;
`--scope-only` prints the funnel counts with no model call and no shim at all:

```bash
python evals/classify_entity_kinds.py --out evals/results/entity-kinds-<tag>.json
python evals/classify_entity_kinds.py --scope-only     # just the funnel counts
python evals/classify_entity_kinds.py --gold tests/fixtures/entity_kinds_gold.json
```

Scoping is the dominant token lever, not batch size: an entity only matters if
it carries at least one transient-looking attribute, since otherwise every one
of its facts resolves evergreen whatever its kind. On the live bank that was
2423 facts → 265 scoped → 33 rule-confident → 232 needing model judgement, a
**10.4×** reduction before a single model call (measured 2026-07-27; the counts
drift as the bank grows — reproduce with `--scope-only`). Batch size is 50:
larger batches degrade through lost-in-the-middle attention, label streaking,
correlated failure on one malformed response, and no retry granularity, while
batching at all helps because this is a *comparative* judgement.

**Step 2 — apply (writes the live bank; human-gated).** Dry run by default:

```bash
python evals/apply_entity_kinds.py --artifact <path>            # dry run
python evals/apply_entity_kinds.py --artifact <path> --apply
docker restart pseudolife-mcp-daemon                            # REQUIRED
```

Two writes, both reversible: `entity_kinds` rows, and a recompute of
`facts.freshness_class` through the **same** `resolve_class` the write path
uses — one policy, not two implementations that drift. Reverting:
`UPDATE facts SET freshness_class='evergreen'` restores the pre-run state
wholesale, and dropping `entity_kinds` reverts the write path. The daemon
restart is not optional: it caches the entity-kind map for the life of its
process and this script runs out-of-process, so until it restarts every new
fact keeps resolving evergreen.

## Findings — 2026-07-31/08-01 (the extractor-op saga: three gates and a pass)

Whether the extraction prompt should ask for claim-level `op`
(`"add"`/`"remove"`, targeting set-valued slots) took four pre-registered
KU-oracle e2e runs to answer. Artifacts, in order:

| run | verdict artifact | outcome |
|---|---|---|
| op block, first attempt | `c2-gate-verdict.json` | feature inert (0/78 adoption — a parse bug, fixed in `1eb0e2c6`) |
| op block, firing | `c2op-gate-verdict.json` | cascade −0.141 (p = 0.006) vs the op-less control → **block held** |
| op block + apply-time aggregate guard | `c2op-guard-verdict.json` | 0/78 flips — damage is extraction-side (count updates re-routed to member-adds), not apply-side |
| op block + count-exclusion rule (`ku_op_prompt_v5.txt`) | `c2op-count-verdict.json` | cascade back to exactly the control (delta 0.0, p = 1.0); count-class recovered; sets still form |
| the two lifted examples re-cut on invented tokens (`ku_op_prompt_v11_example_recut.txt`, 2026-09-06) | `prompt-recut-v11-ku-paired-verdict.json` | every arm up, none significant (cortex 0.667 → 0.705, hybrid 0.897 → 0.936, cascade 0.859 → 0.872; rag 0 flips); the pre-registered six-frozen-total check reads FAIL on 3 rows (one real extraction loss, `45dc21b6`) → **not shipped**, maintainer's call |
| v11 + a second count example for counts of items from a source (`ku_op_prompt_v12_count_source_example.txt`, 2026-09-06) | `prompt-recut-v12-ku-paired-verdict.json` | cortex 0.667 → 0.718, hybrid 0.897 → 0.897, cascade 0.859 → 0.910; rag 0 flips; all seven frozen-total questions cortex-correct → **gate PASS**; ships via a separate flip PR |
| the composite that ships — v12 base + the assistant-facts blocks — vs the shipped v10 composite (`assistant_facts_provenance.txt` regenerated, 2026-09-07) | `prompt-recut-v12prov-ku-paired-verdict.json` | cortex 0.692 → 0.744, hybrid 0.910 → 0.936, cascade 0.872 → 0.872; rag 0 flips; no loss on the six frozen-total questions → **gate PASS**; paired ladder (qwen-27b) clears, no regression |

Supporting pieces: `op_probe.py` (prompt-format battery; count-update
decoys added 2026-08-01), `analyze_frozen_totals.py` + `c2op-count-census.json`
(the CPU forecast that sized the final arm before any GPU), and the
`--qids` bench flag (targeted per-question extraction, which turned
prompt-wording iteration from 47-minute e2e cycles into 6-minute probes).
The extraction-variance baseline (`var-base`, per-question identical to
its control) makes all these paired comparisons exact on the reproducible
q8_0 server. The shipped extraction prompt still carries **no** op block:
v5 is the shipping candidate, pending a ladder rung run and an explicit
reversal of the hold decision.

---

# Retrieval telemetry, offline replay, and the graph ablation (2026-09-04)

> **Historical:** all three scripts ran on the frozen Python engine and were deleted on 29 November 2026. This introduction describes them as they were.

Three read-only harnesses over a **restored copy** of a live bank. None of
them touches `pseudolife_memory` or the shared `pseudolife_memory_bench`:
each refuses those two database names outright, in either DSN spelling and
regardless of case. `retrieval_telemetry_review.py` goes no further than
that — it is plain SQL over the log tables, loads no model and never opens
the search path. The two that do search (`retrieval_replay.py`,
`graph_ablation.py`) build a `MemoryService` against the restored copy and
then force `embedding.device = "cpu"` and
`memory.retrieval_log.enabled = False`, so a replay cannot append to the
log it is replaying.

Restore recipe (the 2026-09-04 run used
`pseudolife_memory_replay_20260904` on the bench Postgres):

```powershell
ops\backup.ps1 -OutDir <scratch>          # sanctioned dump path (pg_dump, read-only)
docker cp <dump>.sql.gz pseudolife-mcp-postgres:/tmp/replay.sql.gz
docker exec pseudolife-mcp-postgres psql -U pseudolife -d postgres `
  -c "CREATE DATABASE pseudolife_memory_replay_20260904 OWNER pseudolife"
docker exec pseudolife-mcp-postgres sh -c `
  "gunzip -c /tmp/replay.sql.gz | psql -U pseudolife -d pseudolife_memory_replay_20260904 -q"
```

Pass the **deployed** `config.yaml` (`docker cp pseudolife-mcp-daemon:/data/config.yaml .`)
with `--config` so the "shipped" arm is production and not the dataclass
defaults.

**Privacy.** Query text and entry text are private (this is a public repo),
and the graph holds personal names and machine identifiers. The artifacts
carry aggregates and ids only; `graph_ablation.py` emits an entity name
only when `git grep` finds it in the tracked tree, and writes `<redacted>`
otherwise.

## `retrieval_telemetry_review.py` — does the learned reranker have labels yet?

> **Historical:** `retrieval_telemetry_review.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

PR #168 logs the (query, served) half of the training tuple in
`retrieval_events`, and `retrieval_uses` records the implicit relevance
label: a `memory_get` / `memory_reinforce` on a served entry credits the
most recent in-session serving event within `use_window_seconds` (3600).
PR #200/#201 added `slot_reads`, `served_facts` and
`entries.explicit_reinforcements`.

The script separates the counters that mean **consumption** from the ones
that only mean **served**, which is the distinction the raw numbers hide:

| counter | what it actually means |
| --- | --- |
| `retrieval_uses` | consumption — a served entry was later dereferenced or reinforced (`used_via` `get` / `reinforce`), or named by the agent in `memory_outcome(used_ids=...)` (`outcome`) |
| `entries.explicit_reinforcements` | consumption — moves only on `memory_reinforce` |
| `entries.access_count` | **serve count** — `cms.py` bumps it for every entry in a merged result set |
| `slot_reads.read_count` | **serve count** — `_track_slot_reads`: "count each slot SERVED as an answer" |

### Findings — 2026-09-04 bank (`retrieval-telemetry-review-20260904.json`)

| quantity | value |
| --- | --- |
| logged events | 1349 |
| distinct sessions / episodes | 60 / 101 |
| **events with any downstream signal** | **1** (0.074%) |
| `retrieval_uses` rows | 1 (`used_via=get`, served rank 0, 72 s after the serve) |
| `entries.explicit_reinforcements`, bank-wide sum | **0** |
| served-list length: mean / mode | 4.94 / 5 (146 events served exactly 1; 0 served nothing) |
| `params` coverage (v32+) | 790 / 1349 (58.6%) |
| `served_facts` coverage (v34+) | 160 / 1349 (11.9%), 798 facts |
| served entry ids that still resolve in `entries` | 6666 of 6666 (no dangling ids) |
| `slot_reads` | 605 slots, 807 serves — all serve-side |

The event log is healthy: it writes on every search, the ids all still
join, and 59% of rows carry the ranking-knob snapshot. The **label** side
is empty. One labelled event is not a small sample, it is a plumbing
check. Read against the plan's "a few hundred logged events", the correct
reading is a few hundred **labelled** events — an event with no target
trains nothing — so Phase 1 is 299 labelled events short of its own
floor.

Why: the label is only written by `memory_get` and `memory_reinforce`, and
agents overwhelmingly consume `memory_search`'s inline result text and
never dereference an id. Nothing about the current tool surface makes them.

**Cheapest changes that would actually produce labels**, in ascending cost:

1. **Credit `memory_fact_get` / `memory_fact_resolve` against `served_facts`.**
   The fact half of the tuple has been recorded since v34 and has no
   `uses` table at all; a fact-side read is a genuine consumption event
   the daemon already sees.
2. **An explicit `used_ids` parameter on `memory_outcome`.** The
   convention already requires an outcome at task end, so the caller is
   present and knows which memories mattered; today that knowledge is
   discarded. This is the only option that produces *positive* labels for
   the entries an agent actually reasoned from rather than clicked on.
3. **Treat a `memory_store` whose text quotes a served entry as a use.**
   Free (no tool-surface change) but noisy, and it labels writing, not
   reading.

Option 2 is the one worth shipping: it is a single optional list
parameter, it is written by the agent that just used the memories, and it
labels the whole served set rather than the one id someone happened to
dereference.

**Shipped 2026-09-05.** `memory_outcome(..., used_ids=[...])` credits each
id to the event in the session window that served it — originally the most
recent one only; since 2026-09-08 **every** serving event in the window
under an identified session (the agent names ids, not queries; with no
session id the most-recent rule stays, because "same session" would then
mean every other NULL-session event) — writing
the ordinary `retrieval_uses` row under `used_via="outcome"` — so
`retrieval_replay.py`'s `uses` label source and this script's `by_via`
breakdown pick it up with no harness change, and the two dereference vias
stay distinguishable from the asserted one. No join: nothing links a signal
row to the use rows it caused, and the labels stand on their own. Since
schema v44 the signal row's `used_ids` column does keep what its ids became
(credited / unmatched / served elsewhere).
The result reports `used_ids_recorded`, `used_ids_unmatched`,
`used_ids_served_elsewhere` (an event in the window served it, under another
session id) and `used_ids_errors`, because an id no event served must not
read the same as a landed label, and neither must a label the storage layer
refused. The 2026-09-08 widening is sized by
`results/retrieval-uses-multiserve-20260908.json` (read-only, live log):
720 of 2,487 (session, entry) pairs — 29% — were served by more than one
event in their session, so most-recent-wins left about one named id in
three with an unlabelled earlier serving event.
Whether agents actually pass it is the open question — the served session-start block
(`MEMORY_LOOP_BLOCK`) now asks for it in the REFLECT beat, and the next
telemetry review measures the answer against the 1 label above. (Since
2026-09-24 the block served by default is `STARTUP_MEMORY_CORE`
— `memory_policy.variant: compact` — which asks for `used_ids` at task end
too; `MEMORY_LOOP_BLOCK` is served only under `full_separate_hook`.)

## `retrieval_replay.py` — the shipped knobs on the queries agents really asked

> **Historical:** `retrieval_replay.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

Re-runs the logged queries through an offline `MemoryService` on the
restored bank under several settings and scores each against a label set.

Label sources: `uses` (the real implicit labels — n=1 on this bank, so it
is a plumbing check), and `logged-top1` / `logged-top3`, which use the
entry ids the daemon itself served at those ranks as pseudo-labels. The
`logged-*` sources measure **agreement with the shipped ranker's own past
head**, i.e. how far a setting moves the served head — never relevance.

The `feat/retrieval-candidate-pool` arm probes the live config object for
pool/fusion knobs rather than trusting a branch name; on 2026-09-04 the
sibling worktree carried none, so the arm reports itself skipped.

**The bank has grown since these events were logged**, so absolute MRR and
hit@k are indicative only. Every arm sees the identical restored bank and
the identical query list, so the paired comparison across arms is the
valid read. The query-embedding LRU is cleared between arms — without
that, the second arm reads its query vectors out of cache and posts a
latency an order of magnitude below the first.

### Findings — 2026-09-04 (`retrieval-replay-20260904.json`), 250 sampled events, top_k=6

Latency is the **median** per-query wall time
(`results.logged-top1.arms.<arm>.median_latency_s` in the artifact).

| arm | MRR | hit@1 | hit@3 | hit@6 | median latency |
| --- | --- | --- | --- | --- | --- |
| `shipped` (deployed config) | 0.784 | 0.668 | 0.888 | 0.948 | 0.305 s |
| `bm25_off` | 0.689 | 0.544 | 0.812 | 0.920 | 0.140 s |
| `rerank_on` | 0.606 | 0.368 | 0.852 | 0.948 | 0.694 s |

Read as drift, three things:

- **BM25 is load-bearing for the head.** Turning it off moves 12.4 points
  of hit@1 and 9.4 of MRR while leaving hit@6 nearly intact — the lexical
  channel decides *which* of the right six goes first, which is what a
  reranker would be trained to do.
- **BM25 costs ~165 ms per query at this bank scale** (median 0.305 s
  vs 0.140 s), well above the 20-50 ms the config docstring quotes. That
  docstring number is due a re-measure; it is not pinned to an artifact.
- **The cross-encoder reranker reshuffles the head hard and does not
  obviously improve it.** hit@1 drops 30 points against `shipped` while
  hit@6 is unchanged — it is re-ordering the same six. Whether that
  re-order is better cannot be settled by this harness, because the label
  IS the shipped ranker's own head; it needs a judged run or real
  `uses` labels. It stays off by default, and that decision is untouched
  here.

## `graph_ablation.py` — lever 6, does `memory_recall`'s expansion earn its cost?

> **Historical:** `graph_ablation.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

Two halves. `shape` describes the graph itself; `ablate` pairs
`memory_recall` against plain `memory_search` on the same queries and
classifies how each extra entity **arrived**: through a `part-of` edge
only (containment, the cheapest edge the extractor makes), through a
domain relation (`depends-on`, `uses`, `runs-on`, …), through a hub node
(degree >= p95), or unlinked (it came from the re-query's dense hits, not
from an edge at all).

Query sets: 30 hand-written relational questions in the bank's own domain
(each names the entity that should surface) plus a sample of the logged
retrieval events, scored on whether the entry the daemon served at rank 0
comes back. `--rel-limit` / `--logged-limit` cap both sets — `recall` at
the shipped defaults (3 hops, `max_entities=50`, `expand_budget=0`) issues
one search per newly-discovered entity per hop, which measured a **mean
of 32.4 s per call on the relational set and 44.3 s on the logged set,
worst case 73.0 s** on CPU against this bank
(`ablation.*.summary.recall.mean_wall_s` in
`graph-ablation-20260904.json`), so a full 30-question sweep still runs
to tens of minutes. The artifact records the `n` it actually asked.

### Findings — graph shape, 2026-09-04 (`graph-ablation-20260904.json`)

| quantity | value |
| --- | --- |
| entities | 5504 |
| edges (live / all versions) | 4020 / 4247 |
| degree p50 / p95 / max | 1 / 5 / 132 |
| `part-of` share of live edges | 19.0% |
| entities with no live edge at all | 1156 (21%) |
| dead weight (only `part-of` edges, no current fact) | 421 |

Live edges by relation: `prefers` 929, `part-of` 765, `uses` 736,
`configures` 272, `depends-on` 272, `related-to` 181, `implements` 181,
`avoids` 162, `tests` 148, `runs-on` 139, `stores-data-in` 116, `hosts`
70, `superseded-by` 49.

Two things the shape says on its own:

- **The graph is a hub-and-spokes star, not a mesh.** Median degree is 1
  and p95 is 5, while the top node (`pseudolife-mcp`) carries 132 — so
  most nodes are leaves hanging off a handful of hubs, which is exactly
  the topology the recall hub gate exists to refuse to expand through.
  1156 entities carry no live edge at all.
- **Comparator names the corpus argues about are missing from the
  graph.** Of the terms checked, `naive rag` (16 entries) and `titans`
  (21 entries) are mentioned in five or more entries and have **no
  node**, while `rag`, `longmemeval`, `cognee`, `bm25`, `beam` and `lme`
  all do. The extractor promotes subjects of claims, not the things
  claims are compared against — so the one relation a reader most wants
  ("what did we measure this against, and what happened") is the one the
  graph cannot answer.

### Findings — `recall` vs `search`, 2026-09-04 (same artifact)

8 of the 30 relational questions and 4 logged queries — the run size the
per-recall cost allowed (mean 32.4 s relational / 44.3 s logged, max
73.0 s), and small enough that the hit-rate column is a ceiling, not a
comparison.

| | relational (n=8) | | logged (n=4) | |
| --- | --- | --- | --- | --- |
| | `search` | `recall` | `search` | `recall` |
| mean served chars | 6932 | 184641 | 6649 | 74186 |
| mean wall time | 0.44 s | 32.4 s | 0.39 s | 44.3 s |
| expected entity/entry found | 8/8 | 8/8 | 4/4 | 4/4 |
| recall-only hits | — | 0 | — | 0 |

`recall` served **27× the characters at 74× the wall time** of plain
`search` on the relational set (11× / 114× on the logged set) and found
the expected target no more often, because plain `search` already found
it every time. That last clause is the honest limit of this run: at n=8
with both arms at 100%, the questions cannot separate the two arms on
quality — they only price the difference. A question set that plain
search *fails* is what a quality verdict needs, and writing one is the
obvious next step.

What the expansion is made of is measurable even at this n. Of the 524
entities `recall` added beyond its seeds on the relational set:

| arrival | count | share |
| --- | --- | --- |
| touches a hub (degree >= p95 = 5) | 520 | 99.2% |
| only `part-of` edges | 225 | 42.9% |
| at least one domain relation | 299 | 57.1% |
| unlinked (came from the re-query, not an edge) | 0 | 0% |

Essentially every entity the graph adds arrives through a hub, and over
two fifths arrive through containment alone. On a star-shaped graph with
median degree 1, "expand the neighbourhood" mostly means "enumerate a
hub's spokes" — which is why the payload is 27× larger without being
more likely to contain the answer. The hub gate stops recall expanding
*through* a hub; it does not stop a hub's spokes being pulled in as
results.
# Offline routing analysis (`router_offline.py`)

The engine concatenates channels for every query — the hybrid arm serves a
cortex fact block plus the top-k raw entries, whatever the question. The
only routing policy that has ever won a measurement is the commit-gated
cascade (serve cortex when it commits, else rag). This script asks whether
a router that reads the QUESTION SHAPE could beat that, and answers it
without a GPU: it re-aggregates the per-question verdicts that three
already-judged runs left behind.

**What these numbers are.** Offline re-use of judged verdicts. No new
answer calls, no new judge calls, a single replicate per source run, and a
local judge in every case. The oracle rows are fit on the very questions
they score, so they are BOUNDS on what a router could reach, never shipped
results. The realizable rows are 5-fold cross-validated by question — a
prediction always comes from a model that never saw that question — but
they still inherit the source runs' judge and era. The "best" realizable
router is a maximum over every cross-validated configuration the script
tries, so it carries the usual select-the-best optimism. There is one
feature representation throughout (`FEATURE_NAMES`); what varies is the
candidate ARM set, crossed with two classifiers (`tree_d3`, `logreg`) and
two label policies, plus the type-prediction and two-stage variants. That
is **16** configurations on LongMemEval-500 and on the 78-question slice —
two candidate sets each — and **22** on BEAM-400, which has three because
BEAM also carries a no-memory arm. So the optimism is largest on the
benchmark carrying the larger headline gain. The verdict does not depend
on it: the maximum still fails the preregistered bar on both benchmarks.

```bash
python evals/router_offline.py --out evals/results/router-offline-20260904.json
```

Deterministic and seeded (`SEED = 0`): two runs produce byte-identical
JSON, and `tests/test_router_offline.py` regenerates the committed
artifact and compares it.

## Sources and cost units

| tag | rows | source artifact | cost column |
| --- | --- | --- | --- |
| LME-500 | 500 | `longmemeval-all-oracle-qwen-27b-alltypes-0803.jsonl` | real `*_context_tokens` |
| LME-KU78 | 78 | `longmemeval-ku-oracle-qwen-27b-ceiling-v38.jsonl` | real `*_context_tokens` |
| BEAM-400 | 400 | `beam-100K-qwen-27b-chip12-b16.jsonl` | context **characters** |

BEAM rows carry no token column, so cost there is the length of
`contexts[arm]` in characters; the ratio column divides by a flat 4
chars/token and is labelled `est_tokens` in the artifact. The two units are
never mixed. LongMemEval scores are binary judge verdicts; BEAM scores are
the paper-faithful float rubric means.

The cascade arm is not re-implemented here — `replicate.cortex_commits` and
its cost rule are imported, and a test asserts the derived arm matches
`replicate.cascade_correct` / `cascade_context_tokens` row by row. As a
sanity gate the script also recomputes each run's published per-arm table
from the rows: LME-500 reproduces its summary exactly (max score delta
0.0000), LME-KU78 and BEAM-400 to within the summaries' own rounding
(< 5e-4). If that gate ever drifts, nothing below it is trustworthy.

## LongMemEval, 500 questions, six types

Accuracy and mean served tokens side by side, plus accuracy per 1k tokens
so the trade is one number rather than two.

| policy | accuracy | mean tokens | acc / 1k tok |
| --- | --- | --- | --- |
| cortex only | 0.416 | 158 | 2.629 |
| hybrid (facts + top-k) | 0.664 | 842 | 0.789 |
| **rag — best single arm** | **0.688** | 1210 | 0.569 |
| cascade (shipped policy) | 0.690 | 883 | 0.782 |
| oracle by type (arms + cascade) | 0.712 | 893 | 0.797 |
| oracle per question (ceiling) | 0.778 | 419 | 1.857 |
| best cross-validated router | 0.690 | 883 | 0.782 |
| router via predicted type | 0.686 | 1002 | 0.685 |
| two-stage: cascade, then router | 0.690 | 883 | 0.782 |
| two-stage, token-greedy labels | 0.656 | 667 | 0.983 |

The oracle-by-type bound is **+0.024** over the best single arm, at 316
fewer tokens. The best realizable router is **+0.002**, and it is the
shipped policy in a different shape: the two-stage variant serves cortex on
the 193 questions where cortex commits and rag on the other 307, landing on
0.690 at 883 tokens — the cascade's own score and cost, to the digit. A
router that reads only the question's shape does not get there. The best
single-stage one ties the best single arm at 0.688 on 1205 tokens, and the
two variants free to pick the cascade as well tie at 0.678, on 1005 and
1009 tokens, agreeing with the oracle-by-type choice on 0.226 of questions.

## BEAM 100K, 400 questions, ten types

| policy | score | mean chars | score / 1k est-tok |
| --- | --- | --- | --- |
| no memory | 0.181 | 0 | n/a |
| cortex only | 0.283 | 2 207 | 0.513 |
| cascade | 0.552 | 14 294 | 0.154 |
| hybrid | 0.623 | 24 398 | 0.102 |
| refind | 0.627 | 41 757 | 0.060 |
| **rag — best single arm** | **0.642** | 22 158 | 0.116 |
| oracle by type (arms + cascade) | 0.683 | 22 861 | 0.120 |
| oracle by type (+ the no-memory arm) | 0.688 | 22 635 | 0.122 |
| oracle per question (ceiling) | 0.789 | 17 672 | 0.179 |
| best cross-validated router | 0.651 | 22 829 | 0.114 |
| router via predicted type | 0.620 | 27 780 | 0.089 |
| two-stage: cascade, then router | 0.554 | 14 364 | 0.154 |

Here the oracle-by-type bound is larger — **+0.046** — but it costs 477
chars MORE than rag, not fewer, because the types it moves off rag it moves
onto refind and hybrid, both of which serve more context. The best
realizable router recovers **+0.008** of that, also at more cost. The
cascade is not the strong policy on BEAM that it is on LongMemEval: cortex
alone scores 0.283 there, so committing to it costs 0.09.

## LongMemEval knowledge-update, 78 questions (ceiling-v38)

| policy | accuracy | mean tokens | acc / 1k tok |
| --- | --- | --- | --- |
| cortex only | 0.667 | 97 | 6.894 |
| hybrid | 0.846 | 731 | 1.157 |
| cascade | 0.846 | 389 | 2.173 |
| **rag — best single arm** | **0.859** | 1184 | 0.725 |
| oracle by type | 0.859 | 1184 | 0.725 |
| oracle per question (ceiling) | 0.962 | 318 | 3.021 |
| two-stage: cascade, then router | 0.846 | 382 | 2.212 |

This slice is one question type, so a type router is degenerate on it by
construction — the oracle-by-type row is the best single arm, exactly. It
is here for the per-question ceiling: **0.962** over the three channels,
against 0.936 for the rag∪cortex union on the same rows. (The 0.949 union
published in the guide is a different run — the e2e ceiling — and a
two-channel union; the two are not interchangeable.)

## Why the routers do not reach the bound

The question type IS partly predictable from surface text — 0.654 on
LME-500 and 0.652 on BEAM-400 by 5-fold CV, against majority baselines of
0.266 and 0.100. The gap is not in the classifier. It is that

- the per-type best-arm differences are small (LME-500: +0.024 for a
  perfect type oracle), so a classifier at 0.65 gives most of that back on
  its mistakes — `router_via_type` scores BELOW the best single arm on
  every dataset; and
- the per-question best-arm label is dominated by ties. Trained on it, both
  models collapse: 493/500 rag under accuracy-first tie-breaking on
  LME-500, or 475/500 cortex under cost-first, which trades 0.25 accuracy
  for the tokens.

The token-greedy variants are the one place a router earns something real,
and it is a cost win, not an accuracy win: two-stage with cost-first labels
serves LongMemEval at 0.656 on 667 tokens (0.983 acc/1k) against rag's
0.688 on 1210 (0.569). That is the same trade the cascade already makes,
made harder.

## Robustness across benchmarks

Of the four question types the two benchmarks share, the oracle's best-arm
choice agrees on **two**:

| LongMemEval type | BEAM type | LME best | BEAM best | agree |
| --- | --- | --- | --- | --- |
| knowledge-update | knowledge_update | cascade | cascade | yes |
| single-session-preference | preference_following | rag | rag | yes |
| temporal-reasoning | temporal_reasoning | hybrid | refind | no |
| multi-session | multi_session_reasoning | rag | hybrid | no |

A per-type choice that flips between benchmarks is a property of the
benchmark, not of the question shape, and cannot be shipped.

## Verdict

The criterion, fixed before the numbers were read and recorded in the
artifact: a cross-validated router must beat the best single arm by at
least 3 points at no more served cost, on BOTH benchmarks.

**It fails, and so does the oracle bound.** The realizable gains are +0.002
(LongMemEval, at 327 fewer tokens) and +0.008 (BEAM, at 671 MORE chars).
Even a router with perfect knowledge of the question type would fall short:
+0.024 on LongMemEval is under the bar, and BEAM's +0.046 comes at more
cost. The per-question ceilings — 0.778 and 0.789, +0.090 and +0.147 over
the best single arm — say the channels genuinely disagree and a *perfect*
selector would be worth a great deal; they also say the signal that picks
correctly is not in the question's surface form.

Read against the cascade: on LongMemEval the shipped cascade already sits
at 0.690/883 tokens, which the best router matches exactly and no router
beats. The gain is in the cascade already. A query-shape router is not
worth building; if the per-question ceiling is to be approached, the
selector needs a signal from the retrieved evidence (the cascade's
abstention gate is one such signal, and it is the one that works), not from
the question text.

---

# Smaller probes

Five scripts, each answering one narrow question, without their own
section above. All but `queue_judge_fulllen_pack.py` ran on the frozen
Python engine and were deleted on 29 November 2026; their entries are
historical:

- `beam_attrib_ablation.py` (2026-08-24) — re-answers a BEAM run's
  persisted contexts with the pre-Phase-1 answer prompt, holding the turn
  budget and ordinals fixed, to isolate the prompt term from the budget
  term in the Phase-1 delta.
- `digest_sidecar_probe.py` (2026-08-24/27) — generates session digests
  against a configured extractor endpoint for human review, gating
  `memory.dream.digest_enabled` on whether a small CPU sidecar's narrative
  prose is actually usable.
- `recall_cap_probe.py` (2026-08-25) — a synthetic-graph, DB-free
  measurement backing the `memory_recall` output-cap size claim (issue
  #186), reproducing the shape of the live audit without a daemon or bank
  (`evals/results/recall-cap-186-payload-probe.json`).
- `snippet_differential_replay.py` (2026-08-30) — replays a bank's pending
  merge proposals through the real snippet-attachment path, before/after,
  to measure low-differential evidence share
  (`evals/results/snippet-differential-live-20260830.json`).
- `queue_judge_fulllen_pack.py` (2026-09-03) — rebuilds a queue-judge
  evidence pack with full-length merge snippets, recovering the
  2026-09-02 panel's 240-char-clipped rows by prefix match against the
  bank they were built from, feeding the fulllen ladder rerun above.

---

# Agent-side token ledger (`agent_token_ledger.py`)

> **Historical:** `agent_token_ledger.py` ran on the frozen Python engine and was deleted on 29 November 2026. Its commands below no longer run; its results stay as Python-engine evidence.

Every "fewer tokens" number this repo publishes measures **served benchmark
context** — the passage an answerer model reads to answer a LongMemEval or
BEAM question. Nothing measured the other side of the wire: what a real MCP
client reads *back* from a tool call, and pays for on every call, forever.
This ledger measures that side, and the payload cuts below were chosen from
it rather than from taste.

```bash
python evals/agent_token_ledger.py --daemon http://127.0.0.1:8765 \
    --out evals/results/agent-token-ledger-20260904-r3.json
```

The cited artifact is
`evals/results/agent-token-ledger-20260904-r3.json`. Two earlier runs stay
committed as **pre-review records** and are cited by no number below:

* `agent-token-ledger-20260904.json` (r1) measured the lean
  `memory_fact_get` projection while it was still dropping `source_entries`,
  and picked its five widest slots from a 2,000-row prefix of the fact dump
  rather than from the whole cortex. Both were fixed; the `fact_get` row
  moved as a result and says so in place.
* `agent-token-ledger-20260904-r2.json` measured `superseded_by_text`
  truncated to the same 600 chars as the entry's own text. That behaviour
  was **corrected before merge** — the field has no recovery path, since a
  compact entry carries no id for the superseding entry — so its headline
  (−41%) priced a payload this repo does not ship. The r3 run below prices
  the shipped one. (One slot label in r2 was redacted in place after the
  fact: it was a bare machine name, which `safe_label` did not catch until
  the same review taught it hostnames.)

The script refuses to overwrite an existing `--out`, which is why each
rerun is a new tag rather than a rewrite.

**Method.** Raw payloads are fetched once from the daemon's GET-only REST
(`/api/search`, `/api/recall`, `/api/facts`), then projected offline through
the MCP layer's own pure helpers (`mcp_server._project_search`,
`_lean_fact_record`, the `_cap_recall_*` family), so before/after is exactly
paired — same bytes in, two projections out. GET-only is not side-effect
free: `/api/search` runs the real retrieval path, so it appends
`retrieval_events` rows and touches per-entry access counters. It changes no
bank *content* — nothing is written, moved or reinforced. Sizes are
characters of the compact JSON an MCP client receives; approximate tokens
are `chars // 4`, the `ladder_sweep.approx_tokens` convention. Queries are a
fixed, committed list of 15 dev-session questions, deliberately **not** a
sample of the `retrieval_events` table: this is a public repo and real
queries carry paths and names. Numbers are bank-specific (measured on the
maintainer's live bank, 1,316 entries, `preset: flat`) and the artifact
records the entry count so a rerun elsewhere is not read as a regression.
The two cuts' parameters are read from `utils.config.McpConfig` rather than
restated in the harness — the values used are written to the artifact's
`config` block — so a future change to `entry_text_chars` re-prices the run
instead of quietly leaving the published numbers describing the old default.

## What a session costs before it asks anything

| Surface | chars | ~tokens |
| --- | --- | --- |
| tool manifest, `minimal` tier (9 tools) | 7,015 | 1,753 |
| tool manifest, `core` tier (22 tools) | 14,076 | 3,519 |
| tool manifest, `full` tier (35 tools) | 22,719 | 5,679 |
| served session-start block (`MEMORY_LOOP_BLOCK`) | 7,492 | 1,873 |

The manifest split is roughly two-thirds tool descriptions, one-third
inputSchema parameter descriptions (full tier: 14,523 + 8,196). Both halves
are already metered per tier by
`tests/test_tool_consolidation.py::test_descriptions_fit_tier_budgets`; this
ledger reads them through the same path so the two cannot disagree.

The session-start row is **raw** characters, not the JSON encoding the rest
of this page counts: the hook writes that block into the session as plain
text, so the escaping is not paid. (Its JSON size, 7,644, is in the artifact
under `chars` for comparability and is not the cost.) The block is capped at
`HOOK_CONTEXT_MAX_CHARS - 2,000` = 7,500 raw chars by
`tests/test_plugin_packaging.py`, which is why it is the one surface here
with almost no headroom. (Both rows above are the 2026-09-04 run. The
2026-09-05 `used_ids` change re-priced them slightly — the block to 7,488
raw chars, and the manifest by the new parameter's 81-char description in
all three tiers — without a rerun of this ledger, which needs the live
daemon.)

**Superseded 2026-09-24 — the session-start row prices a block the hook no
longer serves.** Since #364 the SessionStart hook serves
`STARTUP_MEMORY_CORE`, a compact core that `tests/test_plugin_packaging.py`
pins under 2,000 chars (the 7,500 cap above no longer applies), followed by
a bounded briefing; `MEMORY_LOOP_BLOCK` remains the detailed standing copy in
`examples/CLAUDE.memory.md`. `agent_token_ledger.py` now measures the core
alone; the briefing after it depends on the bank and can fill the rest of the
hook's 9,500-byte budget. The ledger has not been rerun, which needs the live
daemon; until it is, the row above is the pre-#364 measurement.

The tier counts have moved as well: on 2026-10-05 `minimal` holds 10 tools,
`core` 24 and `full` 38 (counted from the tier tags in
`pseudolife_memory/mcp_server.py`), so the manifest rows above price smaller
tiers than ship now. `MEMORY_LOOP_BLOCK` is served only when
`memory_policy.variant` is `full_separate_hook`, by the plugin's separate
memory-policy hook, and has grown to about 8,200 characters.

## What a call costs — before and after the cuts

Mean over the 15 queries, `memory_search` at the tool's default `top_k=8`:

| Payload part | before | after | change |
| --- | --- | --- | --- |
| **total** | **14,745** | **9,951** | **−33%** |
| entries block | 12,637 | 7,842 | −38% |
| — entry `text` | 9,464 | 4,550 | −52% |
| — `superseded_by_text` | 2,406 | 2,406 | — |
| — entry metadata | 767 | 887 | +16% |
| cortex block | 1,853 | 1,853 | — |
| approx tokens | 3,686 | 2,487 | −33% |

Median total 15,325 → 9,613; p90 18,886 → 12,583. Entry `text` alone was
**64% of the whole payload**. The metadata line goes *up*, on purpose: the
`truncated: true` marker is what tells the reader that `memory_get` has more.

The `superseded_by_text` line is **exempt from the cap** and is why the
headline is 33% rather than the 41% the r2 run reported. It is a sixth of
the "before" payload and a quarter of what ships, so capping it looked like
free money — but it has no recovery path. A compact entry carries no id for
the superseding entry and nothing stores a pointer to one, so
`memory_get(entry.id)` returns the *superseded* text, not the replacement:
a clipped correction is unrecoverable by any tool call in any tier. Three
surfaces tell agents to prefer that field over the entry's own text (the
served session-start block, `examples/CLAUDE.memory.md`, and
`memory_search`'s own description), and 13 of these 15 queries had at least
one clipped under r2 (2,406 → 1,199 chars mean). It was published as a row
here rather than left inside "entries block" because the r2 breakdown left
those ~2,400 chars unlabelled between the block total and text + metadata
(2026-09-04 review finding).

**Superseded 2026-09-23 — the `superseded_by_text` rows in both tables
price a field compact payloads no longer carry.** A superseded hit now
serves `replaced_by: {id, at, preview, verified, current}` instead: the
successor's row id (so `memory_get` is the recovery path the paragraph
above said was missing), the date, a 120-char preview, whether an explicit
correction made the link, and whether the successor is itself still live
(`current`, added by a same-day follow-up). The 2026-09-23 review found
that about 4 in 10 links the
automatic contradiction detector left before it stopped superseding point
at an unrelated note, so the three
surfaces that told agents to prefer the replacement text now describe the
pointer instead. The ledger meters the pointer in its own column
(`entries_replaced_by_chars`) but has not been rerun, which needs the live
daemon; until it is, the rows above describe the 2026-09-04 shape. The same
change re-priced the manifest (the `memory_search` description, +242
chars in every tier) and the session-start block (7,488 → 7,491 raw chars).

One approximation, named: the narrow arm slices the width-5 cortex list
`/api/search` returns rather than re-running `cortex_search` at width 3, so
it would diverge from a real call on a bank where constraint pinning
re-budgets. The measured bank carries **0 of 5,509** labelled current facts,
so `_pin_constraint_facts` is a no-op and the two are the same set in the
same order. That validity condition is now counted by the run itself and
recorded in the artifact (`bank.facts_labelled` / `bank.facts_current`, with
`bank.facts_dump_truncated` false so the census saw the whole cortex) rather
than hand-checked; read this arm only while `facts_labelled` is 0.

At `top_k=3` — where the cortex-block narrowing actually bites, since
`min(5, top_k)` is inert at the default:

| Payload part | before | after | change |
| --- | --- | --- | --- |
| **total** | **6,870** | **4,290** | **−38%** |
| entry `text` | 3,537 | 1,712 | −52% |
| `superseded_by_text` | 931 | 931 | — |
| cortex block (5 facts → 3) | 1,853 | 1,107 | −40% |

`memory_fact_get`, over the five widest current slots in the bank: **2,175 →
1,296 chars** mean (median 2,281 → 1,128), a 40% cut from moving provenance,
support, writer/session id, tx/valid time and the supersession chain behind
`verbose=True` — 25 keys down to 12 or 13.

That cut is smaller than the r1 run reported (1,424 → 764, 46%), for
two reasons, both corrections rather than regressions. The projection now
keeps `source_entries`, the engram links: it is the only handle from a fact
back to the episodes that formed it, and the poisoned-memory procedure in
`docs/guide/security-posture.md` ("follow the engram links"), `memory_get`'s
core-tier justification, and
`tests/test_release_ux.py::test_core_tier_can_close_its_own_loops` all
depend on it being served by default. And the five widest slots are now
chosen from the whole cortex rather than from the first 2,000 rows the fact
dump returned, so both arms are measured on genuinely wider records.

Both arms price the RECORD, not the whole call, and in the same direction:
the "before" is the `/api/facts` dump row (`service.cortex_dump`), which
carries an `entity_id` the served `memory_fact_get` record never has, and
neither arm includes the tool envelope — `{record, contenders}` plus
`correct_with` and the correction note on an aged fact. Read the percentage
as the claim and the absolute chars as a floor. Closing either gap needs a
live service bound to the bank, which this script deliberately does not
have.

## The cap, and why 600

Served entry `text` runs mean **1,180** chars, median 1,149, p90 1,794 over
the 120 entries the 15 queries returned. A 600-char cap therefore clips 88%
of hits on this bank — deliberately: these are consolidated notes, not
one-liners, and 600 chars (~150 tokens) is enough to judge a hit and usually
to act on it, with `memory_get` for the rest. `memory_recall` has capped its
supporting texts at 200 since 2026-07-10 for the same reason; search entries
are the primary answer rather than walk evidence, so they get the wider cap.

The default moved from 600 to 1,200 on 7 December 2026 (maintainer
decision): in long entries such as assistant replies the answer often
sits past the first 600, and an agent that does not follow `truncated:
true` with `memory_get` never sees it. The figures above describe the
600 cut this ledger measured; no native ledger has measured the new
default.

## `memory_recall` is the expensive one

A 3-hop `memory_recall` issues **35 `service.search` calls on average** and
up to **66** on a single question — one seed search plus one per entity
newly discovered on each hop (`run_recall` + `MechanicalController.next_queries`;
derived from the response's `entity_hop`, not instrumented). Two of the five
relational questions resolved no seed entity and cost 1 search each; the
other three cost 50, 58 and 66. The *response* is already lean by comparison
— 4,243 chars mean against 10,349 for the same walk with `verbose=True` —
because the recall caps landed on 2026-07-10 and in #186. The call
amplification is untouched here and is the obvious next lever.

## What this does **not** measure

- Ranking, `min_score`, or anything an accuracy number depends on. Every cut
  is a projection above `service.*`; the eval harness calls the service
  directly, pinned by
  `tests/test_agent_payload_budget.py::test_eval_harness_does_not_read_the_mcp_projection`.
- Real client tokenisation. `chars // 4` is the house approximation, not a
  tokeniser.
- Whether a clipped hit ever costs an answer. That needs an end-to-end run
  with an agent in the loop, and is not attempted here.
