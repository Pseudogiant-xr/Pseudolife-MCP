"""Exercise release images on a disposable native Linux runner and exchange logical dumps."""
from __future__ import annotations

import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import time

if __package__:
    from .image_model_proof import Proof
    from .stub_extractor import StubExtractor
else:
    from image_model_proof import Proof
    from stub_extractor import StubExtractor


NOTES = (
    "Åland lighthouse crews replace the blue lantern in winter.",
    "Éclair bakery opens at dawn and sells apricot pastries.",
    "Zebra finches build grass nests in the aviary.",
    "The observatory telescope has a silver mirror.",
)
QUERY = "Who replaces the lighthouse lantern?"
ARCH = {"x86_64": "amd64", "aarch64": "arm64"}


def scripted_extractor() -> StubExtractor:
    # A pass with no actionable claim advances the cursor without opening a
    # dream_runs journal row. Give the first note one fact to consolidate.
    claim = {"entity": "lantern", "attribute": "colour", "value": "blue", "confidence": 0.9, "source": 1}
    stub = StubExtractor({"served_model": "stub-model", "replies": [
        {"kind": "claims", "content": json.dumps({"claims": [claim]})}]}, "release")
    stub.default_content = '{"events":[],"relations":[]}'
    return stub


def compare(source: dict, restored: dict) -> None:
    for key in ("ordered_rows", "head", "audit", "results"):
        if not source.get(key) or source[key] != restored[key]:
            raise RuntimeError(f"cross-platform restore changed {key}")
    delta = max(abs(a - b) for a, b in zip(source["scores"], restored["scores"], strict=True))
    print(f"Same search order {restored['results']}, maximum absolute score difference {delta:.8g}")


class Bank(Proof):
    def sql(self, statement: str) -> str:
        return self.docker("exec", self.pg, "psql", "-XAt", "-v", "ON_ERROR_STOP=1",
                           "-U", "postgres", "-d", self.database, "-c", statement).stdout.decode().strip()

    def start(self, stub: StubExtractor, dump: Path | None) -> str:
        self.pg = self.container("--tmpfs", "/var/lib/postgresql",
            "--mount", f"type=bind,src={self.socket},dst=/proof-socket",
            "-e", "POSTGRES_DB=" + self.database, "-e", "POSTGRES_PASSWORD=" + self.token,
            self.postgres_image, "postgres", "-c", "unix_socket_directories=/var/run/postgresql,/proof-socket")
        for _ in range(90):
            if (self.docker("exec", self.pg, "cat", "/proc/1/comm", check=False).stdout.strip() == b"postgres"
                    and self.docker("exec", self.pg, "pg_isready", "-U", "postgres", check=False).returncode == 0):
                break
            time.sleep(1)
        else:
            raise RuntimeError("disposable PostgreSQL initialization timed out")
        if dump:
            self.docker("exec", "-i", self.pg, "pg_restore", "--exit-on-error", "-U", "postgres",
                        "-d", self.database, body=dump.read_bytes())
        env = {"PSEUDOLIFE_MCP_HOST": "127.0.0.1", "PSEUDOLIFE_MCP_TOKEN": self.token,
               "PSEUDOLIFE_DAEMON_MODELS_DIR": "/models", "PSEUDOLIFE_DREAM_MODEL": "stub-model",
               "PSEUDOLIFE_DREAM_BASE_URL": stub.base_url, "PSEUDOLIFE_MCP_DATABASE_URL":
               f"postgresql://postgres@localhost/{self.database}?host=/run/postgresql"}
        with self.envfile.open("x") as stream:
            self.envfile.chmod(0o600)
            stream.writelines(f"{key}={value}\n" for key, value in env.items())
        # Only the runner loopback serves the scripted extractor. PostgreSQL
        # shares a Unix socket with the daemon and has no network interface.
        cid = f"bank-proof-{self.nonce}"
        self.containers.append(cid)
        self.docker("run", "-d", "--name", cid, "--network", "host", "--env-file", self.envfile,
                    "--mount", f"type=bind,src={self.socket},dst=/run/postgresql,readonly", self.image)
        self.wait_ready(cid)
        return cid

    def wait_ready(self, cid: str) -> None:
        deadline = time.monotonic() + 900
        while time.monotonic() < deadline:
            if self.docker("exec", cid, "curl", "--fail", "--silent", "--max-time", "5",
                           "http://127.0.0.1:8765/health", check=False).returncode == 0:
                return
            if self.docker("inspect", "--format", "{{.State.Status}}", cid).stdout.strip() == b"exited":
                raise RuntimeError("daemon exited during startup")
            time.sleep(2)
        raise RuntimeError("daemon health timed out")

    def search(self, cid: str) -> dict:
        result = self.tool(cid, self.session(cid), "memory_search", {
            "query": QUERY, "top_k": len(NOTES), "min_score": 0, "rerank": False,
            "disable_recency_boost": True})
        value = result.get("structuredContent") or json.loads(result["content"][0]["text"])
        entries = value["entries"]
        texts = [entry["text"] for entry in entries]
        if sorted(texts) != sorted(NOTES) or texts[0] != NOTES[0]:
            raise RuntimeError("the search did not rank the lighthouse first and return all four notes")
        code, _, health = self.request(cid, "GET", "/health")
        if code != 200 or health["embedder"]["backend"] != "onnx" or health["embedder"]["device"] != "cpu":
            raise RuntimeError("CPU ONNX embedder was not loaded")
        return {"results": [NOTES.index(text) for text in texts], "scores": [e["score"] for e in entries]}

    def snapshot(self, cid: str) -> dict:
        # Binary vector output checks all 1024 components. Hash the text
        # separately so a collation change cannot hide behind a row count.
        rows = self.sql("SELECT id, md5(text), md5(vector_send(embedding)) FROM entries ORDER BY text")
        # The audit CLI accepts TCP or a JSON Lines archive. Keep PostgreSQL
        # offline and feed the verifier the complete rows in chain order.
        export = self.sql("SELECT row_to_json(e) FROM coordination_events e ORDER BY seq")
        audit = [[e["seq"], e["prev_hash"], e["hash"]] for e in map(json.loads, export.splitlines())]
        if len(rows.splitlines()) != len(NOTES) or len(audit) < 2:
            raise RuntimeError("missing bank rows or audit events")
        head = f"{audit[-1][0]}:{audit[-1][2]}"
        self.docker("exec", "-i", cid, "sh", "-c", "umask 077 && cat > /tmp/audit.jsonl",
                    body=(export + "\n").encode())
        self.docker("exec", cid, "pseudolife-mcp", "board-audit", "verify",
                    "--input", "/tmp/audit.jsonl", "--expect-head", head)
        return {"ordered_rows": rows, "head": head, "audit": audit}

    def exercise(self, stub: StubExtractor, mode: str, folder: Path) -> None:
        dump, receipt = folder / "bank.dump", folder / "receipt.json"
        cid = self.start(stub, dump if mode == "restore" else None)
        if mode == "restore":
            source = json.loads(receipt.read_bytes())
            compare(source, self.snapshot(cid) | self.search(cid))
            return
        for label in ("orchard", "harbour"):
            if self.request(cid, "POST", "/api/coordination/register", {"label": label})[0] != 200:
                raise RuntimeError("could not seed the audit chain")
        session = self.session(cid)
        for text in NOTES:
            self.tool(cid, session, "memory_store", {"text": text, "source": "fixture"})
        before = self.search(cid)
        self.tool(cid, session, "memory_dream", {"action": "run"})
        if not any(r["path"] == "/v1/chat/completions" and r["answered"] and not r.get("defaulted")
                   for r in stub.drain()):
            raise RuntimeError("the scripted extractor did not answer a claims request")
        if self.sql("SELECT count(*) FROM dream_runs WHERE status='committed'") == "0":
            raise RuntimeError("the scripted dream did not commit")
        self.docker("restart", "--time", "30", cid)
        self.wait_ready(cid)
        after = self.search(cid)
        if before["results"] != after["results"]:
            raise RuntimeError("restart changed the returned notes")
        state = self.snapshot(cid) | after
        self.docker("stop", "--time", "30", cid)
        folder.mkdir()
        dump.write_bytes(self.docker("exec", self.pg, "pg_dump", "-Fc", "-U", "postgres", self.database).stdout)
        receipt.write_text(json.dumps(state), encoding="utf-8")
        print(f"CPU ONNX search {after}, scripted dream committed, restart healthy, audit verified")


def main(mode: str, arch: str, folder: Path) -> None:
    if os.environ.get("GITHUB_EVENT_NAME") != "workflow_dispatch" or ARCH[platform.machine()] != arch:
        raise RuntimeError("run only on the native build-only dispatch runner")
    if shutil.disk_usage(os.environ["RUNNER_TEMP"]).free < 8 * 1024**3:
        raise RuntimeError("the bank proof needs 8 GiB free")
    images = ["proof-daemon:local", "proof-pg:local"]
    for kind, image in zip(("rust", "pg"), images):
        archive = Path(os.environ["RUNNER_TEMP"]) / "images" / f"{kind}-{arch}.tar"
        subprocess.run(["skopeo", "copy", f"oci-archive:{archive}", f"docker-daemon:{image}"], check=True)
        actual = subprocess.check_output(["docker", "image", "inspect", "--format", "{{.Architecture}}", image])
        if actual.decode().strip() != arch:
            raise RuntimeError(f"{kind} image is not native")
    with tempfile.TemporaryDirectory() as tmp:
        bank = Bank(*images, Path(tmp), Path(tmp), False)
        stub = scripted_extractor().start()
        try:
            bank.exercise(stub, mode, folder)
        finally:
            stub.close()
            if not bank.cleanup():
                raise RuntimeError("disposable container cleanup failed")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2], Path(sys.argv[3]))
