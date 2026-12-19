# CPU profile of the Rust daemon and client

## Reproduce the synthetic workload

Use a Linux development guest with a local Docker engine, passwordless
`sudo` for Docker and `nsenter`, Python 3.11 or later, and the pinned
CPU model bundle and compatible ONNX Runtime already installed. Run
from the checkout root as an unprivileged user. Check space on the
build and Docker volumes before starting.

```sh
python3 -m pytest rust/daemon/harness/test_profile_bank.py -q
docker build -t pseudolife-pg:18 -f ops/Dockerfile.pg ops
(cd rust && cargo build --release --locked --bin pseudolife-daemon --bin pseudolife-stdio)
export MODELS=/absolute/path/to/provisioned/bundle
export ORT_DYLIB_PATH=/absolute/path/to/libonnxruntime.so
RUNS=8 bash rust/daemon/harness/profile_synthetic.sh
```

The bundle contains `embedding/` and `reranker/`. The launcher prints
a scratch directory followed by results for a first start and three
independent runs. Each run starts from a clone of the same initialized
database. Use a multiple of eight for `RUNS`. Eight checks the wiring.
The synthetic workload starts empty and grows through stores, so its
times do not estimate performance on a populated bank.

PostgreSQL runs in a new container with networking disabled. The
unprivileged driver enters only that network namespace. It starts the
daemon, shim and fixed extractor stub on the same loopback interface.
The daemon gets a fresh home, a new bearer, a writer UUID shared by
the clones, offline CPU models and no inherited client configuration.
The launcher removes its container and anonymous volume on exit. It
leaves the per-run logs and numeric results in the scratch directory.
After an interrupted host session, verify removal of the specific
container and volume before repeating.

## Measurement boundaries

Each start runs from process launch to a successful health response
with a ready database, embedder and completed initialization, polled
every 25 ms. Idle RSS is sampled one second later. The high-water mark
includes startup and the workload. The driver probes fact get and set
before the measured loop. Each iteration interleaves a store, search,
recall, fact set and session-start hook. Only stores the daemon accepted enter the store distribution. A filtered
store gets a new random suffix, up to four attempts total. The result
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
