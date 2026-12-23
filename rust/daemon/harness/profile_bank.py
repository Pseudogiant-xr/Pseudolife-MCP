"""Linux CPU workload for an isolated disposable daemon. See profile-bank.md."""
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from enum import IntEnum
import http.client
import json
import math
import os
import signal
import subprocess
import threading
import time
import uuid

from mcp_wire import PROTOCOL, Session, sse_data

PORT = 18736
SLOT = {"entity": "Synthetic fixture", "attribute": "revision"}
QUERIES = ("database migration", "release checks", "session recovery", "test suite",
           "configuration", "memory retrieval", "client startup", "background work")


OPERATIONS = ("store", "search", "recall", "fact_set", "hook", "dream", "fact_get",
              "fresh", "shim", "--help", "--version", "briefing", "keys_1", "keys_2048",
              "search_1", "search_2", "search_4", "search_8", "open", "ready", "session", "search_wall",
              # Appended, so the positions in earlier sample files keep their meaning.
              "recall_new", "search_new_1", "search_new_2", "search_new_4", "search_new_8",
              "search_new_wall", "hook_project")
SOURCE = "profile-fixture"


class SchemaMismatch(Exception):
    pass


class DaemonExit(Exception):
    pass


class NoPending(Exception):
    pass


class ClaimMismatch(Exception):
    pass


class ExtractorFailure(Exception):
    pass


class Filtered(Exception):
    pass


class TickFault(IntEnum):
    MISSING = 11
    OVER_LIMIT = 12
    INVALID = 13
    BUSY = 14
    WRITE = 15
    ACK = 16
    REFUSED = 17
    EVENTS = 18
    EMPTY_BEFORE = 19
    WRONG_ENTRY = 20
    ABSENT = 21
    INELIGIBLE = 22
    NO_LIST = 23


class TickFailure(Exception):
    def __init__(self, fault):
        self.fault = TickFault(fault)


def report(phase, operation, code, kind):
    with open("failure", "w", encoding="ascii", newline="\n") as output:
        print(phase, operation, code, kind, file=output)


@contextmanager
def step(phase, operation, emit=report):
    """Only constants cross the diagnostic boundary, never exception contents."""
    index = OPERATIONS.index(operation) + 1
    if type(phase) is not int or phase not in range(1, 10):
        raise ValueError("unknown phase")
    try:
        yield
    except Exception as error:
        classes = (TimeoutError, OSError, ValueError, SchemaMismatch, DaemonExit,
                   NoPending, ClaimMismatch, ExtractorFailure, Filtered)
        kind = next((i for i, cls in enumerate(classes, 2) if isinstance(error, cls)), 1)
        if isinstance(error, TickFailure):
            kind = int(error.fault)
        emit(phase, index, 1, kind)
        raise


def store_fixture(store, query):
    text = f"{query} fixture {uuid.uuid4().hex}"
    return_value = store({"source": SOURCE, "text": text})
    if return_value.get("stored") is not True:
        raise Filtered()
    return text


def validate_tick(tick, claim):
    if tick.get("skipped") == "dream_in_progress":
        raise TickFailure(TickFault.BUSY)
    if tick.get("acknowledgement_failed"):
        raise TickFailure(TickFault.ACK)
    if "error" in tick:
        raise TickFailure(TickFault.REFUSED)
    if tick.get("hold_phase") == "write":
        raise TickFailure(TickFault.WRITE)
    if tick.get("events_pass_failed"):
        raise TickFailure(TickFault.EVENTS)
    if tick.get("extractor_failed"):
        raise ExtractorFailure()
    count = tick.get("pulled")
    if count is None:
        raise TickFailure(TickFault.MISSING)
    if type(count) is not int or count < 0:
        raise TickFailure(TickFault.INVALID)
    if count > 1:
        raise TickFailure(TickFault.OVER_LIMIT)
    if count == 0:
        raise NoPending()
    if tick.get("claims") != int(claim):
        raise ClaimMismatch()


def summary(values):
    ordered = sorted(values)
    return dict(n=len(values), mean=math.fsum(values) / len(values), low=ordered[0],
                p50=ordered[(len(values) - 1) // 2],
                p95=ordered[math.ceil(.95 * len(values)) - 1], high=ordered[-1])


def checked(reply):
    result = reply.get("result")
    if not isinstance(result, dict) or result.get("isError") or "error" in reply:
        raise ValueError("tool failed")
    data = result.get("structuredContent", {})
    if "error" in data:
        raise ValueError("tool failed")
    return data


def indices(n, width, lane):
    return range(lane, n, width)


def elapsed(start):
    return (time.perf_counter_ns() - start) / 1e6


def session():
    return closing(Session(PORT, os.environ["PSEUDOLIFE_MCP_TOKEN"]))


def call(client, name, args):
    response = client.tool("memory_" + name, args)
    reply = json.loads(sse_data(response)[0])
    if name == "dream" and args["action"] == "run":
        data = reply.get("result", {}).get("structuredContent", {})
        if "error" in data:
            validate_tick(data, False)
    return checked(reply)


def hook(i, project=None):
    query = f"session_id=profile-{i}&source=startup"
    if project:
        query = f"session_id=profile-{project}-{i}&source=startup&project={project}"
    with closing(http.client.HTTPConnection("127.0.0.1", PORT, timeout=120)) as conn:
        conn.request("GET", "/api/hook/session-start?" + query,
                     headers={"Authorization": "Bearer " + os.environ["PSEUDOLIFE_MCP_TOKEN"]})
        response = conn.getresponse()
        body = response.read()
        # The daemon answers 200 with the policy text alone when registration fails.
        if response.status != 200 or b"Session episode: " not in body:
            raise ValueError("hook failed")
        return {"bytes": len(body)}


def shim_first(binary, timeout=120):
    # The Linux driver probes the shim on the main thread, before parallel work.
    def expired(*_):
        raise TimeoutError()

    start = time.perf_counter_ns()
    proc = subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    previous = signal.signal(signal.SIGALRM, expired)
    try:
        signal.setitimer(signal.ITIMER_REAL, timeout)

        def send(method, params, number=None):
            request = dict(jsonrpc="2.0", method=method, params=params)
            if number is not None:
                request["id"] = number
            proc.stdin.write(json.dumps(request).encode() + b"\n")
            proc.stdin.flush()
            if number is not None:
                while True:
                    reply = json.loads(proc.stdout.readline())
                    if reply.get("id") == number:
                        return checked(reply)

        send("initialize", dict(protocolVersion=PROTOCOL, capabilities={},
                                clientInfo=dict(name="profile", version="1")), 1)
        send("notifications/initialized", {})
        send("tools/call", dict(name="memory_fact_get", arguments=SLOT), 2)
        duration = elapsed(start)
        proc.stdin.close()
        if proc.wait(timeout=30):
            raise ValueError("shim failed")
        return duration
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)
        proc.stdin.close()
        proc.stdout.close()


def write_samples(output, key, values, width=1, lane=0):
    operation = OPERATIONS.index(key) + 1
    for index, duration in enumerate(values):
        row = dict(operation=operation, width=width, iteration=index * width + lane,
                   milliseconds=float(duration))
        print(json.dumps(row, allow_nan=False), file=output)


def shape(key, value):
    """Sizes of a reply, so an operation that found nothing cannot pass as fast."""
    if key.startswith("search"):
        return {"served": len(value.get("entries", ()))}
    if key.startswith("recall"):
        sizes = {part: len(value.get(part, ())) for part in ("seeds", "entities", "edges", "texts")}
        # A recall that reaches its time budget returns what it has.
        return dict(sizes, cut=int(value.get("truncated", False)))
    return value if key.startswith("hook") else {}


def spread(shapes):
    """The smallest, mean and largest size of each part over all replies."""
    columns = {part: [row[part] for row in shapes] for part in shapes[0]} if shapes else {}
    return {part: [min(sizes), math.fsum(sizes) / len(sizes), max(sizes)] for part, sizes in columns.items()}


def parallel(n, width, output, name="search", queries=QUERIES):
    barrier = threading.Barrier(width, timeout=120)

    def worker(lane):
        with session() as client:
            barrier.wait()
            start = time.perf_counter_ns()
            durations = []
            served = []
            for i in indices(n, width, lane):
                before = time.perf_counter_ns()
                reply = call(client, "search", {"query": queries[i % len(queries)]})
                durations.append(elapsed(before))
                served.append(reply)
            return start, time.perf_counter_ns(), durations, served

    with ThreadPoolExecutor(width) as pool:
        rows = list(pool.map(worker, range(width)))
    wall = max(row[1] for row in rows) - min(row[0] for row in rows)
    for lane, row in enumerate(rows):
        write_samples(output, f"{name}_{width}", row[2], width, lane)
    write_samples(output, f"{name}_wall", [wall / 1e6], width)
    return dict(**summary([v for row in rows for v in row[2]]), qps=n*1e9/wall,
                reply=spread([shape("search", reply) for row in rows for reply in row[3]]))


def mark(name):
    # Private instrumented builds emit only numeric counters between these markers.
    with open("daemon.log", "ab") as log:
        log.write(f"\nPROFILE {name}\n".encode())


def check_pull(client, text, emit):
    pending = call(client, "dream", {"action": "pull", "limit": 1})
    entries = pending.get("entries")
    if not isinstance(entries, list):
        raise TickFailure(TickFault.NO_LIST)
    if entries:
        if entries[0].get("text") != text:
            raise TickFailure(TickFault.WRONG_ENTRY)
        return
    # A zero-length pull alone cannot tell whether the resident still exists.
    emit(7, OPERATIONS.index("dream") + 1, 1, int(TickFault.EMPTY_BEFORE))
    recent = call(client, "recent", {"sources": [SOURCE], "n": 2**32, "verbose": True})
    if any(row["text"] == text for row in recent["entries"]):
        raise TickFailure(TickFault.INELIGIBLE)
    raise TickFailure(TickFault.ABSENT)


def dream_sample(client, fixture, claim, emit):
    """Retry a tick taken by the session reaper. Never time fixture preparation."""
    text = None
    for retry in range(4):
        if text is None:
            text = fixture()
        diagnostics = []
        try:
            check_pull(client, text, lambda *args: diagnostics.append(args))
            mark("dream")
            start = time.perf_counter_ns()
            tick = call(client, "dream", {"action": "run", "limit": 1})
            duration = elapsed(start)
            validate_tick(tick, claim)
            return duration, retry
        except (NoPending, TickFailure) as error:
            fault = getattr(error, "fault", None)
            if retry == 3 or fault not in (None, TickFault.INELIGIBLE, TickFault.BUSY):
                for fields in diagnostics:
                    emit(*fields)
                raise
            mark("discard")
            if fault == TickFault.BUSY:
                # The other dream may still hold the fixture. Check it again.
                time.sleep(1)
            else:
                text = None


def workload(n, binary, claim, output, dreams=False, serving=None):
    """`serving` maps groups of first-time questions to their texts and leaves out the client rows."""
    samples = defaultdict(list)
    shapes = defaultdict(list)
    failed = set()
    failures = []
    rejected = 0
    repeats = 0
    result = {}

    def record(*fields):
        failures.append(fields)
        failed.add(OPERATIONS[fields[1] - 1])

    @contextmanager
    def attempt(key, phase=7):
        try:
            with step(phase, key, record):
                yield
        except Exception:
            # step recorded the failure. Discard this operation's partial sample.
            if key not in failed:
                raise
        finally:
            mark("end")

    def measure(key, func, *args, **kwargs):
        if key in failed:
            return
        with attempt(key):
            mark(key)
            start = time.perf_counter_ns()
            value = func(*args, **kwargs)
            duration = elapsed(start)
            if key == "shim":
                duration = value
            elif key.startswith("keys_"):
                checked(json.loads(sse_data(value)[0]))
            samples[key].append(duration)
            if serving:
                shapes[key].append(shape(key, value))

    def fresh():
        with session() as client:
            call(client, "fact_get", SLOT)

    def fixture(client, query):
        nonlocal rejected
        for _ in range(4):
            if not dreams:
                mark("store")
            start = time.perf_counter_ns()
            try:
                text = store_fixture(lambda args: call(client, "store", args), query)
            except Filtered:
                rejected += 1
                mark("end")
                continue
            if not dreams:
                samples["store"].append(elapsed(start))
            return text
        raise Filtered()

    with step(7, "session"):
        connection = session()
    with connection as client:
        for i in range(n):
            query = QUERIES[i % len(QUERIES)]
            if dreams:
                if "dream" in failed:
                    break
                with attempt("dream"):
                    duration, retries = dream_sample(
                        client, lambda: fixture(client, query), claim, record)
                    samples["dream"].append(duration)
                    repeats += retries
                continue
            if "store" not in failed:
                with attempt("store"):
                    fixture(client, query)
            measure("search", call, client, "search", {"query": query})
            measure("recall", call, client, "recall", {"query": query})
            measure("fact_set", call, client, "fact_set", dict(SLOT, value=str(i)))
            measure("hook", hook, i)
            if serving:
                measure("fact_get", call, client, "fact_get", SLOT)
                measure("recall_new", call, client, "recall", {"query": serving["recall"][i]})
                continue
            if i % 2:
                measure("fresh", fresh)
            measure("fact_get", call, client, "fact_get", SLOT)
            if not i % 2:
                measure("fresh", fresh)
            measure("shim", shim_first, binary)
            for arg in ("--help", "--version", "briefing"):
                measure(arg, subprocess.run, [binary, arg], check=True,
                        stdout=subprocess.DEVNULL, timeout=60)
        # Numeric MCP metadata changes the request size without changing the read.
        for size in (() if dreams or serving else (1, 2048)):
            params = {"name": "memory_fact_get", "arguments": SLOT,
                      "_meta": {f"sample{k}": k + .25 for k in range(size)}}
            for _ in range(n):
                measure(f"keys_{size}", client.call, "tools/call", params)
    for key, values in samples.items():
        if key not in failed:
            write_samples(output, key, values)
            result[key] = summary(values)
            if any(shapes[key]):
                result[key]["reply"] = spread(shapes[key])
    for width in (() if dreams else (1, 2, 4, 8)):
        key = f"search_{width}"
        with attempt(key, 8):
            mark(key)
            result[key] = parallel(n, width, output)
    for width in ((1, 2, 4, 8) if serving else ()):
        key = f"search_new_{width}"
        with attempt(key, 8):
            mark(key)
            result[key] = parallel(n, width, output, "search_new", serving[f"search_{width}"])
    return dict(result, filtered=rejected, repeats=repeats, failures=failures)


def hooks(n, output):
    """Session starts alone, as the plugin sends them with and without a project."""
    samples = defaultdict(list)
    shapes = defaultdict(list)
    failures = []
    for i in range(n):
        for key, project in (("hook", None), ("hook_project", "fixture-project")):
            with step(9, key, lambda *fields: failures.append(fields)):
                mark(key)
                start = time.perf_counter_ns()
                value = hook(i, project)
                samples[key].append(elapsed(start))
                mark("end")
                shapes[key].append(shape(key, value))
    result = {}
    for key, values in samples.items():
        write_samples(output, key, values)
        result[key] = dict(summary(values), reply=spread(shapes[key]))
    return dict(result, failures=failures)
