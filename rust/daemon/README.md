# pseudolife-daemon (contract-first port)

The Rust port of the Pseudolife memory daemon, built contract-first: each
slice writes a short spec of the exact Python behaviour it must match, with
`file:line` sources, then proves it with a live differential harness against
the Python daemon on disposable banks, a mutant control, and two independent
reviews. It is not a release artifact: nothing installs or runs it yet.

| File | What it holds |
|---|---|
| `spec-w1a-foundation.md` | Configuration, route table and gate order, `/health`, the lazy init lifecycle, the storage constructor, stored principals (slice W1-A) |
| `spec.md` | `GET /api/search` (the 2026-10-09 spike), the MCP surface and tool argument binding |
| `spec-principals.md` | Durable principal service operations, snapshot races and identity refusal policy |
| `spec-http-static.md` | Root redirect, every committed Console asset, path containment, fallbacks and response headers |
| `spec-w3h-graph-store.md` | Entity, alias, relation and edge storage (first W3-H increment) |
| `spec-w3h-graph-read.md` | GraphStore subgraph and pure alias, suggestion, degree, inference and path helpers |
| `spec-http-body-limits.md` | Per-route wire limits, SessionEnd no-ops, agents view admission and error selection |
| `divergences/` | Everything the Rust daemon deliberately does not match yet, with the slice that owns each row: one file per entry, one directory per section (`divergences.md` explains the layout; `split_divergences.py --render` prints it as one document) |
| `harness/` | The differential harness, its goldens and helpers |

## Running it

The daemon needs `PSEUDOLIFE_MCP_DATABASE_URL` (it has no file mode) and
reads the Python daemon's environment and `<data dir>/config.yaml`. The
embedder resolves `embedding.model_name` from the existing local model or
Hub cache, or from the complete model root in `PSEUDOLIFE_DAEMON_ONNX_DIR`.
It validates `embedding.onnx_file_name` (default `onnx/model.onnx`) relative
to the Transformer module and reads the model's pooling/tokenizer metadata.
Missing artifacts refuse; it never downloads, exports or falls back to torch.
It uses the CPU provider through the ONNX Runtime library named by
`ORT_DYLIB_PATH`. `PSEUDOLIFE_DAEMON_STATIC_DIR` points at the Console build
and `PSEUDOLIFE_PLUGIN_DIR` at the plugin tree for `hooks_digest`.

## The harness

MCP tool argument binding was swept in process against the frozen Python
server's binder; that sweep left with the package, and the Rust binder's cases
are unit tests in `src/mcp/binding.rs`. The binding table
(`src/mcp/binding.json`) was generated from the frozen Python server by
`mcp_binding_table.py`, which left with the Python oracle too.

The coordination board's database tests (`board.boundary`) are documented in
[`harness/board/README.md`](harness/board/README.md).

```bash
python rust/daemon/harness/run.py golden --rust-bin <path to pseudolife-daemon> --only security-open security-closed --out results.json
```

It creates `pl_cf_w1a_*` databases on the bench PostgreSQL through the test
login (`~/.pseudolife-mcp/test-pg.env`; any other name is refused), starts the
daemon on a disposable home per scenario, compares every response with the
recording in `harness/goldens/` and exits non-zero on any difference. `--only`
names the scenarios; the docstring of `run.py` says what is compared and which
modes there are. `UNREPLAYED_SCENARIOS` in `rust/ci/inventory.py` lists the
scenarios no CI job runs. Their recordings may be out of date.
`harness/test_recorded_scenarios_ci.py` runs eleven scenarios in CI, all but one
also with a deliberate break it must notice; five of them (`db-lost`,
`lease-held` and three `session-*`) have no recording, hold their expected
values themselves and run with `run.py live --only <name>`.
`harness/test_queue_judges_ci.py` does the same for seven of the review-queue
judges' scenarios (`w2e.py live --only <name>`).
`run.py golden --record-candidate` re-records `run.py` goldens from the Rust
candidate through that same replay path (a dry run unless `--write`; see
[`rust/DEV.md`](../DEV.md)). The 42 w2e scenario recordings and `w2e.py
golden` were retired in December 2026 (#1378); the recordings remain in Git
history at `af79e5131`, and comments in the Rust tests that name a recording
as the source of their expected values refer to those files.
`gen_schema_sql.py --check` validates the native schema inputs.

Nothing the daemon ships lives in `harness/`. The files it embeds are product
source beside the code that uses them: the route table
(`src/routes/routes.json`), the Console knob table
(`src/config_io/config-knobs.json`) and the session-start texts
(`src/session_hook/`). CI fails when a shipped program is compiled from a file
in this folder or another that holds test or evaluation data
(`ops/codeql_depinfo.py`).

Dream cursor snapshots use `python rust/daemon/harness/dream_cursors.py golden
--rust-bin <dream-contract> --record-candidate [--write] [--only <scenario>]`.
The default dry run prints differences; `--write` records changed cases from
Rust with candidate provenance, refusing active mutants and invalid recordings.
Replay the result on Linux and Windows before committing an intentional change;
the shared snapshots retain response types and complete normalized database state.
The old Python live/record modes are retired. `dream_cursor_oracle.py --seed -`
is now only a SQL fixture loader, and `mutants` checks the committed goldens.

The principal-store extension reuses the disposable database guard, catalog
dumper and type-strict comparison. It runs service operations in the native
process, using synthetic credentials and `pl_cf_prn_*` banks, without loading
an embedder or exposing a diagnostic HTTP endpoint:

```bash
cargo build --manifest-path rust/Cargo.toml -p pseudolife-daemon --features principal-harness,mutants -j 3
python rust/daemon/harness/principals.py golden --rust-bin <binary> --out principals-golden.json
python rust/daemon/harness/principals.py mutants --rust-bin <binary> --out principals-mutants.json
# a deliberate change: a dry run first, then --write and review the golden diff
python rust/daemon/harness/principals.py golden --record-candidate --rust-bin <binary> --out principals-record.json
```

Each step is compared with the golden record at the same position: its case
label, its output and, after every database mutation, the catalog and all
durable rows; a mutant is caught when any step differs. The fixture creates
the `principals` table (and, in one adversarial step, `meta`) from the
daemon's own `schema.sql`, asks about the operator routes `http.rs` declares,
and writes invites with the SQL the native `invite` runs. The frozen Python
arm and its `live`, `oracle` and `--record` modes are retired. New
timestamps must fall inside the bank's database-clock write window, including
the invite TTL offset; unchanged timestamps retain their event identity.
The concurrent-redemption case verifies two blocked callers and exactly one
durable winner; only that case's validated winning hash becomes a symbol.
Nine clock, ownership and fixture-version controls guard the normalizer. Goldens contain outputs
and post-state, never bearer tokens, pairing codes or connection strings.
Only a preinstalled vector extension's verified initial version is fixture
metadata: extension names and namespaces remain exact, and changing its
version during an arm fails. The principal store never uses that extension.
The disposable admission control refuses six near-miss names before
connection setup and kills two permissive-prefix source mutants in isolated
module namespace, leaving the actual database guard unchanged.
The `principal-harness` feature is absent from the serving release build.

`--only json-float-shortest-ties` seeds three fixed DOUBLE PRECISION timestamps
and serves them with a small offline ONNX fixture. It requires `onnx` and the
Python ONNX backend dependencies. New JSON recordings retain exact number
tokens at key/index paths; declared free cells remain normalized. Goldens
recorded before this evidence was added need re-recording to check numeric
spelling. The `golden-float-token` mutant changes a decimal token without
changing its decoded binary64 value and must fail both live and golden replay.

`--only static-build static-paths static-missing static-root-link` exercises the static layer
without loading models: both daemons use an unreachable loopback DSN to
isolate asset serving from bank startup. Set `PL_HARNESS_SLICE=http`
for the HTTP slice's isolated database prefix. Static build and path goldens
are platform-specific because Python's MIME database and path resolution
differ between Windows and Linux. The six `static-*` source mutants check
redirects, CSP, containment, component boundaries, content types and exact JSON file bytes.
Golden replay gets WebP/Markdown MIME/cache expectations from the local Python
MIME database; headers and file bytes are still compared exactly. Directory indexes
and SPA fallbacks apply the same resolved-path containment check as direct requests.

The existing `trust-bind` scenario requires a debug `--features mutants` binary.
Its configured non-loopback host still passes through each daemon's original
bind guard; only the fixture listener is overridden to `127.0.0.1`. The
harness checks the binary capability before creating banks or starting it.
Release builds cannot enable this listener override.

The schema startup boundary has a separate mode in the same harness:

```bash
python rust/daemon/harness/schema_ci.py --out schema-parity.json
```

It builds the daemon's native storage test executable, compares fresh and
historical banks from `schema_history.json` after each open/restart, checks
future/malformed-version refusal without durable writes, and catches five
compiled source mutants. It reuses the harness's disposable database and full
catalog/row helpers, with `pl_cf_pgs_` fixture names. CI supplies its existing
isolated test login. No embedding model is loaded by these storage cells.
`src/storage/schema.sql` holds the base DDL. `src/storage/schema_plan.json`
holds the ordered migrations, schema version and embedding dimension.
`gen_schema_sql.py --check` checks the version header, final version stamp,
DDL and refusal-message embedding dimensions and derived `schema_meta.rs`
against the plan. The generation and executor tests share `PLAN_SHA256` in
`harness/gen_schema_sql.py`. Update that pin alongside intentional changes
to the DDL or plan.
The same run compares Rust post-state with the committed oracle captures in
`harness/goldens/schema-startup.json`, using the existing golden catalog
digests and full row values. New relation times must first fit their own arm's
captured constructor window; existing row times remain exact.

To derive the Rust metadata after editing the native inputs, run:

```bash
python rust/daemon/harness/gen_schema_sql.py
python rust/daemon/harness/gen_schema_sql.py --check
```

For a deliberate change that moves the startup golden, use the isolated test
login and run `python rust/daemon/harness/schema_ci.py --record-candidate
--out <scratch>/schema.json`, review the differences, then rerun with
`--write` (`harness/candidate_record.py`).

The graph-store boundary uses the same disposable-bank and state helpers:

```bash
cargo build --manifest-path rust/Cargo.toml --bin graph-contract --features graph-harness,mutants -j 3
python rust/daemon/harness/graph_store.py golden --candidate <graph-contract>
python rust/daemon/harness/graph_store.py golden --candidate <graph-contract> --record-candidate
python rust/daemon/harness/graph_store.py mutants --candidate <graph-contract> --out graph-mutants.json
```

It compares every response and all bank state after each operation. Clocks
are checked in each arm's operation window and keep their change identity;
stored REAL responses use PostgreSQL's text-format spelling like Psycopg.
Goldens retain all-row and sequence digests; catalogs must remain unchanged
within each arm. Guarded SQL fixtures and the committed schema plan seed the bank
without the Python package. The fixture
binary is available only with `graph-harness`; it has no model or HTTP server.
These are store APIs for subsequent services, not installed graph routes.

`graph_store.py` also accepts `--row read` in golden and mutants modes.
It exercises the native graph storage and pure graph functions;
`test_graph_read_compare.py` checks the narrow ordering/path/provenance rules.
Subgraph path choice remains exact because it selects returned nodes and edges.

`graph_store.py golden --record-candidate` records the Rust candidate through
the replay's clock, catalog and structural checks, using `candidate_record.py`.
It reports changes without writing unless `--write` is given, records candidate
provenance, and refuses a selected mutant or failed observation. Use scratch
copies for recording checks; one golden serves both platforms. On a different
database locale, the last nine read cells compare full state with an independent
SQL fixture and select the inverse relation using PostgreSQL's local ordering;
all other response fields and the structural comparator remain unchanged.

`run.py embedding --reference <raw historical report> --rust-bin <binary>
--model <existing model> --out <file>` compares fresh Rust CPU observations
with the report's recorded torch and ONNX observations. Use the model and
corpus settings that produced the report, including `--ranking-banks <dir>`
if the capture included the 78 replicated-eval bank dumps. Vectors compare
exactly by default. Use `--model-root <dir>` when the recorded model files
are now at a different local path. `--accepted-fp32` uses the artifact-specific bounds in
`spec-embedding.md` and keeps exact token, cache and rank comparisons.
Ranks are scored in numpy float32 (normalize, then matrix times query), the
Python consumer's arithmetic without torch.
An unavailable arm still fails unless the declared Qwen ONNX
`position_ids` exception applies. `--fixture --golden
harness/goldens/embedding-fixture.json` compares the native pipeline against
the committed vectors using locally generated mixed-sign graphs and catches
eight compiled mutants. The mean and last-token profiles exercise padding,
pooling, tokenization and cache behavior. The last-token graph also consumes
attention-mask, token-type and position inputs.

Run `cargo test -p pseudolife-daemon --bin pseudolife-daemon
config_io::tests::record_config_knobs -- --exact` from `rust/` to compare
native defaults, coercion and YAML reads and writes with the Console knob
table, `src/config_io/config-knobs.json`. Review the diff first. For a
deliberate update, run the same test with `PL_CONFIG_KNOBS_WRITE=1` in its
environment outside CI and Nextest, then review the table's diff and update
its hash in `harness/test_config_knobs_golden.py`.
`harness/gen_config_knobs.py --rust-test-bin <test executable>` runs the
comparison with a prebuilt test binary.

The resident startup seam reuses the same storage test executable:

```bash
python rust/daemon/harness/startup_ci.py --out startup-parity.json
```

It compares complete entry, episode and identity snapshots, the canonical
rows as startup reads them, and whole database state after hydration/restart. The separate clock cell
uses the existing tiny CPU ONNX fixture to drive the actual native service:
loaded stores survive a malformed late clock, the next init retries only the
clock, and healthy calls skip reseeding. Required loader failures still
abandon all stores. Nine source mutants cover these boundaries, including
an abandoned writer transaction before seating. No real model is downloaded.
The fixture requires the pinned ONNX packages used by the embedding CI row.
CI reuses the schema step's selected executable with `--no-build`.
`StartupState.clock_state()` exposes the high-water input and pending flag
atomically; W2-E must not tick until the pending flag is false.

### Random bank operations

`src/dream/random_bank_tests.rs` runs random sequences of stores, corrections,
forgets, merges, dreams and undos against a real bank, with failed statements,
lost COMMIT answers, cancelled and overlapping calls and restarts between them.
After each step it compares the resident copy and a fresh start with a small
model of what the guide promises (`random_bank_model_tests.rs`). CI runs a few fixed
seeds. After a change to a write path or to the undo of a dream, run more:

```bash
python rust/daemon/harness/random_bank.py --seeds 1000..100000 --seconds 1800
```

A seed always gives the same sequence, so `--seeds 1234..1235` runs one again.
Only where a cancelled call stops, and which of two overlapping calls comes
first, can differ with the speed of the machine; run such a seed a few times.
A difference is shortened to the fewest steps that still show it. `known #<n>`
is a fault with an open issue, matched by its exact steps and rows in
`known()`; `NEW` fails the run. Replay a new one through ordinary tool calls
before you file it: the model can be wrong too. A fix of a listed issue takes
its entry out of `witnesses()` and `known()`; until then the run says that the
entry does not show any more.
