# CPU profile of the Rust daemon and client

## Baseline on 19 December 2026

**This profile ran with cross-encoder reranking on. The product ships
with it off.** The driver set `memory.reranker.enabled: true`, and
the default is `false`. The search, recall and search concurrency
figures therefore do not describe a default install. Do not subtract
the reranking time to estimate one, because the recorded intervals
overlap. The default setting was measured on 23 December 2026, on a
synthetic bank. See [Default settings on a synthetic bank of realistic
size](#default-settings-on-a-synthetic-bank-of-realistic-size).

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

Searches take both locks at either setting. This profile did not measure
how long they hold them at the default. The run of 23 December did, on a
synthetic bank, and searches queue on the outer lock there too. See
[Search](#search).

### Preserving number text

On a fact read with one numeric metadata key, prefixing and restoring
keys took 0.0022 ms of 1.701 ms on average (0.13%). With 2,048 keys
the pair took **0.145 ms** of 3.629 ms (4.0%). Parsing itself took
0.0041 and 0.360 ms respectively. The clean p50s were 1.72 and
3.29 ms. The difference includes transferring and parsing more data.

### Next measurements

1. Done on 23 December 2026 on a synthetic bank: search, recall and
   search concurrency with reranking off, the default. See
   [Default settings on a synthetic bank of realistic
   size](#default-settings-on-a-synthetic-bank-of-realistic-size). The
   search and recall figures above cannot show what to improve there.
2. With reranking on, profile recall's repeated ranking and search's
   serialized ranking together. Check whether scoring can run outside
   both locks while keeping counter commits and telemetry ordered.
3. Done in the same run, with a populated board: the session-start
   hook's statements, requests and transactions. Its time was measured
   without board rows too. See [Session start](#session-start). Still
   open is the wait for the disk at each commit, which was not timed on
   its own.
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

## Default settings on a synthetic bank of realistic size

This profile answers what a default install costs at the size of the bank
measured on 19 December 2026. Reranking is off by default, and that
profile had it on. Everything here is synthetic, so anyone can repeat it
before and after a change. The method, from "The bank" on, was committed
before the measured runs started.

### Questions

1. What do searches cost at the default, alone and with 2, 4 and 8
   clients? Do they queue, for how long, and on which lock?
2. What does a session start cost with an empty board and with a full one?
   How many database requests does it make, and which statements take the
   time?
3. What does recall cost at the default, and how much of it is ranking,
   neighbourhood lookup and database time?
4. What do the same three cost with reranking on?

### Answers, 23 December 2026

"Cached" and "repeated" questions are the eight the driver repeats, whose
embeddings are kept. New questions are the normal case.

1. **Searches queue at the default.** One client gets 3.8 to 3.9 searches/s
   with new questions and 6.2 to 6.3 with cached ones. Eight clients
   together get no more. The wait is on the outer search lock.
2. **The board does not affect a session start. The number of episodes
   does.** Every new session writes every episode row again, each in its
   own transaction. That took 0.74 s here while the disk was fast and
   3.3 s once it had slowed down.
3. **A default recall takes 4.0 s at the median for a new question and
   3.4 s for a repeated one.** The parts of the mean differ:

   | Part of a default recall | New question | Repeated question |
   | --- | ---: | ---: |
   | Matching entity names against the hits | 29% | 53% |
   | Ranking | 29% | 28% |
   | Embedding | 19% | 3% |
   | Neighbourhood lookups | 16% | 10% |

   Database time is spread over several parts and was not isolated. The
   one traced question, a repeated one, loaded all entities, aliases and
   links three times per recall.
4. **Reranking makes a search 3.3 times as long for a new question and
   4.4 times for a cached one**, at the median with one client. It adds
   2.9 s and 2.7 s to a median recall.

The [summary](../../../evals/results/daemon-profile-seeded-20261223.json)
holds the measured figures below. Its raw samples have the SHA-256
`1ccf2b2ca41544ac78d4a0691627c6a2904f373d261a2aae35fa3c7794fe3afe`. The
lease checks and the backup are from the private log of the run.

**Conditions.** A Linux dev box with 8 virtual CPUs and 20 GiB of memory,
CPU inference with ONNX Runtime 1.32.0, and release builds. The driver was
`99d930fc6`, and the product code was that of `3c68a411d`. The bank held 7,000
entries, 16,000 facts, 1,100 episodes and 150,000 board events in 334 MB.
The driver has changed since in what it checks, records and refuses, in
its options and in how it stops a run. Nothing that is timed has changed.

All runs took place in one window of 95 minutes on 23 December 2026 under
the machine's suite lease. The other two dev machines were idle. The board
showed the same hold at 49 checks two minutes apart. All 17 runs were
valid. The one-minute load average, which counts the whole host, was
between 2.6 and 7.0 at the start or end of a run. The runs without timers
had all ended before a nightly backup of other guests on the same host
began. The backup overlapped the reranking-on run with timers, the session
starts with timers and the traces.

**Figures from the overlapped reranking-on run** are the reranking-on lock
waits, the reranking-on parts of a recall and the reranker's own time. The
maintainer accepted them with this label. That run's means were above
those of the two reranking-on runs without timers by this much, which
includes the cost of the timers:

| Operation | Above the runs without timers |
| --- | ---: |
| Search with cached questions, and recall | 3 to 5% |
| Search with new questions | 3 to 10% |
| Fact set, store | 10%, 11% |
| Session start | 27% |

No store, fact or session-start figure below comes from that run. The
reranking-off run with timers ended before the backup. Its means were
within 2% of its runs without timers for searches, recalls, stores and
fact sets, and 6% above them for session starts. Fact gets take about 2 ms
and were 25% above. No fact get figure comes from a run with timers.

The summary also holds start-up times and memory. They are not results:
the daemon reads its counters table at start-up, and that table was empty.

"Pooled" figures cover both runs of a setting, 80 calls. p95 is the 76th
of them in order.

#### Search

| Clients | Question | Off: searches/s | Off: p50, p95 (ms) | Off: wait (ms) | On: searches/s | On: p50, p95 (ms) | On: wait (ms) |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | cached | 6.26, 6.19 | 160, 175 | 0 | 1.41, 1.43 | 709, 740 | 0 |
| 2 | cached | 6.37, 6.27 | 314, 333 | 156 | 1.42, 1.42 | 1,409, 1,461 | 716 |
| 4 | cached | 6.23, 6.11 | 645, 676 | 456 | 1.41, 1.43 | 2,806, 2,897 | 2,102 |
| 8 | cached | 6.29, 6.21 | 1,270, 1,320 | 1,011 | 1.42, 1.41 | 5,630, 5,765 | 4,681 |
| 1 | new | 3.83, 3.86 | 258, 276 | 0 | 1.21, 1.17 | 838, 899 | 0 |
| 2 | new | 3.76, 3.89 | 516, 601 | 250 | 1.19, 1.19 | 1,681, 1,758 | 865 |
| 4 | new | 3.85, 3.86 | 1,036, 1,060 | 744 | 1.19, 1.19 | 3,359, 3,441 | 2,627 |
| 8 | new | 3.74, 3.86 | 2,074, 2,305 | 1,640 | 1.17, 1.20 | 6,726, 6,944 | 5,831 |

Searches/s are the two runs. p50 and p95 are pooled. The wait is the mean
wait for the outer search lock in the run with timers, which for reranking
on overlapped the backup.

With eight clients at the default, p95 is 7.6 times that of one client for
a cached question and 8.3 times for a new one. The wait for the writer
lock behind the search lock was under 0.1 ms at every width. A default
search held the search lock for 159 ms, of which ranking took 143 ms. A
new question held it for 261 ms, because its embedding (97 ms) runs inside
the lock.

#### Session start

Pooled p50 in the mixed workload was 745 ms at both settings (p95 779 ms
off, 774 ms on). Session starts run on their own took this long, in
milliseconds, 40 calls each:

| Bank | Off: p50, p95 | On: p50, p95 |
| --- | ---: | ---: |
| Whole bank | 3,272, 3,425 | 3,282, 3,492 |
| Without board rows | 3,168, 3,484 | 3,272, 3,911 |
| Without episode history | 88, 180 | 36, 60 |

- Without episode history the difference between the settings is the disk.
  A small commit took 2.81 ms before the reranking-off run and 0.43 ms
  before the reranking-on run. The hook does not use the reranker.
- The trace of a session start shows no board table. It names
  `client_sessions`, `edge_proposals`, `entities`, `entity_aliases`,
  `entity_proposals`, `episodes` and `meta`. No statement in either trace
  names a board table, for any operation or for the idle daemon.
- In the mixed workload with timers, the episode write took 98.6% of the
  mean at the default. One session start sent 5,622 database requests in
  1,124 transactions, five requests for each. Without episode history it
  was 218 requests in 44 transactions, for the sessions the run itself had
  opened.
- The episode statements themselves need little time. In the trace run
  PostgreSQL spent 20 ms executing the statements of one session start,
  including those the idle daemon sends too. Its counters leave out the
  wait for the disk at each commit.
- The disk had two speeds. The 500 small commits before a run averaged
  0.39 to 0.56 ms each before twelve runs and 2.56 to 2.81 ms before the
  other five. Both speeds also show inside one run. With the whole bank
  and reranking off the fastest of the 40 calls took 717 ms and the median
  3,272 ms. What makes this disk slow down was not investigated.
- The project name that the plugin sends made no clear difference with the
  whole bank (p50 3,273 ms against 3,272 ms at the default).

#### Recall

| Question | Off: p50, p95 (ms) | On: p50, p95 (ms) |
| --- | ---: | ---: |
| Eight repeated questions | 3,406, 4,375 | 6,146, 7,084 |
| New questions | 3,998, 5,681 | 6,912, 11,843 |

No recall reached its time budget. Mean milliseconds per recall in the runs
with timers, where the reranking-on run overlapped the backup:

| Part | Off, repeated | Off, new | On, repeated | On, new |
| --- | ---: | ---: | ---: | ---: |
| Whole recall | 3,603 | 3,383 | 6,446 | 6,327 |
| Matching names against hits | 1,908 | 983 | 1,984 | 1,005 |
| Ranking, reranker included | 994 | 977 | 3,723 | 3,797 |
| Reranker | 0 | 0 | 2,624 | 2,733 |
| Neighbourhood lookups | 350 | 529 | 370 | 567 |
| Embedding | 105 | 639 | 98 | 688 |
| Loading all names | 103 | 103 | 111 | 110 |
| Checking facts at the end | 110 | 109 | 116 | 116 |
| Waiting for the first reply to each database request | 29 | 26 | 24 | 28 |

The last row overlaps the others and is not all database time, because the
timer stops at the first reply. In the trace of one repeated question
PostgreSQL spent 44 ms executing the statements of a recall. Nearly all of
it was three loads each of all entities, all aliases and all links.
Recalls of new questions were not traced. The time to transfer and decode
those rows was not measured on its own. A recall ran about seven searches.
Half of the new questions name an entity, which skips the match against
the hits and explains its lower mean.

#### Other operations

Pooled p50 and p95 at the default were 99 and 129 ms for a store, 75 and
91 ms for a fact set, and 1.9 and 2.1 ms for a fact get. With reranking on
they were 100 and 120 ms, 76 and 91 ms, and 1.9 and 2.2 ms.

#### Against the 19 December profile

Both had reranking on. The synthetic bank has the rounded row counts of the
private bank before its clean-up. The 19 December runs then had no board
rows and no client sessions, and these had 150,000 and 21,000. The older
figures are from [profile-bank.json](profile-bank.json). The reranker's
mean time in this run overlapped the backup.

| Figure | 19 December | 23 December |
| --- | ---: | ---: |
| Search p50 (ms) | 1,498 | 711 |
| Searches/s, one client | 0.73 | 1.41, 1.43 |
| p95 with eight clients (ms) | 11,086 | 5,765 |
| Mean reranker time in a search (ms) | 1,145 | 553 |
| Recall p50, p95 (ms) | 5,695, 20,696 | 6,146, 7,084 |
| Session start p50 (ms) | 773 | 745 |
| Store p50 (ms) | 100 | 100 |

The synthetic bank is cheaper to rerank, and its recall tail is far
shorter. The reason was not tested. The content differs, and so do the
day and the build. Do not read these figures as
the cost on a real bank. Use them to compare a change on the same
synthetic bank.

#### Not measured

Store and fact writes under parallel load, searches during dreams, a real
extractor, client start-up, the CLI and anything on a GPU.

### The bank

[profile_seed.py](profile_seed.py) generates every row from a seed. The
only facts it takes from a real bank are the rounded row counts in
[profile-bank.json](profile-bank.json). Every table with a number there is
filled to that number. Three tables listed only as "under 100" get 50 rows
each, because a search scans the document chunks, the board lists leases
and dream slots need their runs. These stay as the daemon's first start
leaves them: counters, principals, principal activity, rejected bearers,
Console sessions and sign-in codes, passkeys and their two companion
tables, lease waiters and reinstatement decisions. The trace runs below
show which tables each operation touches, so an unfilled table that an
operation reads is visible in the results.

The bank matches row counts and not the shape of real content. These are
choices, not measurements:

- An entry has 1 to 12 sentences on one of 40 topics (86 to 1,213
  characters, median 628). One in five is superseded.
- An entry, lesson or document chunk names at most two entities.
- A few entities carry most mentions, facts and links. The weight of the
  entity at position *i* is *i* to the power of -0.7.
- About 70% of facts are current. A slot has at most three replaced
  values, all newer than the 30-day purge.
- A row's vector is the unit mean of real vectors. The daemon's embedder
  encodes 637 short texts (topics, sentence patterns and name words), and
  each row averages the ones it is made of. The full text of a row is
  never encoded, which keeps the preparation short. A mean sits closer to
  other rows than a true embedding does, so more rows pass the relevance
  floors. That adds little work. Entries are cut to the top few before
  their floor, and document chunks have none. The fact block sorts every
  fact over its floor. The `cortex` timer below includes that sort, so the
  results show the most it can cost.

The default bank capacity was 5,250 entries when these runs were made, so
at 7,000 entries each store also evicted one. Since the default went to
10,000, a default install no longer does that at this size.

Times are offsets from the moment of loading, inside every retention
window, so the daemon's own pruning has nothing to remove. All sessions
are closed and all entries are already dreamed. The session reaper
therefore has nothing to close at the start. A session the workload opens
goes idle after 30 minutes, which is longer than a run should last.

### Workload

The driver starts PostgreSQL in a container without a network, starts the
daemon once on an empty database, loads the bank and starts the daemon
once more. Every run then starts a new process on a new copy of that
database. All other settings are the shipped defaults, with these
exceptions. Dreams, judges, update checks, stall notices and outgoing
endpoints are off, and only the driver's own entries may be dreamed. Each
result holds the configuration as written, and the differences the
daemon's configuration dump shows from its defaults. The dump leaves some
settings out. Before each run the driver also times 500 small
commits, because a write waits for the disk once per transaction.

A serving run repeats one loop 40 times: store, search, recall, fact set,
session start, fact get, and a recall with a question the daemon has not
seen. The search and the first recall cycle through the driver's eight
queries, as on 19 December. It then runs 40 searches at each of 1, 2, 4
and 8 clients with those eight queries, whose embeddings are cached, and
40 more at each width with new questions, which have to be embedded. New
questions are the normal case for a person asking something. Half of them
name an entity.

A recall checks a budget of 20 seconds (`memory.recall.time_budget_seconds`)
between the steps of its walk. Past it, the recall starts no new step,
finishes the current one and returns what it has, so it can take longer
than 20 seconds. Each recall row reports the share of its calls whose walk
was cut. Their time is not the cost of a complete walk.

Serving runs go off, on, on, off, so that drift during the window shows as
a difference between the two runs of one setting. Session starts alone
follow, with the whole bank, without board rows and without episode
history. Each repeats with a project name, which the plugin sends too. The
mean time in each stage comes from a separate instrumented build. The last
runs record tables and statements from PostgreSQL's own counters, eight
calls per operation. The daemon also refreshes accounts and saves counters
on its own, so the trace first records 35 seconds without calls. A
statement seen there is marked unresolved wherever it appears, because the
counters do not show who sent it. A daemon statement that did not occur in
those 35 seconds would be credited to the operation.

### Runs that do not count

The driver marks a run as not valid, and the summary refuses it, when:

- a filled table starts at the wrong size or loses rows, apart from the
  entries evicted by stores and the links deleted with them;
- the reaper closes a session or a dream runs;
- the daemon logs anything as failed, skipped, disabled or falling back,
  such as a side write or the reranker;
- an operation fails, a session start returns no session episode, a search serves fewer than eight entries, a recall
  names no entity, no recall in its group follows a link, or a session
  start returns less than 1,000 bytes.

The summary also refuses a run that stopped before its last planned cell.
A run on a small bank (`--quick`) carries a mark that the summary refuses.
The generator is not changed after the measured runs to bring a figure
closer to the 19 December profile. Any gap is reported as it is.

### Timers

Apply these to a private copy and build it separately, as in "Repeating
the stage breakdown". Print each as `TIMER <name> <nanoseconds>` on a line
of its own.

| Name | Timed interval |
| --- | --- |
| `embed`, `rerank` | The two ONNX session calls |
| `embedwait` | Wait for the embedder's own lock |
| `searchwait`, `searchheld` | Wait for `search_guard`, then its lifetime, in the search route and in recall's searches |
| `writewait`, `writeheld` | Wait for the writer lock before ranking, then its lifetime |
| `rank` | `search::rank`, including reranking |
| `cortex` | The fact block of a search |
| `txwait`, `txheld` | Wait for and lifetime of the transaction lock |
| `pg` | From sending a database request to its first reply. The count is the number of requests, where preparing a statement is a request of its own |
| `vocabulary`, `seeds`, `annotate` | Recall's load of all names, its match of names against the hits, and its fact check at the end |
| `neighbourwait`, `neighbour` | Wait for the writer lock before one neighbourhood lookup, then the lookup |
| `queue`, `register`, `episodes`, `briefing` | The session start's queue counts, its registration, the episode write inside that, and the briefing |

Intervals overlap, so they do not add up to the total.

### Run it

The prerequisites, the lease and the board checks are those of "Reproduce
the synthetic workload", up to and including the image and release build.
Commit first, because the summary refuses an uncommitted checkout. Then
hold the registered lease for the whole run, on the machine that has the
lease CLI and the board. `lease run` waits for the lease, holds it and
releases it when the command ends. Do not add `check_step` here, because it
would find the lease held. On the guest itself:

```bash
pseudolife-mcp lease run "$GUEST_LEASE" --expect 100m -- \
    python3 rust/daemon/harness/profile_seeded.py run \
    --rerankers off,on,on,off --models "$MODELS" --runtime "$ORT_DYLIB_PATH"
```

From a coordinating machine, put the guest's command after `--` as an
`ssh -tt` command. Without a terminal a stop would not reach the guest.
Holding the lease for the whole run is the operator's job, and the
summary's lease line is the operator's own statement. The driver also
takes the guest's own full-suite lock until its cleanup ends. It refuses
to start while a suite is running or queued there, or if the guest lets
more than one suite run at once. A suite that starts later waits.

**Known limit.** The driver reads the number of suites the guest allows
only once, at the start. If that setting is lowered while a second suite
still runs, or raised during a measurement, a suite can run beside it. Do
not change the setting around a measurement.

The first line names the results directory. Add `--probe-bin DIR` for the
stage timers. `--quick` checks the wiring on a small bank in a few minutes
and needs no quiet window. Most entities its questions name are not in the
small bank. The seed and the number of calls are fixed. With other values a
question meant to be new could repeat, or name an entity that is not in the
bank. The short vectors are kept under `~/.cache/pseudolife-profile` and
reused. `--rerankers off` alone gives a shorter before and after comparison
at the default.

Stopping the command stops the daemon and removes the container and its
volume, without waiting for calls in flight. If removal cannot be
confirmed, it says so with the container's name. That name is also printed
before the container starts, for a run that was killed outright. A failed
run is recorded with its reason. When only an operation in it failed, the
command goes on with the next run and exits with an error at the end. When
the run's driver itself ended with an error, as it does for a failed
session start in a run of session starts alone, the command stops there. After a lost host session, list leftovers with
`sudo docker ps -a --filter label=pseudolife-profile`.

`profile_seeded.py summarize RESULTS --machine "Linux dev box"
--board-lease-confirmed --out FILE` writes the summary and one numeric
JSONL file, named by its SHA-256. FILE must be new, so no earlier summary
is replaced. The JSONL file holds every timed call, and for the
instrumented runs the count and nanoseconds of each timer per call. Calls
in parallel share one row per timer. `operation` and `timer` are one-based positions in
`profile_bank.OPERATIONS` and `profile_seeded.TIMERS`, and `cell` is the
position in the summary's list. The trace counts are in the summary itself. The summary is committed. The samples stay out of the tree and
are attached to the next product release, as [evals/README.md](../../../evals/README.md)
describes.

**Known limit.** A second summary of the same run in the same folder
writes the same JSONL file again. If that write breaks off, the file is
damaged, and the first summary's SHA-256 no longer matches it. Give each
summary a folder of its own. To repair the file, summarise RESULTS again
with a new FILE.
