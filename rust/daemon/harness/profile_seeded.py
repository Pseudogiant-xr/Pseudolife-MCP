"""Profile the daemon on a synthetic bank of realistic size. See profile-bank.md.

    profile_seeded.py run --rerankers off,on,on,off --models DIR --runtime FILE
    profile_seeded.py summarize RESULTS --machine ROLE --out SUMMARY

Run it from a clean checkout on a Linux development guest. `run` prints its
results directory first and removes its container when it ends or is stopped.
"""
import argparse
from array import array
from collections import defaultdict
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid

from profile_bank import OPERATIONS, summary
from profile_seed import BOARD, SEED, Bank, load_sql, vector_parts
from profile_start import identity

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
sys.path.insert(0, str(REPO))
from tests import suite_lock  # noqa: E402

BINARIES = ("pseudolife-daemon", "pseudolife-stdio")
# The timers of an instrumented build. A raw row holds the one-based position.
TIMERS = ("embed", "embedwait", "rerank", "searchwait", "searchheld", "writewait", "writeheld", "rank", "cortex",
          "txwait", "txheld", "pg", "vocabulary", "seeds", "annotate", "neighbourwait", "neighbour", "queue",
          "register", "episodes", "briefing")
IMAGE = "pseudolife-pg:18"
LABEL = "pseudolife-profile"
PG = ["-p", "15436", "-U", "pseudolife"]
QUICK_SCALE = .02
DISK_FLOOR = 8 * 1024 ** 3
STARTED = "PROFILE "
# Contrasts for the session-start hook. "seeded" is the whole bank.
BANKS = {
    "seeded": "",
    "no-board": f"TRUNCATE {', '.join(BOARD)};",
    "no-episodes": "DELETE FROM episodes;",
}
# Rows the schema deletes with the entry they point at.
WITH_ENTRY = ("edge_evidence", "memory_traces")
COUNTS = r"""SELECT format('SELECT %L, count(*) FROM %I;', tablename, tablename)
FROM pg_tables WHERE schemaname='public' ORDER BY tablename \gexec
"""


def plan(rerankers, probe, quick=False):
    """Every timed cell in order. Uninstrumented cells come first."""
    cells = []

    def cell(mode, reranker, bank="seeded", timed=False):
        cells.append(dict(name=f"{len(cells) + 1:02}-{mode}-{reranker}-{bank}" + ("-stages" if timed else ""),
                          mode=mode, reranker=reranker, bank=bank, stages=timed))

    settings = list(dict.fromkeys(rerankers))
    for reranker in rerankers:
        cell("serving", reranker)
    for reranker, banks in zip(settings, (list(BANKS), list(BANKS)[::-1])):
        for bank in banks:
            cell("hook", reranker, bank)
    if probe:
        for reranker in settings:
            cell("serving", reranker, timed=True)
        for bank in BANKS:
            cell("hook", settings[0], bank, timed=True)
    for reranker in settings[:1] if quick else settings:
        cell("trace", reranker)
    return cells


def setting_list(text):
    values = text.split(",")
    if not values or set(values) - {"on", "off"}:
        raise argparse.ArgumentTypeError("expected a comma-separated list of on and off")
    return values


def vector_text(rows):
    """The unit mean of the given vectors, as pgvector reads it."""
    total = list(map(sum, zip(*rows)))
    length = math.sqrt(math.fsum(x * x for x in total))
    return "[" + ",".join([f"{x / length:.8g}" for x in total]) + "]"


class Vectors:
    """Vectors from the daemon's own embedder, kept on disk by text and model."""

    def __init__(self, binary, models, runtime, work):
        self.command = [str(binary)]
        self.config = work / "embedding.json"
        self.config.write_text("{}")
        self.env = dict(PATH="/usr/bin:/bin", HOME=str(work), ORT_DYLIB_PATH=str(runtime), HF_HUB_OFFLINE="1",
                        CUDA_VISIBLE_DEVICES="-1", PSEUDOLIFE_DAEMON_EMBED_PROBE="1",
                        PSEUDOLIFE_DAEMON_ONNX_DIR=str(models / "embedding"))
        self.identity = hashlib.sha256(json.dumps(self.ask([])["identities"], sort_keys=True).encode()).hexdigest()
        directory = Path.home() / ".cache" / "pseudolife-profile"
        directory.mkdir(parents=True, exist_ok=True)
        self.path = directory / f"{self.identity}.vectors"
        self.known = {}
        if self.path.exists():
            raw = self.path.read_bytes()
            size = 32 + 4096
            for at in range(0, len(raw) - size + 1, size):
                self.known[raw[at:at + 32]] = raw[at + 32:at + size]
            # An interrupted write leaves a partial record at the end.
            if len(raw) % size:
                os.truncate(self.path, len(raw) - len(raw) % size)

    def ask(self, texts):
        request = json.dumps({"config_path": str(self.config), "operations": [{"texts": texts}]})
        done = subprocess.run(self.command, input=request, env=self.env, capture_output=True, text=True)
        if done.returncode:
            raise SystemExit(f"The embedder failed: {done.stderr[-400:]}")
        return json.loads(done.stdout)

    @staticmethod
    def key(text):
        return hashlib.sha256(text.encode()).digest()

    def prepare(self, texts):
        missing = [text for text in texts if self.key(text) not in self.known]
        if missing:
            print(f"embedding {len(missing)} short texts", flush=True)
            rows = self.ask(missing)["operations"][0]["bits"]
            with open(self.path, "ab") as output:
                for text, bits in zip(missing, rows, strict=True):
                    row = array("I", bits).tobytes()
                    if len(row) != 4096:
                        raise SystemExit("The embedder did not return 1024 dimensions.")
                    self.known[self.key(text)] = row
                    output.write(self.key(text) + row)
        self.floats = {text: array("f", self.known[self.key(text)]) for text in texts}

    def __call__(self, parts):
        return vector_text([self.floats[part] for part in parts])


class Postgres:
    """A disposable server with no network. Nothing else can reach it."""

    def __init__(self):
        self.name = f"{LABEL}-{uuid.uuid4().hex}"
        self.id = None

    def start(self):
        # A stop waits until Docker has answered, so removal never races creation.
        stops = {signal.SIGINT, signal.SIGTERM, signal.SIGHUP}
        signal.pthread_sigmask(signal.SIG_BLOCK, stops)
        try:
            self.create()
        finally:
            signal.pthread_sigmask(signal.SIG_UNBLOCK, stops)

    def create(self):
        self.id = self.docker("run", "--pull", "never", "--network", "none", "--log-driver", "none", "-d",
                              "--label", LABEL, "--name", self.name, "--ulimit", "core=0:0", "--user", "999:999", "--cap-drop", "ALL",
                              "--security-opt", "no-new-privileges", "-e", "POSTGRES_HOST_AUTH_METHOD=trust",
                              "-e", "POSTGRES_USER=pseudolife", "-e", "POSTGRES_DB=profile", IMAGE,
                              "postgres", "-p", "15436", "-c", "listen_addresses=127.0.0.1").strip()

    @staticmethod
    def docker(*args, **kwargs):
        return subprocess.run(["sudo", "-n", "docker", *args], check=True, stdout=subprocess.PIPE,
                              text=True, **kwargs).stdout

    def ready(self):
        for _ in range(60):
            # The image's setup server listens on its socket only, so ask over TCP.
            if not subprocess.run(["sudo", "-n", "docker", "exec", self.id, "pg_isready", "-h", "127.0.0.1", *PG,
                                   "-d", "profile"], stdout=subprocess.DEVNULL).returncode:
                return
            time.sleep(1)
        raise SystemExit("PostgreSQL did not become ready.")

    def pid(self):
        return self.docker("inspect", "-f", "{{.State.Pid}}", self.id).strip()

    def sql(self, text, database="postgres"):
        return self.docker("exec", "-i", self.id, "psql", "-X", "-qAt", "-v", "ON_ERROR_STOP=1", *PG,
                           "-d", database, input=text)

    def load(self, lines):
        process = subprocess.Popen(["sudo", "-n", "docker", "exec", "-i", self.id, "psql", "-X", "-q", "-v",
                                    "ON_ERROR_STOP=1", *PG, "-d", "profile"], stdin=subprocess.PIPE,
                                   stdout=subprocess.DEVNULL, text=True, encoding="utf-8")
        try:
            process.stdin.writelines(lines)
            process.stdin.close()
        except BrokenPipeError:
            pass  # psql stopped at a failed statement and has printed it.
        if process.wait():
            raise SystemExit("Loading the synthetic bank failed.")

    def counts(self):
        return {table: int(count) for table, count in
                (line.split("|") for line in self.sql(COUNTS, "profile").split())}

    def commit_ms(self):
        """Mean time of a small durable commit, the disk's share of every write."""
        self.sql("CREATE TABLE commit_probe (i int);")
        took = self.sql("""DO $$ DECLARE t timestamptz := clock_timestamp(); BEGIN
            FOR i IN 1..500 LOOP INSERT INTO commit_probe VALUES (i); COMMIT; END LOOP;
            TRUNCATE commit_probe;
            INSERT INTO commit_probe VALUES (extract(epoch FROM clock_timestamp() - t) * 1e6 / 500); END $$;
            SELECT i FROM commit_probe;""")
        self.sql("DROP TABLE commit_probe;")
        return int(took) / 1000

    def trace_statements(self):
        self.sql("ALTER SYSTEM SET shared_preload_libraries = 'pg_stat_statements';")
        self.docker("restart", self.id)
        self.ready()

    def remove(self):
        """Remove the container by name, also when Docker created it but could not start it."""
        def found():
            return self.docker("ps", "-aq", "--filter", f"name=^{self.name}$").split()
        try:
            if found():
                self.docker("rm", "-fv", self.name)
            left = found()
        except (OSError, subprocess.SubprocessError):
            left = True
        if left:
            print(f"Cleanup is not confirmed. Check with: sudo docker rm -fv {self.name}", file=sys.stderr)


def cell_command(cell, args, server, directory, binaries):
    who = ["--setuid", str(os.getuid()), "--setgid", str(os.getgid())]
    return ["sudo", "-n", "nsenter", "-t", server.pid(), "-n", *who, "env", "-i", "PATH=/usr/bin:/bin",
            f"HOME={directory}", f"PROFILE_WRITER={args.writer}", sys.executable, "-B",
            str(HERE / "profile_start.py"), "--bin", str(binaries), "--models", str(args.models),
            "--runtime", str(args.runtime), "--runs", str(args.runs), "--mode", cell["mode"],
            "--reranker", cell["reranker"], "--container", server.id]


def stop_driver(process, record):
    """End the cell in under seven seconds. `lease` commands kill their child after ten."""
    for number, patience in ((signal.SIGTERM, 5.5), (signal.SIGKILL, 1)):
        try:
            started = record.read_text()
            pid = int(started.partition(" ")[0])
            if identity(pid) == started:
                os.kill(pid, number)
        except (OSError, ValueError):
            pass  # not started yet, or gone already
        try:
            process.wait(timeout=patience)
            return
        except subprocess.TimeoutExpired:
            continue


class CellFailed(SystemExit):
    """The cell's driver exited with an error. The message is the recorded reason."""


def run_cell(cell, args, server, root, binaries):
    directory = root / cell["name"]
    directory.mkdir()
    command = cell_command(cell, args, server, directory, binaries)
    with open(directory / "result.json", "wb") as output, open(directory / "driver.log", "wb") as errors:
        process = subprocess.Popen(command, cwd=directory, stdout=output, stderr=errors)
        try:
            code = process.wait()
        except BaseException:
            stop_driver(process, directory / "driver.pid")
            raise
    if code:
        said = (directory / "driver.log").read_text(errors="replace").strip().splitlines() or ["no message"]
        raise CellFailed(f"{cell['name']} failed with exit code {code}: {said[-1]}. See driver.log and daemon.log "
                         f"in {directory}.")
    return json.loads((directory / "result.json").read_text()), (directory / "daemon.log").read_text(errors="replace")


def rounded(count):
    """Two significant figures, as the committed counts are."""
    return count if count < 100 else round(count, 2 - len(str(count)))


def problems(cell, before, after, result, log, want):
    """Reasons to discard a cell, all fixed before any measured run."""
    found = []
    for table, count in want.items():
        if table in BOARD and cell["bank"] == "no-board" or table == "episodes" and cell["bank"] == "no-episodes":
            if before[table] > 1:
                found.append(f"{table} was not emptied")
        elif rounded(before[table]) != rounded(count):
            found.append(f"{table} started with {before[table]} rows, not {count}")
        lost = before[table] - after[table]
        evicted = log.count("capacity eviction true drop")
        if table == "entries":
            lost -= evicted
        # A default install at this size evicts one entry per store, and its links go with it.
        if table in WITH_ENTRY and evicted and lost <= before[table] / 100:
            continue
        if lost > 0:
            found.append(f"{table} lost {lost} rows")
    if after["dream_runs"] != before["dream_runs"] or "session reaper: idle sessions" in log:
        found.append("a session was reaped or a dream ran")
    # The daemon logs a failed side write or model call and still answers.
    if failed := re.search(r"^[^{\n]*\b(failed|falling back|disabling|skipped)\b", log, re.MULTILINE):
        found.append(f"the daemon reported: {failed[0][:100]}")
    found += [f"operation {OPERATIONS[operation - 1]} failed" for _, operation, _, _ in result.get("failures", ())]
    for key, value in result.items():
        if not isinstance(value, dict) or "reply" not in value:
            continue
        reply = value["reply"]
        if "served" in reply and reply["served"][0] < 8:
            found.append(f"{key} served fewer than eight entries")
        if key.startswith("recall") and not (reply["seeds"][0] and reply["edges"][1]):
            found.append(f"{key} named no entity in one reply or followed no link in any")
        if "bytes" in reply and reply["bytes"][0] < 1000:
            found.append(f"{key} returned almost nothing")
    return found


def stage_rows(log):
    """One numeric row per timer and marked block: a call, or all calls at one client count."""
    rows, current, block = {}, None, 0
    for line in log.splitlines():
        if line.startswith(STARTED):
            name = line[len(STARTED):]
            current = OPERATIONS.index(name) + 1 if name in OPERATIONS else None
            block += 1
        elif current and (timer := re.fullmatch(r"TIMER ([a-z_]+) (\d+)", line)):
            key = block, TIMERS.index(timer[1]) + 1
            row = rows.setdefault(key, dict(operation=current, block=block, timer=key[1], count=0, nanoseconds=0))
            row["count"] += 1
            row["nanoseconds"] += int(timer[2])
    return list(rows.values())


def stage_means(rows, result):
    """Mean milliseconds and intervals per call, for the operations that completed."""
    means = defaultdict(lambda: defaultdict(lambda: dict(ms=0, count=0)))
    for row in rows:
        operation = OPERATIONS[row["operation"] - 1]
        if operation not in result:
            continue
        entry = means[operation][TIMERS[row["timer"] - 1]]
        entry["ms"] += row["nanoseconds"] / 1e6 / result[operation]["n"]
        entry["count"] += row["count"] / result[operation]["n"]
    return means


def digest_of(directory):
    return hashlib.sha256((directory / "pseudolife-daemon").read_bytes()).hexdigest()


def record(manifest, root, cell, **fields):
    manifest["cells"].append(dict(cell, **fields))
    (root / "manifest.json").write_text(json.dumps(manifest, indent=1))


def run(args):
    if args.quick:
        return profile(args)
    locks = suite_lock.lock_dir(os.environ)
    # The lock below fills one slot. With more, a suite could run beside the measurement. A suite started
    # from another shell reads the file, so a variable set here does not replace it.
    setting = f"{suite_lock.SLOTS_ENV} or {locks / suite_lock.SLOTS_FILE}"
    try:
        slots = max(suite_lock.slot_count(environ, locks) for environ in (os.environ, {}))
    except ValueError as error:
        raise SystemExit(f"The number of full suites this machine allows cannot be read from {setting}: "
                         f"{error}") from None
    if slots > 1:
        raise SystemExit(f"{setting} lets {slots} full suites run at once here, so a measurement would not be "
                         "alone. Measure on a machine that allows one.")
    try:
        # A full suite that starts meanwhile queues on the same lock.
        held = suite_lock.acquire(locks, "fail", worktree="daemon profile")
    except suite_lock.SuiteLockBusy as busy:
        raise SystemExit(f"A full suite is running or queued here, so nothing was started: {busy}") from None
    try:
        profile(args)
    finally:
        suite_lock.release(held, record=False)


def profile(args):
    root = Path(tempfile.mkdtemp(prefix="quick-" if args.quick else "profile-", dir=args.results))
    print(f"results: {root}", flush=True)
    binaries = args.bin
    for directory in filter(None, (binaries, args.probe_bin)):
        for binary in BINARIES:
            if not (directory / binary).is_file():
                raise SystemExit(f"{directory / binary} is missing. Build it with: cd rust && cargo build --release "
                                 "--locked --bin pseudolife-daemon --bin pseudolife-stdio")
    if shutil.disk_usage(root).free < DISK_FLOOR:
        raise SystemExit("Less than 8 GiB is free. Free some space and run the command again.")
    git = ["git", "-C", str(REPO)]
    head = subprocess.run([*git, "rev-parse", "HEAD"], check=True, capture_output=True, text=True).stdout.strip()
    dirty = bool(subprocess.run([*git, "status", "--porcelain", "-uno"], check=True, capture_output=True).stdout)
    scale = QUICK_SCALE if args.quick else 1.0
    now = float(math.floor(time.time()))
    bank = Bank(SEED, now, scale)
    vectors = Vectors(binaries / "pseudolife-daemon", args.models, args.runtime, root)
    vectors.prepare(vector_parts())
    args.writer = "00000000-0000-4000-8000-000000001533"
    server = Postgres()
    try:
        # Printed first, so that even a killed run can be cleaned up by name.
        print(f"container: {server.name}", flush=True)
        server.start()
        server.ready()
        first = dict(name="00-first-start", mode="prime", reranker=args.rerankers[0])
        run_cell(first, args, server, root, binaries)
        server.load(load_sql(bank, vectors))
        # One start on the full bank, so no timed start does one-off work.
        run_cell(dict(first, name="00-seeded-start"), args, server, root, binaries)
        cells = plan(args.rerankers, args.probe_bin, args.quick)
        manifest = dict(quick=args.quick, commit=head, dirty=dirty, seed=SEED, now=now,
                        bank_sha256=Bank(SEED, 0.0, scale).digest(), model_sha256=vectors.identity,
                        rerankers=args.rerankers, runs=args.runs, rows=server.counts(),
                        bytes=int(server.sql("SELECT pg_database_size('profile');")),
                        binary_sha256=digest_of(binaries),
                        probe_sha256=digest_of(args.probe_bin) if args.probe_bin else None,
                        planned=[cell["name"] for cell in cells], cells=[])
        server.sql("ALTER DATABASE profile RENAME TO profile_template;")
        tracing = False
        for cell in cells:
            if cell["mode"] == "trace" and not tracing:
                server.trace_statements()
                tracing = True
            server.sql("CREATE DATABASE profile TEMPLATE profile_template;")
            if BANKS[cell["bank"]]:
                server.sql(BANKS[cell["bank"]] + "VACUUM ANALYZE;", "profile")
            server.sql("CHECKPOINT;")
            before = server.counts()
            commit = server.commit_ms()
            began = time.time()
            try:
                result, log = run_cell(cell, args, server, root, args.probe_bin if cell["stages"] else binaries)
            except CellFailed as failure:
                record(manifest, root, cell, commit_ms=commit, problems=[str(failure)], result={}, stage={})
                raise
            after = server.counts()
            faults = problems(cell, before, after, result, log, bank.want)
            record(manifest, root, cell, seconds=round(time.time() - began), commit_ms=commit, problems=faults,
                   result=result, stage=stage_means(stage_rows(log), result))
            print(f"{cell['name']}: {round(time.time() - began)} s, "
                  f"{'; '.join(faults) if faults else 'valid'}", flush=True)
            server.sql("DROP DATABASE profile;")
    finally:
        # A second signal must not interrupt the removal.
        for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            signal.signal(number, signal.SIG_IGN)
        server.remove()
    print(f"results: {root}/manifest.json", flush=True)
    if args.quick:
        print("Quick run. It checks the wiring and is not a measurement.")
    if any(cell["problems"] for cell in manifest["cells"]):
        raise SystemExit("At least one cell is not valid. See the problems in the manifest.")


def summarize(args):
    """Write a new summary and the raw samples it was made from."""
    if args.out.exists():
        raise SystemExit(f"{args.out} exists already and was left as it is. Give --out a new file name.")
    manifest = json.loads((args.results / "manifest.json").read_text())
    if manifest["quick"]:
        raise SystemExit("This is a quick run. It is not a measurement.")
    if [cell["name"] for cell in manifest["cells"]] != manifest["planned"]:
        raise SystemExit("The run stopped before its last cell. It is not a measurement.")
    if manifest["dirty"] or any(cell["problems"] for cell in manifest["cells"]):
        raise SystemExit("The run used an uncommitted checkout or has a cell that is not valid.")
    lines = []
    pooled = defaultdict(lambda: defaultdict(list))
    for index, cell in enumerate(manifest["cells"], 1):
        for line in (args.results / cell["name"] / "samples.jsonl").read_text().splitlines():
            row = json.loads(line)
            lines.append(json.dumps(dict(cell=index, **row)) + "\n")
            operation = OPERATIONS[row["operation"] - 1]
            if not cell["stages"] and cell["bank"] == "seeded" and cell["mode"] == "serving":
                pooled[cell["reranker"]][operation].append(row["milliseconds"])
        if cell["stages"]:
            timers = stage_rows((args.results / cell["name"] / "daemon.log").read_text(errors="replace"))
            cell["stage"] = stage_means(timers, cell["result"])
            lines += [json.dumps(dict(cell=index, **row)) + "\n" for row in timers]
    raw = "".join(lines).encode()
    digest = hashlib.sha256(raw).hexdigest()
    target = args.out.parent / f"eval-rows-{digest}.jsonl" if args.raw is None else args.raw / f"eval-rows-{digest}.jsonl"
    target.write_bytes(raw)
    manifest.update(machine=args.machine, board_lease="held from start to end, confirmed by the operator", raw_rows_sha256=digest, pooled={
        setting: {key: summary(values) for key, values in rows.items()} for setting, rows in pooled.items()})
    with open(args.out, "x", encoding="utf-8", newline="\n") as output:
        output.write(json.dumps(manifest, indent=1, sort_keys=True) + "\n")
    print(f"summary: {args.out}\nraw samples: {target}")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    runner = commands.add_parser("run")
    runner.add_argument("--rerankers", type=setting_list, required=True,
                        help="the reranker setting of each serving run in order, for example off,on,on,off")
    runner.add_argument("--models", type=Path, required=True)
    runner.add_argument("--runtime", type=Path, required=True)
    runner.add_argument("--bin", type=Path, default=REPO / "rust/target/release")
    runner.add_argument("--probe-bin", type=Path, help="a second, instrumented release build")
    runner.add_argument("--results", type=Path, default=Path.home())
    runner.add_argument("--quick", action="store_true", help="check the wiring on a small bank")
    writer = commands.add_parser("summarize")
    writer.add_argument("results", type=Path)
    writer.add_argument("--machine", required=True, help="the machine's role, never its name")
    writer.add_argument("--board-lease-confirmed", action="store_true", required=True,
                        help="you saw the board show your hold on the registered lease, unbroken from start to end")
    writer.add_argument("--out", type=Path, required=True, help="a file that does not exist yet")
    writer.add_argument("--raw", type=Path, help="directory for the raw samples (default: beside the summary)")
    args = parser.parse_args(argv)
    if args.command == "summarize":
        return summarize(args)
    # Fixed, like the seed: the new questions are distinct and name seeded entities at these values.
    args.runs = 8 if args.quick else 40
    for name in ("models", "runtime", "bin", "probe_bin", "results"):
        if getattr(args, name):
            setattr(args, name, getattr(args, name).resolve())
    for number in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, lambda *_: sys.exit(143))
    return run(args)


if __name__ == "__main__":
    main()
