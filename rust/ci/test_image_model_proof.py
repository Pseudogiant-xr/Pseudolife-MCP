"""Offline image evidence fails closed and cleans every owned resource."""
import json
import subprocess
import traceback
from types import SimpleNamespace

import pytest

from rust.daemon.harness import image_model_proof as proof


def instance(tmp_path):
    return proof.Proof("image:fixture", "pg:fixture", tmp_path / "models", tmp_path, False)


def test_proof_reaches_fixture_setup_without_the_product_package(tmp_path, monkeypatch):
    from rust.harness_support.import_blocker import cold_harness_imports

    trial = instance(tmp_path)

    def reached_container(*args, **kwargs):
        raise RuntimeError("reached disposable container setup")

    monkeypatch.setattr(trial, "container", reached_container)
    with cold_harness_imports(), pytest.raises(RuntimeError, match="reached disposable container setup"):
        trial.run()


def test_every_container_has_network_none(tmp_path, monkeypatch):
    trial = instance(tmp_path)
    calls = []

    def docker(*args, **kwargs):
        calls.append(args)
        return SimpleNamespace(stdout=b"owned-id\n", returncode=0)

    monkeypatch.setattr(trial, "docker", docker)
    cid = trial.container("image:fixture")
    assert calls == [("run", "-d", "--name", cid, "--network", "none", "image:fixture")]
    assert trial.containers == [cid]


@pytest.mark.parametrize("failure", ["timeout", "spawn"])
def test_docker_execution_errors_do_not_print_disposable_credentials(tmp_path, monkeypatch, failure):
    trial = instance(tmp_path)
    credential = "synthetic-disposable-credential"

    def run(command, **kwargs):
        if failure == "timeout":
            raise subprocess.TimeoutExpired(command, 240)
        raise OSError("cannot launch " + repr(command))

    monkeypatch.setattr(proof.subprocess, "run", run)
    try:
        trial.docker("exec", "owned-id", "curl", "-H", "Authorization: Bearer " + credential)
    except Exception:
        rendered = traceback.format_exc()
    else:
        pytest.fail("failed Docker invocation was accepted")
    assert credential not in rendered
    assert "docker exec" in rendered


def test_uncertain_container_launch_is_still_cleaned(tmp_path, monkeypatch):
    trial = instance(tmp_path)
    calls = []

    def docker(*args, **kwargs):
        calls.append(args)
        if args[0] == "run":
            raise RuntimeError("docker run could not complete")
        return SimpleNamespace(returncode=0)

    monkeypatch.setattr(trial, "docker", docker)
    with pytest.raises(RuntimeError, match="could not complete"):
        trial.container("image:fixture")
    assert trial.cleanup()
    launch = calls[0]
    assert "--name" in launch
    name = launch[launch.index("--name") + 1]
    assert calls[1:] == [("rm", "-f", name)]


@pytest.mark.parametrize("failure", ["exit", "timeout"])
def test_cleanup_attempts_all_owned_resources_after_failure(tmp_path, monkeypatch, failure):
    trial = instance(tmp_path)
    trial.containers = ["pg-owned", "daemon-owned"]
    trial.volume = "data-owned"
    trial.envfile.write_text("disposable fixture environment")
    calls = []

    def docker(*args, **kwargs):
        calls.append(args)
        if args[-1] == "daemon-owned":
            if failure == "timeout":
                raise subprocess.TimeoutExpired("docker", 240)
            return SimpleNamespace(returncode=1)
        return SimpleNamespace(returncode=0)

    monkeypatch.setattr(trial, "docker", docker)
    assert trial.cleanup() is False
    assert calls == [("rm", "-f", "daemon-owned"), ("rm", "-f", "pg-owned"),
                     ("volume", "rm", "data-owned")]
    assert not trial.envfile.exists()


@pytest.mark.parametrize("run_fails,cleanup_ok", [(True, True), (False, False)])
def test_failed_execution_or_cleanup_never_publishes_pass(tmp_path, monkeypatch, run_fails, cleanup_ok):
    out = tmp_path / "proof.json"
    monkeypatch.setattr(proof.sys, "argv", ["proof", "--image", "image:fixture",
                                          "--models", str(tmp_path / "models"), "--out", str(out)])
    cleaned = []

    def run(self):
        if run_fails:
            raise RuntimeError("offline read failed")
        return {"status": "pass"}

    def cleanup(self):
        cleaned.append(True)
        return cleanup_ok

    monkeypatch.setattr(proof.Proof, "run", run)
    monkeypatch.setattr(proof.Proof, "cleanup", cleanup)
    if run_fails:
        with pytest.raises(RuntimeError, match="offline read failed"):
            proof.main()
    else:
        assert proof.main() == 1
    assert cleaned == [True]
    assert json.loads(out.read_text()) == {"status": "fail", "cleanup": cleanup_ok}


def test_temporary_directory_cleanup_failure_cannot_publish_pass(tmp_path, monkeypatch):
    out = tmp_path / "proof.json"
    monkeypatch.setattr(proof.sys, "argv", ["proof", "--image", "image:fixture",
                                          "--models", str(tmp_path / "models"), "--out", str(out)])
    monkeypatch.setattr(proof.Proof, "run", lambda self: {"status": "pass"})
    monkeypatch.setattr(proof.Proof, "cleanup", lambda self: True)
    original = proof.tempfile.TemporaryDirectory
    owned = []

    class RefusedCleanup(original):
        def __init__(self, **kwargs):
            super().__init__(dir=tmp_path, **kwargs)
            owned.append(self)

        def cleanup(self):
            raise PermissionError("container changed socket directory ownership")

    monkeypatch.setattr(proof.tempfile, "TemporaryDirectory", RefusedCleanup)
    try:
        assert proof.main() == 1
        assert json.loads(out.read_text()) == {"status": "fail", "cleanup": False}
    finally:
        for directory in owned:
            original.cleanup(directory)


@pytest.mark.parametrize("key", ["ordered_rows", "audit", "head", "results"])
def test_bank_transfer_refuses_changed_or_missing_evidence(key):
    from rust.daemon.harness.release_bank import compare

    source = {"ordered_rows": "1|text-hash|vector-hash", "audit": "1|previous|hash",
              "head": "1:hash", "results": [0, 2, 1], "scores": [0.91, 0.6, 0.51]}
    compare(source, {**source, "scores": [0.910001, 0.6, 0.51]})
    for changed in (None, [0, 1, 2] if key == "results" else "other"):
        with pytest.raises(RuntimeError, match=key):
            compare(source, {**source, key: changed})


def test_release_dream_has_a_claim_to_journal():
    from rust.daemon.harness import release_bank

    stub = release_bank.scripted_extractor()
    prompt = {"messages": [{"role": "system", "content": "You consolidate numbered notes into claims."},
                           {"role": "user", "content": "1. " + release_bank.NOTES[0]}]}
    status, reply, answered, _ = stub._route("POST", "/v1/chat/completions", json.dumps(prompt).encode())
    assert status == 200 and answered
    content = json.loads(reply)["choices"][0]["message"]["content"]
    claim, = json.loads(content)["claims"]
    note = release_bank.NOTES[claim["source"] - 1]
    assert claim["entity"] in note and claim["value"] in note


def test_socket_only_bank_verifies_the_ordered_audit_export(tmp_path, monkeypatch):
    from rust.daemon.harness.release_bank import Bank

    bank = Bank("daemon", "pg", tmp_path, tmp_path, False)
    events = [{"seq": 1, "prev_hash": "", "hash": "a" * 64},
              {"seq": 2, "prev_hash": "a" * 64, "hash": "b" * 64}]
    lines = "\n".join(map(json.dumps, events))
    calls = []

    def query(statement):
        if "FROM entries" in statement:
            return "1\n2\n3\n4"
        assert "row_to_json" in statement and "ORDER BY seq" in statement
        return lines

    monkeypatch.setattr(bank, "sql", query)
    monkeypatch.setattr(bank, "docker", lambda *args, **kw: calls.append((args, kw)))
    receipt = bank.snapshot("cid")
    assert calls[0][0][:3] == ("exec", "-i", "cid")
    assert calls[0][1]["body"].decode().splitlines() == lines.splitlines()
    assert calls[1][0] == ("exec", "cid", "pseudolife-mcp", "board-audit", "verify",
                           "--input", "/tmp/audit.jsonl", "--expect-head", "2:" + "b" * 64)
    assert receipt["head"] == "2:" + "b" * 64
