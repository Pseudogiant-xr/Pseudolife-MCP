"""Start the CPU profile in the disposable PostgreSQL network namespace."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import subprocess
import sys
import threading
import time
import uuid

from profile_bank import (PORT, SLOT, SOURCE, DaemonExit, call, elapsed, hooks, session, step, workload,
                          write_samples)
from profile_bank_copy import offline_config
from profile_seed import new_queries
import profile_trace

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from rust.harness_support.readiness import is_ready, read_health, stages_done  # noqa: E402


class Extractor(BaseHTTPRequestHandler):
    """Return only invented data. Never log the request or its body."""

    def log_message(self, *args):
        pass

    def do_POST(self):
        self.rfile.read(int(self.headers["Content-Length"]))
        claims = [{"entity": "Fixture kettle", "attribute": "colour",
                   "value": "green", "source": 1}] if self.server.claim else []
        content = json.dumps(dict(claims=claims, events=[], relations=[]))
        body = json.dumps({"choices": [{"message": {"content": content}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def environment(root, models, runtime, reranker):
    data = root / "data"
    data.mkdir(mode=0o700)
    config = offline_config({"memory": {"reranker": {"enabled": reranker == "on"}}})
    config["memory"]["dream"]["eligible_sources"] = [SOURCE]
    config["updates"].update(unattended_clients=False, unattended_daemon=False)
    (data / "config.yaml").write_text(json.dumps(config))
    return dict(PATH="/usr/bin:/bin", HOME=str(root), TMPDIR=str(root),
                CUDA_VISIBLE_DEVICES="-1", HF_HUB_OFFLINE="1", ORT_DYLIB_PATH=str(runtime),
                PSEUDOLIFE_DREAM_BASE_URL="http://127.0.0.1:18737/v1",
                PSEUDOLIFE_DREAM_MODEL="stub-model",
                PSEUDOLIFE_MCP_DATA_DIR=str(data), PSEUDOLIFE_RELEASE_CHECK="0",
                PSEUDOLIFE_DAEMON_ONNX_DIR=str(models / "embedding"),
                PSEUDOLIFE_DAEMON_RERANK_DIR=str(models / "reranker"),
                PSEUDOLIFE_MCP_DATABASE_URL="postgresql://pseudolife@127.0.0.1:15436/profile",
                PSEUDOLIFE_MCP_DAEMON_URL=f"http://127.0.0.1:{PORT}",
                PSEUDOLIFE_MCP_HOST="127.0.0.1", PSEUDOLIFE_MCP_PORT=str(PORT),
                PSEUDOLIFE_WRITER_ID=os.environ.get("PROFILE_WRITER", str(uuid.uuid4())),
                PSEUDOLIFE_MCP_TOKEN=secrets.token_hex(32))


def config_changes(binary, env):
    """What the daemon's own configuration dump shows as different from its defaults.

    The dump leaves some settings out. The result holds the written file too."""
    def dump(directory):
        output = subprocess.run([binary], env=dict(env, PSEUDOLIFE_DAEMON_DUMP_CONFIG="1",
                                                   PSEUDOLIFE_MCP_DATA_DIR=str(directory)),
                                check=True, capture_output=True, timeout=60).stdout
        return json.loads(output)

    def flat(value, path=""):
        if isinstance(value, dict) and value:
            for key, inner in value.items():
                yield from flat(inner, f"{path}.{key}".strip("."))
        else:
            yield path, value

    empty = Path(env["HOME"]) / "defaults"
    empty.mkdir()
    default, used = dict(flat(dump(empty))), dict(flat(dump(env["PSEUDOLIFE_MCP_DATA_DIR"])))
    return {key: used.get(key) for key in sorted(default.keys() | used.keys())
            if default.get(key) != used.get(key)}


def load_average():
    return [float(value) for value in Path("/proc/loadavg").read_text().split()[:3]]


CHILDREN = []


def stop_now(number, _):
    """Leave within five seconds. Unwinding would first wait for every client's remaining calls."""
    for other in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(other, signal.SIG_IGN)
    for child in CHILDREN:
        child.terminate()
        try:
            child.wait(timeout=4)
        except subprocess.TimeoutExpired:
            child.kill()
    os._exit(128 + number)


def identity(pid):
    """The PID and its start time, as the kernel gives them. Another process can reuse the PID alone."""
    # The command name before the last ")" may hold spaces. The start time is field 22 of the whole line.
    return f"{pid} {Path(f'/proc/{pid}/stat').read_text().rpartition(')')[2].split()[19]}"


def memory(pid, field):
    status = Path(f"/proc/{pid}/status").read_text()
    return int(status.split(field + ":")[1].split()[0])


def sample_rss(pid, stop):
    samples = []
    while not stop.wait(.1):
        samples.append(memory(pid, "VmRSS"))
    return samples


def run(args):
    import resource

    if os.getuid() == 0 or socket.if_nameindex() != [(1, "lo")]:
        raise RuntimeError("requires an unprivileged user and only loopback")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    os.umask(0o077)
    for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, stop_now)
    root = Path.cwd()
    (root / "driver.pid").write_text(identity(os.getpid()))
    env = environment(root, args.models, args.runtime, args.reranker)
    before = load_average()
    changes = config_changes(args.bin / "pseudolife-daemon", env)
    os.environ.clear()
    os.environ.update(env)
    with (HTTPServer(("127.0.0.1", 18737), Extractor) as stub,
          open("daemon.log", "ab") as log, open("samples.jsonl", "x", encoding="ascii") as output):
        stub.claim = args.mode == "claim"
        threading.Thread(target=stub.serve_forever, daemon=True).start()
        start = time.perf_counter_ns()
        with step(3, "open"):
            # The kernel stops the daemon if this driver is killed outright.
            daemon = subprocess.Popen(["/usr/bin/setpriv", "--pdeathsig", "TERM", args.bin / "pseudolife-daemon"],
                                      stdout=log, stderr=log)
            CHILDREN.append(daemon)
        try:
            with step(4, "ready"):
                while elapsed(start) < 300000 and daemon.poll() is None:
                    try:
                        status, body = read_health(env["PSEUDOLIFE_MCP_DAEMON_URL"], 2)
                        if (is_ready(status, body) and stages_done(body, ("init",))
                                and "embedder" in body and body.get("db") == "ok"):
                            break
                    except OSError:
                        pass
                    time.sleep(.025)
                else:
                    if daemon.poll() is not None:
                        raise DaemonExit()
                    raise TimeoutError()
            result = dict(reranker=args.reranker, mode=args.mode, runs=args.runs, load_before=before,
                          config=json.loads((root / "data/config.yaml").read_text()), config_changes=changes,
                          ready_ms=elapsed(start))
            write_samples(output, "ready", [result["ready_ms"]])
            time.sleep(1)
            result["idle_kib"] = memory(daemon.pid, "VmRSS")
            if args.mode == "trace":
                result["trace"] = profile_trace.run(args.container)
            elif args.mode != "prime":
                with step(5, "session"):
                    probe = session()
                with probe as client:
                    with step(5, "fact_get"):
                        call(client, "fact_get", SLOT)
                    with step(6, "fact_set"):
                        call(client, "fact_set", dict(SLOT, value="probe"))
                stop = threading.Event()
                with ThreadPoolExecutor(1) as pool:
                    rss = pool.submit(sample_rss, daemon.pid, stop)
                    try:
                        if args.mode == "hook":
                            result.update(hooks(args.runs, output))
                        else:
                            serving = {group: new_queries(args.runs, group) for group in (
                                "recall", "search_1", "search_2", "search_4", "search_8")}
                            result.update(workload(
                                args.runs, args.bin / "pseudolife-stdio", stub.claim, output,
                                dreams=args.mode in ("empty", "claim"),
                                serving=serving if args.mode == "serving" else None))
                    finally:
                        stop.set()
                samples = rss.result()
                result.update(workload_samples=len(samples), workload_max_kib=max(samples, default=None))
            result["peak_kib"] = memory(daemon.pid, "VmHWM")
            result["load_after"] = load_average()
        finally:
            if daemon.poll() is None:
                daemon.terminate()
            daemon.wait(timeout=120)
            stub.shutdown()
    print(json.dumps(result))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("bin", "models", "runtime"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--runs", type=int, default=40)
    parser.add_argument("--mode", choices=("prime", "main", "empty", "claim", "serving", "hook", "trace"),
                        required=True)
    # No default: a result is meaningless without knowing which setting produced it.
    parser.add_argument("--reranker", choices=("on", "off"), required=True)
    parser.add_argument("--container", help="the disposable PostgreSQL container, for --mode trace")
    options = parser.parse_args()
    if options.runs < 8 or options.runs % 8:
        parser.error("a positive multiple of eight runs required")
    run(options)
