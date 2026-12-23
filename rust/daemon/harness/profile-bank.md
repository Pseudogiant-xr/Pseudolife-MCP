# CPU profile of the Rust daemon and client

## Baseline on 19 December 2026

**This profile ran with cross-encoder reranking on. The product ships
with it off.** The driver set `memory.reranker.enabled: true`, and
the default is `false`. The search, recall and search concurrency
figures therefore do not describe a default install. Do not subtract
the reranking time to estimate one, because the recorded intervals
overlap. A measurement at the default setting is planned in
[#1533](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1533).

The maintainer accepted this engineering profile as an exception on
20 December 2026. It is not a registered benchmark claim. The eight
private-run figures checked by CI come from one run whose driver kept
only summaries. No raw samples exist to recompute those figures. CI
checks the document against the committed summary at
`rust/daemon/harness/profile-bank.json`, including two synthetic RSS
figures and the reranking setting. That check verifies transcription,
not the measurements.

With reranking on, eight concurrent searches completed
**0.729 searches/s**, almost the same as one (0.730). Their p95 rose
from 1.68 to 11.09 seconds. The outer search mutex accounted for most of
the additional time in the instrumented run. Reranking dominated the
work inside it.

The expectation was that inference, PostgreSQL and extraction would
dominate, leaving room to improve concurrency, memory and tail latency.
The first two depended on the operation. Reranking took 82% of mean
search time and 69% of recall time in this run, which had switched it
on. PostgreSQL first-response intervals accounted for 93% of the
session-start hook. The extractor was a fixed local stub, so the cost of
a real extractor remains unknown.

### What the reranking setting affects

Traced in the product source at `555d57079`:

- **Search and recall follow the setting.** Every figure in their rows
  and in the concurrency table was measured with reranking on, including
  the stages other than reranking.
- **The other timed operations never call the reranker**, at either
  setting: store, fact get and set, the session-start hook, both dream
  runs, the shim, the CLI commands and the number-text reads. Their
  figures still carry the other conditions below, and any indirect
  effect of the reranked calls around them was not measured.
- **Readiness does not wait for the reranker.** The daemon loads its
  model in the background at either setting.
- **The effect on memory is unknown.** The warm-up search after each
  start follows the setting, as do the searches in the workload. No RSS
  figure here, idle or peak, can be taken as the default's.

### Conditions and scope

The [aggregate measurements](profile-bank.json) cover a Linux dev
guest with eight virtual CPUs and 20 GiB of RAM, under the suite lease
with no competing suite or harness on either guest. The load averages
below include host activity. The last two runs saw high load, so avoid
attributing differences between them solely to the stub. Product and
client were release builds of `555d57079`, driver `18950b66d`, with
the managed `pseudolife-pg:18` image on isolated loopback and ONNX
Runtime 1.32.0 on CPU. The provisioned Qwen3-Embedding-0.6B graph was
1,241,005 bytes plus 2,383,106,304 bytes of external tensors. The
MS MARCO MiniLM-L6-v2 reranker graph was 91,011,230 bytes.

The restored private database held about 7,000 entries and 16,000 facts
in 410 MB. The artifact gives every table's row count before cleanup.
Sizes and counts describing the private bank are rounded to two
significant figures, with positive counts below 100 shown as “under
100” and empty tables as zero. Schema 62 was checked before startup.
Credentials were replaced or cleared. Client sessions and all six
coordination tables started empty, including the roster, messages,
events, leases, waiters and wakes. Hook timing therefore excludes the
cost of a populated board. The daemon used generated settings, with
reranking on and fixture-only dream eligibility. No archived settings
were loaded.

One untimed start initialized the template with the run's writer.
Each row below starts a new process with a fresh home on a separate
database clone. These are single starts with warm filesystem caches
possible. They exclude the first identity setup and any migration.
The lifetime high-water mark includes startup and is only an upper
bound on resident memory during the workload. The private run recorded
idle VmRSS and lifetime VmHWM. It did not sample workload RSS separately,
and no further private run was authorized. RSS is in millions of KiB. Load is the one-minute average at each end.
All five runs had reranking on, which is not the default.

| Run | Ready (s) | Idle RSS | Lifetime peak RSS | Load |
| --- | ---: | ---: | ---: | --- |
| Interleaved | 9.84 | 5.2 | 6.6 | 3.51 to 3.54 |
| Interleaved, timed stages | 10.53 | 5.2 | 6.3 | 3.54 to 5.47 |
| No claims | 9.78 | 5.2 | 5.4 | 5.47 to 4.54 |
| One claim | 9.95 | 5.2 | 5.6 | 4.54 to 10.92 |
| One claim, timed stages | 16.10 | 5.3 | 5.6 | 10.92 to 10.17 |

### Latency

Each row has 40 calls in milliseconds on the clean build. With 40
samples p95 is the 38th sorted observation. The maximum matters here,
especially for the fixed claim. The aggregate cannot identify the
cause of its 100-second outlier. Neither dream run needed a retry.
Search and recall ran with reranking on, which is not the default.

| Operation | Minimum | p50 | p95 | Maximum |
| --- | ---: | ---: | ---: | ---: |
| Store | 91.13 | 100.43 | 120.66 | 475.30 |
| Search, reranking on | 768.43 | 1497.74 | 1750.19 | 1882.80 |
| Recall, reranking on | 654.87 | 5694.55 | 20695.52 | 20906.47 |
| Fact set | 65.63 | 78.99 | 97.03 | 1722.65 |
| Fact get, reused session | 1.48 | 1.76 | 10.33 | 16.71 |
| Session-start hook | 729.33 | 773.48 | 911.45 | 1625.70 |
| Dream, no claims | 2312.67 | 2365.99 | 2410.99 | 2417.55 |
| Dream, one claim | 2345.90 | 2858.93 | 3702.16 | 100540.26 |
| Fact get, fresh session | 2.42 | 2.70 | 12.06 | 88.61 |
| Shim to first answer | 42.02 | 43.90 | 49.26 | 125.97 |
| --help | 3.25 | 3.30 | 3.34 | 3.35 |
| --version | 3.23 | 3.28 | 3.32 | 3.32 |
| briefing | 31.40 | 31.47 | 31.50 | 33.47 |

The fresh HTTP session added **0.95 ms** between medians on the same
fact read in a Python wire benchmark. This is a proxy for the cost of
session setup and teardown. Each exchange opens a TCP connection here.
The [shim](../../shim/src/upstream.rs) builds one HTTP client per
forwarded operation and can reuse connections within it. The exact
saving from reusing a session in the shim remains unmeasured. The shim row includes launch and
initialization but stops at the answer, before shutdown.

### Where the time went

Mean milliseconds per call in the separate instrumented run. JSON sums
input prefixing, parsing, restoration and the two output timers. A dash
means no interval was recorded. The [artifact](profile-bank.json) also
reports transaction waits and hold times. The intervals overlap.
Search and recall ran with reranking on, which is not the default.

| Operation | Total | Embed | Rerank | PostgreSQL | JSON | TX held |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| store | 114.390 | 92.845 | — | 2.238 | 0.020 | 2.343 |
| search, reranking on | 1402.743 | 14.615 | 1145.009 | 8.881 | 0.107 | 22.335 |
| recall, reranking on | 7162.578 | 140.952 | 4965.717 | 51.338 | 0.061 | 542.471 |
| fact_set | 85.343 | 53.581 | — | 25.660 | 0.035 | 29.883 |
| fact_get | 1.909 | — | — | 1.255 | 0.023 | 1.356 |
| hook | 872.004 | — | — | 814.110 | — | 848.009 |
| dream, one claim | 5802.677 | 2798.595 | — | 825.893 | 0.073 | 988.799 |

### Search concurrency

Reranking was on for every search here, which is not the default.
Each width ran 40 searches total over the same eight repeated queries.
The embedding cache was warm. No embedding calls were recorded during
these groups. Throughput and p95 are clean measurements. Lock columns
are mean milliseconds per call from the instrumented build.

| Clients, reranking on | Searches/s | p95 (ms) | Search wait | Search held | Writer wait | Writer held |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.730 | 1683.14 | 0.000 | 1367.496 | 0.001 | 1349.343 |
| 2 | 0.726 | 3368.91 | 1347.436 | 1368.146 | 0.001 | 1349.649 |
| 4 | 0.721 | 6438.60 | 3960.275 | 1378.425 | 0.000 | 1360.030 |
| 8 | 0.729 | 11085.55 | 8753.477 | 1393.829 | 0.230 | 1373.086 |

In [search_route.rs](../src/read/search_route.rs), `search_with_facts`
takes `search_guard` before the search and holds it through the cortex
block to keep access accrual and telemetry ordered. Ranking inside
that scope holds `ready.write` to serialize access and tier counters
with saves, including through cancellation. At eight clients the outer
wait averaged 8.75 seconds while the writer wait was 0.23 ms. Removing
the outer guard alone could move the queue to the writer.

Searches take both locks at either setting. How long they hold them at
the default, and so how much concurrent searches queue there, was not
measured.

### Preserving number text

On a fact read with one numeric metadata key, prefixing and restoring
keys took 0.0022 ms of 1.701 ms on average (0.13%). With 2,048 keys
the pair took **0.145 ms** of 3.629 ms (4.0%). Parsing itself took
0.0041 and 0.360 ms respectively. The clean p50s were 1.72 and
3.29 ms. The difference includes transferring and parsing more data.

### Next measurements

1. Measure search, recall and search concurrency with reranking off, the
   default ([#1533](https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues/1533)).
   The search and recall figures above cannot show what to improve there.
2. With reranking on, profile recall's repeated ranking and search's
   serialized ranking together. Check whether scoring can run outside
   both locks while keeping counter commits and telemetry ordered.
3. Trace the session-start hook's database requests. Compare a populated
   board with an empty one and count round trips before changing queries.
4. Repeat the fixed-claim tail and sample memory over time. Peak RSS
   alone cannot distinguish persistent allocations from startup peaks.
   Session reuse may help frequent small reads. The JSON share observed
   on fact reads gives little reason to prioritize changing number
   handling.

## Reproduce the synthetic workload

Use a Linux development guest with a local Docker engine, passwordless
`sudo` for Docker and `nsenter`, Python 3.11 or later, and the pinned
CPU model bundle and compatible ONNX Runtime already installed. Run
from the checkout root as an unprivileged user. Check space on the
build and Docker volumes before starting. On a shared host, check the
agent board for both guests before each heavy step, reserve a quiet
window and recheck the board. Wait for existing holders and stop if a
suite starts. Confirm the registered `full-suite@<name>` in the guest's
suite environment (`PSEUDOLIFE_SUITE_LEASE` takes precedence over
`full-suite.lease`, as described in [dev machines](../../../docs/dev/dev-machines.md)).
Export `GUEST_LEASE` with that exact value. Never infer it from a hostname.
Stop if the mapping is unknown. If the lease CLI is on the coordinating
machine, use the confirmed guest value there and wrap each remote
command instead. On the guest use Bash with the suite environment.
The wrapper resolves the suite directory and lease again at each step
and stops if the name no longer matches the confirmed registration.

```bash
set -euo pipefail
: "${GUEST_LEASE:?confirm the registered guest suite lease first}"
export GUEST_LEASE
check_step() { python3 rust/daemon/harness/profile_lease.py "$@"; }
python3 -m pytest rust/daemon/harness/test_profile_bank.py -q
check_step docker build -t pseudolife-pg:18 -f ops/Dockerfile.pg ops
check_step bash -c 'cd rust && exec cargo build --release --locked --bin pseudolife-daemon --bin pseudolife-stdio'
export MODELS=/absolute/path/to/provisioned/bundle
export ORT_DYLIB_PATH=/absolute/path/to/libonnxruntime.so
check_step env RUNS=8 bash rust/daemon/harness/profile_synthetic.sh
```

The bundle contains `embedding/` and `reranker/`. The launcher prints
a scratch directory followed by results for a first start and three
independent runs. Each run starts from a clone of the same initialized
database. Use a multiple of eight for `RUNS`. Eight checks the wiring.
The synthetic workload starts empty and grows through stores, so its
times do not estimate performance on a populated bank.

The launcher also switches reranking on, through the config that
`environment` in [profile_start.py](profile_start.py) writes. Its search,
recall, concurrency and memory results do not describe a default install
either. State the setting beside any figure taken from it.

PostgreSQL runs in a new container with networking disabled. The
unprivileged driver enters only that network namespace. It starts the
daemon, shim and fixed extractor stub on the same loopback interface.
The daemon gets a fresh home, a new bearer, a writer UUID shared by
the clones, offline CPU models and no inherited client configuration.
The launcher removes its container and anonymous volume on exit. It
leaves the per-run logs and numeric results in the scratch directory.
After an interrupted host session, verify removal of the specific
container and volume before repeating.

### Synthetic memory check

On the same class of Linux guest, driver `e9fbd4be8` with the original
release binaries sampled VmRSS every 100 ms during the eight-iteration
main workload, again with `memory.reranker.enabled: true`. The synthetic
clone started at 10,598,079 bytes with zero entries and facts, 11
relations, three metadata rows, one coordination event and one retrieval
event. All other tables were empty.
The maximum of 43 workload samples was **2,017,624 KiB**, compared with
1,944,276 KiB idle. Short peaks can fall between samples. This verifies
the sampler only. It cannot estimate the workload RSS of a populated
bank or of the default setting.

## Repeating the populated run with an authorized seed

Use only a separately authorized disposable seed on an isolated guest.
The synthetic launcher always starts empty. For a populated rerun use
its container setup, SQL helper and cell function in a private copy of
the launcher, with the changes below. Never point it at an existing
server. Use the same lease and board checks as above.

1. Use a fresh directory outside Git with mode 700, umask 077 and core
   dumps disabled. Verify that the guest has no scheduled backup or
   external crash collector and at least 8 GiB free on both volumes.
   Send all output, including errors and cell results, to files there.
   Record the new container ID and anonymous volume name immediately.
   Keep the container on `--network none`, with no published ports or
   persistent mounts. Verify only loopback is present before startup.
2. Before `cell prime`, validate the authorized plain SQL dump with
   `profile_bank_copy.dump_complete`. Create the no-login role
   `pseudolife_shadow` through the helper on `postgres`. Stream the
   decompressed dump to `psql -X -v ON_ERROR_STOP=1 --single-transaction
   -U pseudolife -p 15436 -d profile -f -` via `docker exec -i` on
   that container. Enable pipeline failure propagation. Refuse a schema
   version other than 62 or a table set different from the artifact.
   Record database size and all counts locally before cleanup.
3. In `profile`, execute the SQL returned by
   `profile_bank_copy.credential_sql(secrets.token_hex(32))` using a fresh
   in-process secret. Truncate `client_sessions` and all six
   `coordination_*` tables together. Remove the `coordination_bank_id`
   key from `meta`. Check that credential verification succeeded and
   the seven tables are empty. Stop on any error. Delete the disposable
   input files immediately after verification. Never load archived
   configuration, tokens or keys.
4. Set `RUNS=40`. Keep the generated config, stub, one writer and new
   home per cell. That config switches reranking on, as in the baseline,
   so report the setting with the results. Prime once, rename `profile`
   to `profile_template`, then create `profile` from that template before each cell. Drop only
   the disposable clone after its process exits. Run main, instrumented
   main, empty, claim and instrumented claim in order. Give each a
   distinct directory, passing the corresponding mode and binary
   directory separately. Keep the client unchanged. Record load before
   and after each cell. Use the current driver's `workload_max_kib`
   and `workload_samples` for workload memory.
5. On interruption, stop only the owned driver and children. Use the
   recorded container ID to remove that container and its anonymous
   volume, then verify both are absent by ID and volume name. Remove
   the private working directory, including logs and any remaining
   disposable inputs, and record deletion time and sizes privately.
   Repeat from a fresh seed only with authorization. Export only
   approved aggregate numbers, never rows, traces or error text.

## Samples for future runs

The driver now writes `samples.jsonl` beside each `result.json` in the
private scratch directory outside Git. Each line contains only numeric
fields. `operation` is the one-based position in `profile_bank.OPERATIONS`,
`width` is the client count, `iteration` is the zero-based query index,
and `milliseconds` is elapsed time. Parallel rows are grouped by worker.
The `search_wall` sample records the whole group's duration for throughput.
Use completed operations only. Discard interrupted files and exclude
operations with failures in the summary. Internal stage timers and RSS
are separate from these request timings. A private run's samples stay
private until the maintainer decides otherwise.

## Measurement boundaries

Each start runs from process launch to a successful health response
with a ready database, embedder and completed initialization, polled
every 25 ms. Idle RSS is sampled one second later. The high-water mark
includes startup and the workload. The driver probes fact get and set
before the measured loop. Each iteration interleaves a store, search,
recall, fact set and session-start hook. The generated config switches
reranking on for the searches and recalls. Only stores the daemon
accepted enter the store distribution. A filtered store gets a new random suffix, up to four attempts total. The result
records the filtered count.

The two dream runs come last, each on its own clone. Each iteration
stores a new fixture through MCP, then checks with an untimed pull that
it is next. Only the manual run with a limit of one is timed. The dream
source filter admits only fixture entries. The stub returns either no
claims or one fixed invented claim. The driver checks both the pull and
claim counts. Session reaping stays enabled. Closing an idle session
can trigger a background dream even when the periodic dream sweep is
off, so an accepted store alone does not prove a tick had work.
A tick gets at most four attempts. After a busy response the driver
waits one second and checks the same fixture again. After an empty
pull with the fixture still resident, or a run that pulled zero, it
stores a fresh fixture. Only a successful attempt contributes timing.
The driver reports retries separately from rejected stores.

If an operation fails, the driver omits its distribution, records the
phase, operation index, exit indicator and failure class, then continues
with other operations. The synthetic launcher reports a failed run with
a nonzero exit. An empty pull (19) prompts a check of the fixture source
in the resident stream. The fixture may be absent (21) or still present
but unavailable to the pull (22). A different first entry (20) and a
missing entry list (23) are distinct failures.

The client comparison alternates the order of two identical fact reads.
Both use fresh TCP connections per HTTP exchange. The fresh arm also
initializes an MCP session, sends the initialized notification and
deletes the session. The reused arm times only the tool exchange. Shim
latency starts before spawning the process and ends at the first fact
answer over stdio. CLI timings include process exit. The metadata test
varies numeric keys on a fact read without changing the requested slot.

Each concurrency level divides the same query sequence among its own
initialized sessions. Workers start together at a barrier and issue the
next call on completion. Throughput spans the first worker start through
the last reply, excluding setup and teardown. The driver reports mean,
minimum, nearest-rank p50 and p95, and maximum in milliseconds.

## Repeating the stage breakdown

Use a separate release build for attribution. Keep the client unchanged.
For each interval below, start a monotonic Rust `Instant` before the
first operation and emit elapsed nanoseconds and a constant stage name
on drop. Send only the timers to the daemon log alongside the driver's
`PROFILE` markers. Never include arguments, results or request bodies.

| Stage | Timed interval |
| --- | --- |
| Embedding and reranking | ONNX session calls in `embed.rs` and `read/rerank.rs`, including construction of inline inputs |
| PostgreSQL | In tokio-postgres 0.7.18, from construction of `Responses` to the first received message batch for each request |
| JSON input | In `http.rs` split `parse_body_json` into key prefixing, serde parsing and key restoration |
| JSON output | `success_result` in `mcp/envelope.rs` and serialization of the tool result into its RPC reply in `mcp/mod.rs` |
| Search order | Wait for `search_guard`, then its lifetime in `read/search_route.rs`, including the cortex block |
| Ranking writer | Wait for `ready.write`, then its lifetime through blocking ranking, moving the timer with the guard |
| Transactions | Wait for and lifetime of the two `TX` acquisitions in `txn.rs` |

The reranking interval exists only because the generated config switches
reranking on. At the default setting these workloads would record none.

Repeat the main and fixed-claim workloads on fresh clones. Sum each
stage between the start and end markers and divide by the number of
completed calls. At each search width the markers bracket the whole
group. Compare stage means to the corresponding instrumented mean,
keeping clean-build latency separate. Nested timers, parallel calls and
background work can overlap. A PostgreSQL timer includes queueing and
excludes draining later batches. These are elapsed intervals, not CPU
samples or additive portions of a request. Prefixing and restoration
measure work specific to preserving exact number text. They cannot
predict the result of switching off a serde feature.
