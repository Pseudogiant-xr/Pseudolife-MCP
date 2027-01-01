"""The local extractor's start script: where its model comes from.

The script is the `entrypoint:` of the extractor in ops/docker-compose.yml. It
runs here as it is, with its folders moved into the test's own and a stand-in
for the model server, against a small HTTP server that answers byte ranges as
the real download does.
"""
from __future__ import annotations

import hashlib
import http.server
import os
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

import pytest
import yaml

pytestmark = pytest.mark.skipif(sys.platform != "linux", reason="the script runs in a Linux container")

COMPOSE = Path(__file__).resolve().parents[1] / "ops" / "docker-compose.yml"
MODEL = bytes(range(256)) * 4000
SHA = hashlib.sha256(MODEL).hexdigest()


class _Handler(http.server.BaseHTTPRequestHandler):
    def _answer(self, body: bool) -> None:
        server = self.server
        content = server.content
        if self.path.split("?")[0] != "/model.gguf" or content is None:
            self.send_error(404)
            return
        start = 0
        asked = self.headers.get("Range")
        if body:
            server.downloads.append(asked)
        if asked and not server.ranges:
            asked = None  # the whole file with 200, as a simple file server answers
        if asked:
            start = int(re.fullmatch(r"bytes=(\d+)-", asked)[1])
            if start >= len(content):
                self.send_error(416)
                return
        self.send_response(206 if asked else 200)
        if asked:
            self.send_header("Content-Range", f"bytes {start}-{len(content) - 1}/{len(content)}")
        self.send_header("Content-Length", str(len(content) - start))
        self.end_headers()
        if body:
            time.sleep(server.delay)
            self.wfile.write(content[start:])

    def do_HEAD(self) -> None:  # noqa: N802
        self._answer(False)

    def do_GET(self) -> None:  # noqa: N802
        self._answer(True)

    def log_message(self, *args) -> None:
        pass


class World:
    def __init__(self, root: Path, port: int, server) -> None:
        self.root, self.server = root, server
        self.store, self.own = root / "store", root / "models" / "extractor.gguf"
        self.url = f"http://127.0.0.1:{port}/model.gguf"
        self.model = self.store / f"{SHA}.gguf"
        self.part = self.store / f"{SHA}.gguf.part"
        self.store.mkdir()
        self.bin = root / "bin"
        self.bin.mkdir()
        self.program("llama-server", 'echo "server $*"; cat "$2" | sha256sum')
        service = yaml.safe_load(COMPOSE.read_text(encoding="utf-8"))["services"]["pseudolife-extractor"]
        shell, flag, script, name = service["entrypoint"]
        assert (shell, flag, name) == ("/bin/sh", "-c", "extractor")
        script = script.replace("$$", "$")
        for theirs, ours in (("store=/extractor-model\n", f"store={self.store}\n"),
                             ("own=/models/extractor.gguf\n", f"own={self.own}\n"),
                             ("mkdir -p /models\n", f"mkdir -p {self.own.parent}\n"),
                             ("/app/llama-server", str(self.bin / "llama-server")),
                             ("sleep 60\n", "sleep 0\n"), ("--retry 5 --retry-delay 5", "--retry 0")):
            assert theirs in script, theirs
            script = script.replace(theirs, ours)
        self.script = script

    def put(self, content: bytes) -> None:
        """A model in the image or mounted by the user. The server image has no such folder."""
        self.own.parent.mkdir()
        self.own.write_bytes(content)

    def program(self, name: str, body: str) -> None:
        path = self.bin / name
        path.write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
        path.chmod(0o755)

    def start(self, *arguments: str, sha: str = SHA) -> subprocess.Popen:
        return subprocess.Popen(
            ["/bin/sh", "-c", self.script, "extractor", *arguments],
            env={"PATH": f"{self.bin}:{os.environ['PATH']}", "PSEUDOLIFE_EXTRACTOR_MODEL_URL": self.url,
                 "PSEUDOLIFE_EXTRACTOR_MODEL_SHA256": sha},
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    def run(self, *arguments: str, sha: str = SHA) -> tuple[int, str, str]:
        process = self.start(*arguments, sha=sha)
        out, err = process.communicate(timeout=60)
        return process.returncode, out, err

    def serve(self, **kwargs) -> tuple[int, str, str]:
        return self.run("--model", str(self.own), "--port", "8081", **kwargs)

    def served(self, content: bytes = MODEL) -> str:
        return f"server --model {self.own} --port 8081\n{hashlib.sha256(content).hexdigest()}  -\n"


@pytest.fixture
def world(tmp_path):
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    server.content, server.downloads, server.delay, server.ranges = MODEL, [], 0.0, True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield World(tmp_path, server.server_address[1], server)
    server.shutdown()
    server.server_close()


def test_the_first_start_downloads_the_model_once(world):
    code, out, err = world.serve()
    assert (code, out) == (0, world.served()), err
    assert "downloading" in err
    assert world.model.read_bytes() == MODEL
    assert not world.part.exists()
    code, out, err = world.serve()
    assert (code, out, err) == (0, world.served(), "")
    assert world.server.downloads == [None]


def test_fetch_downloads_and_starts_no_server(world):
    code, out, err = world.run("fetch")
    assert (code, out) == (0, ""), err
    assert world.model.read_bytes() == MODEL


def test_a_download_that_broke_off_goes_on_where_it_stopped(world):
    world.part.write_bytes(MODEL[:300_000])
    code, out, err = world.serve()
    assert (code, out) == (0, world.served()), err
    assert world.server.downloads == ["bytes=300000-"]


def test_a_server_that_cannot_go_on_starts_the_download_again(world):
    world.server.ranges = False
    world.part.write_bytes(MODEL[:300_000])
    code, out, err = world.serve()
    assert (code, out) == (1, ""), err
    assert "the next start begins it again" in err
    assert not world.part.exists()
    code, out, err = world.serve()
    assert (code, out) == (0, world.served()), err


def test_the_address_is_never_shown(world):
    # It can be a signed one.
    secret = "signature=5ecre7"
    world.url += f"?{secret}"
    said = []
    for content in (None, b"another model", b"another model", MODEL):
        world.server.content = content
        said += world.serve()[1:]
    said += world.run("fetch")[1:]
    # What curl says about an address that it cannot use shows it.
    plain = world.url
    for address in (plain.replace("?", "?a[b]={1&"), plain.replace("127.0.0.1", "5ecre7.invalid")):
        world.model.unlink(missing_ok=True)
        world.url = address
        said += world.run("fetch")[1:]
    assert "(curl error " in said[-1], said
    assert "5ecre7" not in "".join(said), said
    assert secret not in "".join(said), said
    assert all(secret.encode() not in path.read_bytes() for path in world.store.iterdir())


def test_a_complete_download_that_was_not_checked_yet_is_used(world):
    world.part.write_bytes(MODEL)
    code, out, err = world.serve()
    assert (code, out) == (0, world.served()), err


def test_without_a_network_the_next_start_tries_again(world):
    world.server.content = None
    code, out, err = world.serve()
    assert (code, out) == (1, ""), err
    assert "the download stopped at 0.0 GB" in err and "SHA-256" not in err
    world.server.content = MODEL
    code, out, err = world.serve()
    assert (code, out) == (0, world.served()), err


def test_a_wrong_file_is_refused_and_not_downloaded_again_and_again(world):
    world.server.content = b"another model" * 1000
    code, out, err = world.serve()
    assert (code, out) == (1, ""), err
    assert f"does not have the SHA-256 {SHA}" in err
    assert not world.model.exists()
    assert world.part.read_bytes() == b""
    code, out, err = world.serve()
    assert (code, out) == (1, ""), err
    assert "it is not downloaded again" in err
    assert world.server.downloads == [None]
    # The installer asks on purpose, and a correction counts at once.
    world.server.content = MODEL
    assert world.run("fetch")[0] == 0
    assert world.serve()[:2] == (0, world.served())


def test_a_file_of_the_user_is_served_as_it_is(world):
    world.put(b"my own model")
    assert world.run("fetch") == (0, "", "")
    code, out, err = world.serve()
    assert (code, out, err) == (0, world.served(b"my own model"), "")
    assert list(world.store.iterdir()) == [] and world.server.downloads == []


def test_a_mount_of_a_file_that_is_not_there_is_named(world):
    world.own.mkdir(parents=True)  # what Docker makes of it
    code, out, err = world.serve()
    assert (code, out) == (1, "")
    assert "the file that docker-compose.override.yml mounts there does not exist" in err


def test_copy_takes_the_model_out_of_an_older_image(world):
    world.put(MODEL)
    world.part.write_bytes(b"left by a copy that was cut off")
    # That copy took 1 GB of the 2.5 GB that were free.
    world.program("df", f"[ -e '{world.part}' ] && free=1500000 || free=2500000; echo Filesystem; "
                        "echo \"/dev/sda1 9000000 8000000 $free 89% /extractor-model\"")
    assert world.run("copy") == (0, "", "extractor model: ready\n")
    assert world.model.read_bytes() == MODEL
    world.own.unlink()
    code, out, err = world.serve()
    assert (code, out, err) == (0, world.served(), "")
    assert world.server.downloads == []


def test_a_damaged_copy_is_thrown_away_and_named(world):
    world.put(MODEL)
    world.program("cp", 'head -c 1000 "$1" >"$2"')
    code, out, err = world.run("copy")
    assert (code, out, err) == (1, "", "extractor model: the copy is damaged and was thrown away\n")
    assert world.part.read_bytes() == b"" and not world.model.exists()
    # The download that follows is not refused for it.
    world.own.unlink()
    code, out, err = world.serve()
    assert (code, out) == (0, world.served()), err


def test_copy_leaves_another_model_and_says_which(world):
    world.put(b"my own model")
    code, out, err = world.run("copy")
    assert (code, out.strip()) == (10, hashlib.sha256(b"my own model").hexdigest()), err
    assert not world.model.exists()
    # Also when the volume has the right one already.
    world.model.write_bytes(MODEL)
    assert world.run("copy")[0] == 10


@pytest.mark.parametrize("command", ["copy", "fetch", "serve"])
def test_a_disk_that_is_too_small_is_left_alone(world, command):
    world.program("df", "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'; "
                        "echo '/dev/sda1 9000000 8000000 1000000 89% /extractor-model'")
    if command == "copy":
        world.put(MODEL)
    code, out, err = world.serve() if command == "serve" else world.run(command)
    assert (code, out) == (11, ""), err
    assert "2.0 GB of free disk are needed" in err and "1.0 GB are free" in err
    assert not world.model.exists() and not world.part.exists()
    assert world.server.downloads == []


def test_two_starts_at_once_download_once(world):
    world.server.delay = 1.5
    first, second = world.start("fetch"), world.start("fetch")
    for process in (first, second):
        _, err = process.communicate(timeout=60)
        assert process.returncode == 0, err
    assert world.server.downloads == [None]


def test_a_hash_that_cannot_be_one_is_named(world):
    code, out, err = world.serve(sha="../../etc/passwd")
    assert (code, out) == (1, "")
    assert "PSEUDOLIFE_EXTRACTOR_MODEL_SHA256 is not a SHA-256" in err
