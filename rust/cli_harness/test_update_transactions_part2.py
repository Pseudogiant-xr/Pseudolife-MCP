"""Fault-injected updater acceptance, part 2 (the cli-store parity shard).

The second half of test_update_transactions.py by test function, split so
the cli and cli-store shards each run about half the hosted Windows time;
the shared fixture is update_transactions_support.py. The native side of
what the deleted frozen-updater tests checked runs from the host state that
updater left (``fixtures/python-updater-hosts.json``).

Scheduled exits before deployment (first matching row). The table below
drives test_scheduled_exit. A dash means the input is not consulted. Text
identifies the JSON stdout diagnostic and the matching durable step or
stopped line. An unavailable log records nothing. The final column counts
notice attempts, even if the daemon refuses delivery.

Lock           Log        Opt-in    Journal      Exit  Text                         Notices
cannot open    writable   -         any             2  lock access (retry, no journal)    0
cannot open    failed     -         any             2  same plus log failure              0
held           failed     -         pending         1  holder and log failure             0
held           failed     probed    none            1  holder and log failure             0
held           writable   -         pending         4  holder and retry                   0
held           writable   true      none            4  holder and retry                   1*
held           writable   false/down none           4  holder and retry                   0
free           any        -         invalid         2  names the record (+ log failure)   0
free           any        -         interrupted   1/2  cause, then rollback command       0
owned          failed     -         clear           1  file access and disk space         0
owned          writable   down      clear           2  did not answer /health            0
owned          writable   false     clear,newer     4  unattended_daemon is off           0
owned          writable   on/off    clear,current   3  newest release                     0

Failed means open or first write. Held includes an attended writer or a
rollback before it records intent. After intent, the rollback holds the
pending row. Owned means free or borrowed. Clear means absent or resolved
under lock. A child cannot inherit a pending return from a valid handoff:
the parent reconciles before staging and excludes other writers. A busy
or inaccessible lock cannot resolve a journal. A failed log cannot reach
run_inner. *Only a verified newer release on a Docker host qualifies.
On local Docker contention without a journal, the health probe and
opt-in check precede the append, even when it fails. No probe is needed
at entry or on a client. No target, missing health or invalid version
means no contention notice. A failed append prevents a notice.

Remaining owned, clear, writable exits (same stdout/log convention).
The second health read rechecks version and policy. Names refer to the
collected cases here, in test_native_unattended or in the Rust updater.

Condition                            Exit  Diagnostic                      Notices
tier or import inspection error       1/2  original access or recovery cause     0
log directory/open/write/clone error    1  file access and free space            0
non-Docker without shim                 2  neither install                       0
client shim                             -  run_clients owns further decisions    -
unfinished import or retired, tagged    4  once per release and cause           0/1
unfinished import, no release known     4  untagged attended command each run     1
discovery error, invalid version        2  release or health error               0
health lost or invalid on recheck       2  health or version error               0
no published release                    3  no published release                  0
current, including moved-before-lock    3  nothing to do                         0
board unavailable, malformed or active  4  held off and why                      1
policy revoked at second health read    4  off after taking lock                 0
eligible, idle                          -  transaction starts                    -

A non-Docker shim delegates to run_clients. It follows the daemon without
consulting the daemon update policy or posting notices. It returns 2 on
incompatible flags or unavailable/invalid health, 3 when current, or the
original error on failed local checks. A malformed explicit tag is rejected
by Options before scheduling. Discovery validates the published version.
Failure cloning the log handle after its first write is an I/O error with
the header only. A failed first write cannot reach that clone.

test_scheduled_exit_recheck covers health loss, invalid version, revocation
and a daemon that became current.
test_return_to_release_scheduled_recovery covers live and interrupted
rollback, ambiguity, resolution, both start orders and borrowed handoff.
test_native_unattended_refusal_parity covers current, invalid health, board
errors, refusal and movement. github_discovery_unattended_exits_three_for_incomplete_release
covers no target. test_unattended_posts_each_hold_reason_once_per_release
and test_unattended_python_host_at_the_newest_release_holds cover the
separate attended migration notice. The untagged exception is covered by
test_unattended_posts_again_when_release_discovery_is_unavailable.
test_native_unattended_rechecks_board_after_backup_before_tagging
covers entry into deployment.
"""
from contextlib import contextmanager, nullcontext
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time

import signal

import pytest

from .update_transactions_support import (
    SERVICE,
    CHECKOUT_SCHEMA_PLAN,
    ARCHIVED_PYTHON,
    DOCKER,
    _native_binary,
    _await_file,
    _program,
    host,
    run_arm,
    stages,
    _labels,
    _accepted,
    _rust_host,
    _postgres_differs,
    pg_stages,
)


@pytest.mark.parametrize("cut", ["original still running", "removed"])
def test_interrupted_compose_replacement_keeps_pre_import_recovery(tmp_path, cut):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, rust_published=True,
                     rust_only_release=True, interrupted_recreate=cut)
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.25.0", "--daemon-only", "--json", "--health-retries", "1"]
        first = run_arm(repo, env, binary, [*args, "--engine", "rust", "--rollback-tag", "original-fixture"])
        assert first.returncode == 1 and "daemon recreate failed" in first.stdout, first.stdout
        point = json.loads(first.stdout)["rollback"]
        assert point["tag"].endswith("original-fixture-pre-import")
        state = json.loads(state_path.read_text())
        state.update(calls=[], interrupted_recreate=None)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, [*args, "--rollback-tag", "retry-fixture"])
        assert result.returncode != 0, result.stdout
        assert Path(point["backup"]["dump"]).name in result.stdout, result.stdout
        if cut == "original still running":
            report = json.loads(result.stdout)
            steps = "\n".join(report["steps"])
            assert "The original daemon is still running" in steps
            assert "after 1 February 2027 may" in steps
            assert "pending-import" in steps and "then rerun the update" in steps
            assert "--pull never" in steps and "pseudolife-mcp restore" not in steps
            assert report["rollback"]["restore_required"] is False
        assert "backup" not in stages(json.loads(state_path.read_text()))


@pytest.mark.parametrize("held_lock", [False, True], ids=["unverified-rust", "busy-update"])
def test_unattended_does_not_accept_a_matching_version_after_unverified_rust_recreate(tmp_path, held_lock):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, rust_only_release=True,
                     no_board_peer=True, wait_for_rust=True)
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.25.0", "--json", "--health-retries", "1"]
        if held_lock:
            with subprocess.Popen([binary, "update", "--tag", "0.25.0", "--json", "--engine", "rust",
                                   "--health-retries", "50", "--rollback-tag", "original-fixture"],
                                  cwd=repo, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
                try:
                    _await_file(state_path.with_name("rust-health-requested"), child)
                    before = stages(json.loads(state_path.read_text()))
                    held = run_arm(repo, env, binary, [*args, "--unattended"])
                    assert held.returncode == 4, held.stdout + held.stderr
                    assert "held off: another pseudolife-mcp update is running" in held.stdout
                    assert "after 1 February 2027 may" not in held.stdout
                    assert not state_path.with_name("notices.jsonl").exists()
                    assert stages(json.loads(state_path.read_text())) == before
                finally:
                    if child.poll() is None:
                        child.kill()
                    child.communicate(timeout=15)
            return
        first = run_arm(repo, env, binary, [*args, "--engine", "rust", "--rollback-tag", "original-fixture"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        original = json.loads(first.stdout)["rollback"]["before_import"]["backup"]["dump"]
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        state = json.loads(state_path.read_text())
        state.update(calls=[], wait_for_rust=False)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, [*args, "--unattended"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert Path(original).name in result.stdout, result.stdout
        assert "to roll back to the imported bank" in result.stdout, result.stdout
        assert "backup" not in stages(json.loads(state_path.read_text()))


@pytest.mark.parametrize("mode", ["attended", "unattended", "checkout"])
def test_rollback_then_update_retires_the_pending_import_pointer(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        original = state["running"]
        state.update(target_version="0.25.0", target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.25.0", "--json",
                                             "--health-retries", "1", "--rollback-tag", "original"])
        assert result.returncode == 1 and "health gate" in result.stdout, result.stdout
        rollback = json.loads(result.stdout)["rollback"]
        pointer = _accepted(env).parent / "pending-import"
        original_record = pointer.parent / f"import-{pointer.read_text()}.json"
        assert original_record.is_file()
        state = json.loads(state_path.read_text())
        original["Id"] = "restored-daemon"
        original["Config"]["Image"] = rollback["tag"]
        state.update(running=original, archived_python=False, deployed=False,
                     wait_for_bridge=False, imported=True, running_schema=59, calls=[])
        if mode == "attended":
            # An attended update that refuses (no Rust image for the target)
            # after the pointer check: the Python host is not updated in place.
            state["rust_published"] = False
            args = ["--tag", "0.21.0", "--json"]
        elif mode == "unattended":
            # Compose recreated the daemon from the base image after rollback.
            original.update(Id="replaced-daemon", Image="sha256:later-release")
            original["Config"]["Image"] = "pseudolife-daemon:0.21.0"
            args = ["--unattended", "--tag", "0.21.0", "--json"]
        else:
            # A validated checkout can select the same image under a new activation.
            original["Config"]["Image"] = "pseudolife-daemon-rust:checkout"
            state["target_version"] = "0.21.1"
            (repo / CHECKOUT_SCHEMA_PLAN).write_text(json.dumps({"schema_version": 59}), encoding="utf-8")
            labels = original["Config"]["Labels"]
            labels.update({"org.pseudolife.engine": "rust", "org.pseudolife.checkout": str(repo),
                           "org.pseudolife.activation": "c" * 32})
            selection = repo / "data/update-engine/docker-compose.engine.json"
            selection.parent.mkdir(parents=True)
            selection.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
            args = ["--json", "--daemon-only", "--health-retries", "1"]
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, args)
        assert "cannot verify the legacy import recovery record" not in result.stdout, result.stdout
        assert not pointer.exists()
        assert original_record.is_file()
        assert Path(rollback["backup"]["dump"]).is_file()
        if mode != "checkout":
            # Unattended: a Python host already at the newest release holds
            # for an attended move instead of reporting nothing to do.
            assert result.returncode == (4 if mode == "unattended" else 2), result.stdout
            assert "backup" not in stages(json.loads(state_path.read_text()))
        else:
            assert result.returncode == 0, result.stdout
            assert json.loads(result.stdout)["mode"] == "checkout", result.stdout
        state = json.loads(state_path.read_text())
        state["canonical_missing"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.21.0", "--json"])
        assert result.returncode == 2 and "--engine requires a Docker host" in result.stdout, result.stdout


def test_bridge_resume_matches_the_bank_after_a_password_change(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        args = ["--engine", "rust", "--tag", "0.25.0", "--json", "--health-retries", "1"]
        first = run_arm(repo, env, binary, [*args, "--rollback-tag", "original"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        state = json.loads(state_path.read_text())
        new_url = "postgresql://fixture:rotated-fixture@pseudolife-pg:5432/fixture"
        state["running"]["Config"]["Env"][0] = "PSEUDOLIFE_MCP_DATABASE_URL=" + new_url
        state["config"]["services"][SERVICE]["environment"]["PSEUDOLIFE_MCP_DATABASE_URL"] = new_url
        state.update(calls=[], wait_for_bridge=False)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, args)
        report = json.loads(result.stdout)
        assert result.returncode == 0, result.stdout
        assert report["rollback"]["before_import"] == json.loads(first.stdout)["rollback"]


@pytest.mark.parametrize("different_bank", [False, True])
def test_prior_accepted_source_does_not_retire_an_unfinished_import(tmp_path, different_bank):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        original = state["running"]
        labels = original["Config"]["Labels"]
        labels.update({"org.pseudolife.engine": "rust", "org.pseudolife.release": "0.21.0",
                       "org.pseudolife.activation": "a" * 32})
        accepted = _accepted(env)
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        state.update(target_version="0.25.0", target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        first = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.25.0", "--json",
                                            "--health-retries", "1", "--rollback-tag", "original"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        state = json.loads(state_path.read_text())
        original["Id"] = "replacement-with-prior-activation"
        state.update(running=original, archived_python=False, deployed=False, wait_for_bridge=False, calls=[])
        if different_bank:
            new_url = "postgresql://fixture:fixture@pseudolife-pg:5432/different"
            original["Config"]["Env"][0] = "PSEUDOLIFE_MCP_DATABASE_URL=" + new_url
            state["config"]["services"][SERVICE]["environment"]["PSEUDOLIFE_MCP_DATABASE_URL"] = new_url
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.0", "--daemon-only", "--json"])
        assert result.returncode != 0, result.stdout
        assert "pending-import" in result.stdout, result.stdout
        assert (accepted.parent / "pending-import").is_file()
        assert "backup" not in stages(json.loads(state_path.read_text()))


def test_bridge_resume_refuses_a_changed_effective_database_host(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        def set_host(state, addr):
            url = f"postgresql://fixture:fixture@pseudolife-pg:5432/fixture?hostaddr={addr}"
            state["running"]["Config"]["Env"][0] = "PSEUDOLIFE_MCP_DATABASE_URL=" + url
            state["config"]["services"][SERVICE]["environment"]["PSEUDOLIFE_MCP_DATABASE_URL"] = url
            state["pg_address"] = addr

        state = json.loads(state_path.read_text())
        set_host(state, "192.0.2.10")
        state.update(target_version="0.25.0", target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        args = ["--engine", "rust", "--tag", "0.25.0", "--json", "--health-retries", "1"]
        first = run_arm(repo, env, binary, [*args, "--rollback-tag", "original"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        state = json.loads(state_path.read_text())
        set_host(state, "192.0.2.11")
        state.update(calls=[], wait_for_bridge=False)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, args)
        assert "cannot verify the legacy import recovery record" in result.stdout, result.stdout
        assert "after 1 February 2027 may" not in result.stdout
        assert "backup" not in stages(json.loads(state_path.read_text()))


def test_schema_56_without_weights_needs_no_counter_row_after_import(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "old_schema") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.25.0", target_schema=59,
                     counters_missing=True, rust_only_release=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--engine", "rust", "--tag", "0.25.0", "--json",
                                             "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


def test_resume_cannot_force_the_original_rollback_tag_onto_the_bridge(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(running_version="0.23.1", running_schema=59, target_version="0.25.0",
                     target_schema=59, wait_for_bridge=True)
        state_path.write_text(json.dumps(state))
        args = ["--engine", "rust", "--tag", "0.25.0", "--daemon-only", "--json",
                "--health-retries", "1"]
        first = run_arm(repo, env, binary, [*args, "--rollback-tag", "original"])
        assert first.returncode == 1 and "health gate" in first.stdout, first.stdout
        point = json.loads(first.stdout)["rollback"]
        state = json.loads(state_path.read_text())
        assert state["images"][point["tag"]] == point["image_id"]
        state.update(calls=[], wait_for_bridge=False)
        state_path.write_text(json.dumps(state))
        resumed = run_arm(repo, env, binary, [*args, "--rollback-tag", "original-pre-import",
                                               "--force-rollback-tag"])
        assert resumed.returncode != 0, resumed.stdout
        assert "reserved for the original pre-import rollback" in resumed.stdout, resumed.stdout
        assert json.loads(state_path.read_text())["images"][point["tag"]] == point["image_id"]


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("outcome", ["moved", "rust-leg-fails"])
def test_an_import_leg_update_moves_the_clients_once_after_the_rust_gate(tmp_path, native, outcome):
    # Codex (review of the merge): an ordinary update that defaults to Rust
    # through the import leg updated the clients in the Python leg, before
    # the Rust leg's gate, and again at the end.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(rust_published=True, rust_only_release=True, target_schema=59)
        state["import_stuck"] = outcome == "rust-leg-fails"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--json", "--health-retries", "1", "--rollback-tag", "pre-clients"])
        report = json.loads(result.stdout)
        client_steps = [s for s in report["steps"] if s.startswith("updating the client side")]
        if outcome == "moved":
            assert result.returncode == 0, result.stdout + result.stderr
            assert len(client_steps) == 1, report["steps"]
            # After the Rust leg's recreation, not between the legs.
            assert report["steps"].index(client_steps[0]) > max(
                i for i, s in enumerate(report["steps"]) if "recreating the daemon container" in s)
        else:
            assert result.returncode == 1, result.stdout + result.stderr
            assert client_steps == [], report["steps"]


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("failure", ["python-leg", "rust-leg"])
def test_a_failed_import_leg_of_a_defaulted_move_is_the_updates_error(tmp_path, native, failure):
    # Once the import leg starts, the host is changing: a failure in either
    # leg is the update's error in both updaters, never a fallback, and the
    # leg's own --engine python is not recorded as the operator's choice.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(rust_published=True, rust_only_release=True, target_schema=59)
        if failure == "python-leg":
            state["python_pull_fails"] = True
        else:
            state["import_stuck"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-leg-failure"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert "not moving to the rust daemon this time" not in result.stdout
        choice = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json"
        assert not choice.exists(), choice.read_text()
        assert bool(json.loads(result.stdout)["rollback"]) == (failure == "rust-leg")
        assert (_labels(state_path) or {}).get("org.pseudolife.engine", "python") == "python"


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_an_unreadable_choice_record_no_longer_keeps_python(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        state_path.write_text(json.dumps(state))
        # A directory where the file belongs: present, but unreadable as a choice.
        (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json").mkdir(parents=True)
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-unread"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert "cannot read the engine choice" in result.stdout
        assert "no recorded choice keeps it" in result.stdout
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_a_recorded_python_choice_no_longer_keeps_python(tmp_path, native):
    # An earlier --engine python left this record; the retirement overrides it
    # and says so.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        choice = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json"
        choice.parent.mkdir(parents=True, exist_ok=True)
        choice.write_text('{"engine": "python"}\n')
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-kept"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert "recorded a Python daemon choice" in result.stdout and "no longer applies" in result.stdout
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("failure", ["pending_import", "old_schema"])
def test_release_rust_imports_legacy_counters_on_python_first(tmp_path, native, failure):
    # G2-K: the Rust daemon never reads memory_state/weights.pt. Update first
    # moves to the archived Python daemon, whose startup imports it.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, failure) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(rust_only_release=True, target_schema=59, list_images=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--keep-rollbacks", "0"])
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        # The Rust image is pulled first, before the Python leg changes anything.
        assert stages(state) == ["pull", "pull", "backup", "tag", "up", "backup", "tag", "up"]
        pulled = [a[-1] for a in state["calls"] if a[:1] == ["pull"]]
        assert pulled == ["ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1",
                          ARCHIVED_PYTHON]
        assert "archived Python daemon 0.23.1" in result.stdout
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        # The original image's rollback survives beside the second leg's.
        rollback = json.loads(result.stdout)["rollback"]
        assert rollback["state"] == "tagged"
        assert rollback["before_import"]["state"] == "tagged"
        assert rollback["before_import"]["tag"].endswith("-pre-import")
        assert rollback["tag"] != rollback["before_import"]["tag"]
        assert rollback["before_import"]["tag"] in state["images"] and rollback["tag"] in state["images"]
        for slot in ("dump", "state_archive"):
            original = Path(rollback["before_import"]["backup"][slot])
            assert original.is_file() and original != Path(rollback["backup"][slot])
            assert original.parent.name == "pre-import"


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_refuses_an_unreadable_schema_without_an_import_leg(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "unreadable_schema") as (repo, env, state_path):
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "nothing was deployed" in result.stdout
        assert "schema version is unreadable" in result.stdout
        state = json.loads(state_path.read_text())
        assert "backup" not in stages(state) and "up" not in stages(state)


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_stops_on_python_when_the_import_does_not_happen(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(import_stuck=True, target_schema=59)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-stuck"])
        # The Python leg changed the host, so this is a failure, not a refusal.
        assert result.returncode == 1, result.stdout + result.stderr
        assert "did not finish importing the bank's schema and CMS counters" in result.stdout
        assert json.loads(result.stdout)["rollback"]["restore_required"] is True
        assert "pseudolife-mcp restore --container " in result.stdout and "fixture-pg" in result.stdout
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "pull", "backup", "tag", "up"]
        assert _labels(state_path)["org.pseudolife.engine"] == "python"



@pytest.mark.parametrize(("detail", "diagnostic"), [
    ("could not download https://example.invalid/model?token=fixture-secret (DNS error)", "DNS error"),
    ("could not write '/home/private-operator/model file': No space left on device", "No space left on device"),
    ("model checksum mismatch for /home/private-operator/model: expected fixture-secret", "model checksum mismatch"),
])
def test_failed_provision_before_import_keeps_the_original_daemon(tmp_path, detail, diagnostic):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_schema=59, target_version="0.24.0", provision_exit=47)
        state["provision_stderr"] = "read-only file system\n" + "x" * 8192 + "\n" + detail + "\n"
        state_path.write_text(json.dumps(state))
        args = ["--engine", "rust", "--tag", "0.24.0", "--daemon-only", "--json", "--health-retries", "1",
                "--rollback-tag", "pre-stuck"]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert not report["rollback"]
        message = "\n".join(report["steps"])
        assert "nothing was deployed" in message.lower()
        assert "exit 47" in message and diagnostic in message
        assert "starting model provision (stdout)" not in message
        assert "fixture-secret" not in message and "private-operator" not in message
        assert "read-only file system" not in message

        state = json.loads(state_path.read_text())
        assert not state["deployed"]
        assert not {"backup", "tag", "up"}.intersection(stages(state))
        state.update(calls=[], provision_exit=0)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "pull", "backup", "tag", "up", "backup", "tag", "up"]


def test_failed_rust_recreate_after_import_reports_attempt_and_original_rollback(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_schema=59, fail_rust_recreate=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json",
                          "--health-retries", "1", "--rollback-tag", "pre-stuck"])
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        message = "\n".join(report["steps"])
        assert "The bank import completed on the Python 0.23.1 bridge at schema v59." in message
        assert "The Rust replacement was attempted and its health could not be verified." in message
        assert "The pre-import backups and rollback point are available." in message
        assert "restore the host and bank from before the import" in message
        assert "pseudolife-mcp restore --container " in message
        assert "rerun the same update to finish" not in message


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_import_leg_checks_the_disk_before_pulling(tmp_path, native):
    # The Rust image is pulled before the Python leg; the 8 GiB floor must
    # hold first, as it does before every other pull.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["low_disk"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "8 GiB" in result.stdout, result.stdout
        calls = json.loads(state_path.read_text())["calls"]
        assert not any(a[:1] == ["pull"] for a in calls), calls
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_without_an_image_refuses_before_the_import_leg(tmp_path, native):
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_pull_fails"] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert "nothing was changed" in result.stdout
        assert stages(json.loads(state_path.read_text())) == ["pull"]


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_rust_import_uses_distinct_rollback_tags_when_target_already_runs_on_python(tmp_path, native):
    # The Python daemon already runs the selected release, but the archived
    # daemon still imports the bank before the Rust image starts.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "pending_import") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(target_version="0.21.0", target_schema=59)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--engine", "rust", "--tag", "0.21.0", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "fixed"])
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "pull", "backup", "tag", "up", "backup", "tag", "up"]
        tags = [a[-1] for a in state["calls"] if a[:1] == ["tag"]]
        assert len(tags) == 2 and tags[0] != tags[1], tags
        assert tags[0].endswith("-fixed-pre-import") and tags[1].endswith("-fixed")
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


def test_native_release_rollback_supplies_required_compose_image_tag(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    with host(tmp_path, "health") as (repo, env, state_path):
        env.pop("PSEUDOLIFE_IMAGE_TAG", None)
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json",
                                           "--health-retries", "1", "--health-delay-ms", "0", "--rollback-tag", "pre-fixture"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "up"]
        report = json.loads(result.stdout)
        assert report["rollback"]["state"] == "tagged"
        assert "PSEUDOLIFE_IMAGE_TAG=" in result.stdout
        assert "--pull never" in result.stdout


PYTHON_UPDATER_HOSTS = json.loads(
    (Path(__file__).with_name("fixtures") / "python-updater-hosts.json").read_text(encoding="utf-8"))["hosts"]


def _as_python_updater_left_it(state_path, round_name, platform=None):
    """Make the fixture host what the frozen Python updater left after one
    release round (``round_name``, captured in python-updater-hosts.json):
    its changed fixture state and the files it wrote under the data
    directory, byte for byte. The calls it made are not replayed; the next
    updater starts a fresh call log."""
    platform = platform or ("windows" if os.name == "nt" else "linux")
    captured = PYTHON_UPDATER_HOSTS[platform][round_name]
    home = state_path.parent
    spelled = json.dumps(str(home))[1:-1]
    state = json.loads(state_path.read_text())
    state.update(json.loads(json.dumps(captured["state"]).replace("{HOME}", spelled)))
    state_path.write_text(json.dumps(state))
    for relative, body in captured["files"].items():
        target = home / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        # Inside a JSON file the home is spelled as a JSON string's content.
        # Bytes, not text: the captured bodies keep the line endings the
        # updater wrote (CRLF on Windows), which a text write would double.
        target.write_bytes(body.replace("{HOME}", spelled if relative.endswith(".json") else str(home))
                           .encode("utf-8"))
    return captured


@pytest.mark.parametrize("env_file", [False, True], ids=["plain", "env-file"])
def test_release_update_adopts_a_stack_deployed_rust_daemon(tmp_path, env_file):
    # ops/docker-compose.stack.yml (Portainer, Dockge, Komodo) labels its Rust
    # daemon with the engine alone: no activation, release or checkout label,
    # and no accepted record. A release update takes it as a Rust host, records
    # its activation, and is not refused as an unfinished activation.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        state["running"]["Config"]["Labels"]["org.pseudolife.engine"] = "rust"
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-stack"]
        if env_file:
            args += ["--env-file", str(repo / "ops/.env")]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 0, result.stdout + result.stderr
        assert "no valid accepted activation" not in result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        pulled = [a[-1] for a in state["calls"] if a[:1] == ["pull"]]
        assert pulled == ["ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"], pulled
        assert stages(state) == ["pull", "backup", "tag", "up"], stages(state)
        labels = _labels(state_path)
        assert labels["org.pseudolife.engine"] == "rust" and labels["org.pseudolife.release"] == "0.21.1"
        accepted = json.loads(_accepted(env).read_text())["services"][SERVICE]["labels"]
        assert accepted["org.pseudolife.activation"] == labels["org.pseudolife.activation"]


@pytest.mark.parametrize("label", ["activation", "release"])
def test_a_labelled_unaccepted_rust_daemon_is_still_refused(tmp_path, label):
    # The near miss: a Rust daemon that carries an activation or a release
    # label came from update or an installer, and without its accepted record
    # it is an unfinished activation, refused as before.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["rust_published"] = True
        labels = state["running"]["Config"]["Labels"]
        labels["org.pseudolife.engine"] = "rust"
        labels["org.pseudolife." + label] = "a" * 32 if label == "activation" else "0.21.0"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "no valid accepted activation" in result.stdout + result.stderr
        assert not stages(json.loads(state_path.read_text()))


@pytest.mark.parametrize("platform", ["linux", "windows"])
@pytest.mark.parametrize("round_name", ["engine-rust", "engine-rust-then-plain", "plain"])
def test_python_updater_host_files_are_written_byte_for_byte(tmp_path, platform, round_name):
    home = tmp_path / "home"
    home.mkdir()
    state_path = home / "fixture-state.json"
    state_path.write_text(json.dumps({"calls": []}))
    captured = _as_python_updater_left_it(state_path, round_name, platform)
    spelled = json.dumps(str(home))[1:-1]
    # A plain round writes no data files (its update lock is left out of the capture).
    assert bool(captured["files"]) is (round_name != "plain")
    for relative, body in captured["files"].items():
        expected = body.replace("{HOME}", spelled if relative.endswith(".json") else str(home))
        assert (home / relative).read_bytes() == expected.encode("utf-8"), relative
    if platform == "windows" and captured["files"]:
        assert any("\r\n" in body for body in captured["files"].values())
    assert not any("\r\r\n" in body for body in captured["files"].values())


def test_python_updater_host_capture_is_the_round_it_names():
    # Both platforms: each runs the replay cases with its own capture.
    assert sorted(PYTHON_UPDATER_HOSTS) == ["linux", "windows"]
    for rounds in PYTHON_UPDATER_HOSTS.values():
        assert sorted(rounds) == ["engine-rust", "engine-rust-then-plain", "plain"]
        rust, plain = rounds["engine-rust"], rounds["plain"]
        kept = rounds["engine-rust-then-plain"]
        assert "--engine" not in kept["args"]
        assert kept["state"]["running"]["Config"]["Labels"]["org.pseudolife.engine"] == "rust"
        assert rust["args"][:2] == ["--engine", "rust"] and "--engine" not in plain["args"]
        assert rust["state"]["running"]["Config"]["Labels"]["org.pseudolife.engine"] == "rust"
        assert "org.pseudolife.engine" not in plain["state"]["running"]["Config"]["Labels"]
        assert rust["state"]["deployed"] is plain["state"]["deployed"] is True


def test_native_updater_follows_the_python_updaters_rust_selection(tmp_path):
    """A plain native update keeps the Rust engine the Python updater chose."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _as_python_updater_left_it(state_path, "engine-rust")
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--reinstall", "--daemon-only", "--json",
                                             "--health-retries", "1", "--rollback-tag", "pre-round-1"])
        assert result.returncode == 0, result.stdout + result.stderr
        # A real reinstall over the Python updater's host: backup, rollback
        # tag and a recreated daemon, in this run's own call log.
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "up"]
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


def test_native_updater_keeps_the_rust_a_python_update_kept(tmp_path):
    """A plain native update keeps the Rust engine a plain Python update kept
    (after its own --engine rust round)."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _as_python_updater_left_it(state_path, "engine-rust-then-plain")
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--reinstall",
                                             "--daemon-only", "--json", "--health-retries", "1",
                                             "--rollback-tag", "pre-round-2"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "up"]
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


def test_native_updater_moves_the_python_host_a_plain_python_update_left(tmp_path):
    """The native updater completes over a host a plain Python update left,
    and moves it to Rust: the Python daemon is retired."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _as_python_updater_left_it(state_path, "plain")
        args = ["--tag", "0.21.1", "--daemon-only", "--reinstall", "--json",
                "--health-retries", "1", "--rollback-tag", "pre-round-1"]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert stages(state) == ["pull", "backup", "tag", "up"]
        assert state["running"]["Config"]["Labels"]["org.pseudolife.engine"] == "rust"


@pytest.mark.parametrize("mode", ["release", "checkout"])
def test_plain_update_accepts_tokenless_host_and_scaffolded_env(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode=mode) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["environment"].pop("PSEUDOLIFE_MCP_TOKEN")
        state["running"]["Config"]["Env"] = [entry for entry in state["running"]["Config"]["Env"]
                                             if not entry.startswith("PSEUDOLIFE_MCP_TOKEN=")]
        state_path.write_text(json.dumps(state))
        if mode == "checkout":
            (repo / "ops/.env").unlink()
            (repo / "ops/.env.example").write_text("# PSEUDOLIFE_MCP_TOKEN=\n")
        args = ["--tag", "0.21.1", "--daemon-only"] if mode == "release" else [
            "--checkout", str(repo), "--no-test-login", "--no-cache-prune"]
        result = run_arm(repo, env, binary, [*args, "--json", "--health-retries", "1"])
        if mode == "release":
            # The explicit move names the same way out.
            explicit = run_arm(repo, env, binary, ["--engine", "rust", *args, "--json", "--health-retries", "1"])
            assert explicit.returncode == 2, explicit.stdout + explicit.stderr
            assert "--allow-auth-change" in explicit.stdout, explicit.stdout
            # The move to Rust needs a bearer, which only the explicit handover
            # adds; the Python daemon is left as it was.
            assert result.returncode == 2, result.stdout + result.stderr
            assert "the engine health gate needs bearer auth" in result.stdout
            assert "--allow-auth-change" in result.stdout
            assert not stages(json.loads(state_path.read_text()))
            return
        assert result.returncode == 0, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text()))[-2:] == ["tag", "up"]
        assert not (repo / "ops/.env").exists()


def test_plain_release_refuses_to_move_an_unhealthy_python_daemon(tmp_path):
    # The move reads the running bank first, so an unhealthy Python daemon is
    # left as it was (it used to be updated in place on Python).
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "stopped") as (repo, env, state_path):
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "does not answer healthy" in result.stdout and "docker start pseudolife-mcp-postgres" in result.stdout
        assert "was left as it was and nothing was deployed" in result.stdout
        assert "backup" not in stages(json.loads(state_path.read_text()))


@pytest.mark.parametrize("setup_reply,missing", [
    ('{"problem":null,"keys":[{"state":"active"}]}', False),
    ('{"problem":null,"keys":[]}', True),
    ('{"problem":null,"keys":null}', False),
    ('unreadable', False),
])
def test_maintainer_setup_check_uses_recreated_checkout_container(tmp_path, setup_reply, missing):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(setup_reply=setup_reply, replacement_id="second-project-new-daemon")
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--no-test-login", "--no-cache-prune", "--json", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert ("passkeys are not set up" in result.stdout) is missing
        calls = json.loads(state_path.read_text())["calls"]
        checks = [args for args in calls if "pseudolife_memory.maintainer_setup" in args or "--host-state" in args]
        assert checks and all("second-project-new-daemon" in args for args in checks)
        assert not any("pseudolife-mcp-daemon" in args for args in calls)


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("container", [None, "second-project-daemon", "missing-daemon"])
def test_maintainer_setup_explicit_container_scope(tmp_path, native, container):
    binary = _native_binary() if native else None
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        command = [binary, "maintainer", "setup", "--check"]
        if container is not None:
            command += ["--container", container]
        result = subprocess.run(command, env=env, cwd=repo, capture_output=True, text=True, timeout=30)
        if container == "missing-daemon":
            assert result.returncode == 2
            assert "--container" in result.stderr and "docker ps" in result.stderr
        else:
            assert result.returncode == 0, result.stdout + result.stderr
            assert result.stdout == "maintainer passkeys: in place\n"
            assert result.stderr == ""
        calls = json.loads(state_path.read_text())["calls"]
        assert calls and all((container or "pseudolife-mcp-daemon") in args for args in calls)
        if container == "missing-daemon":
            assert not any(args[0] == "exec" for args in calls)


def test_native_unattended_rechecks_board_after_backup_before_tagging(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.1", "--json"])
        assert result.returncode == 4, result.stdout + result.stderr
        assert "active" in result.stdout
        assert stages(json.loads(state_path.read_text())) == ["pull", "backup"]


def test_release_retains_original_project_directory_for_relative_mounts(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        override = repo / "ops/docker-compose.override.yml"
        override.write_text("services:\n  pseudolife-daemon:\n    volumes:\n      - ./config.yaml:/data/config.yaml:ro\n")
        (repo / "ops/config.yaml").write_text("fixture: true\n")
        state = json.loads(state_path.read_text())
        state["relative_mount"] = True
        state["running"]["Config"]["Labels"]["com.docker.compose.project.config_files"] += "," + str(override)
        state["running"]["Mounts"].append({"Type": "bind", "Source": str(repo / "ops/config.yaml"),
                                            "Destination": "/data/config.yaml", "RW": False})
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        for args in calls:
            if args[:1] == ["compose"] and ("config" in args or "up" in args):
                assert args[args.index("--project-directory") + 1] == str(repo / "ops")


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("layout", ["stack", "packaged", "old-archive"])
def test_release_keeps_a_stack_file_that_only_shares_a_shipped_name(tmp_path, native, layout):
    # A stack manager (Portainer: /data/compose/<id>/docker-compose.yml)
    # labels its own docker-compose.yml. Native release mode replaced every
    # file of a shipped name with the release archive's copy, losing that
    # stack's settings; only a packaged copy (a checkout's ops/) is replaced.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        if layout == "stack":
            stack = tmp_path / "portainer/compose/12"
            stack.mkdir(parents=True)
            (stack / "docker-compose.yml").write_text("services:\n  pseudolife-daemon: {}\n")
            labels["com.docker.compose.project.config_files"] = str(stack / "docker-compose.yml")
            labels["com.docker.compose.project.working_dir"] = str(stack)
        if layout == "old-archive":
            # An archive an earlier run wrote under another home: still packaged.
            old = tmp_path / "old-home/.local/share/pseudolife-mcp/compose/0.21.0"
            old.mkdir(parents=True)
            for name in ("docker-compose.yml", "docker-compose.ghcr.yml"):
                (old / name).write_text("services:\n  pseudolife-daemon: {}\n")
            labels["com.docker.compose.project.config_files"] = ",".join(
                str(old / name) for name in ("docker-compose.yml", "docker-compose.ghcr.yml"))
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                          "--rollback-tag", "pre-stack"])
        assert result.returncode == 0, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        up = next(a for a in calls if a[:1] == ["compose"] and "up" in a)
        files = [up[i + 1] for i, v in enumerate(up[:-1]) if v == "-f"]
        bases = [v for v in files if Path(v).name == "docker-compose.yml"]
        ghcr = [v for v in files if Path(v).name == "docker-compose.ghcr.yml"]
        if layout == "stack":
            # The stack's own file, no second base beside it, and the image
            # overlay after it.
            assert bases == [str(stack / "docker-compose.yml")], files
            assert len(ghcr) == 1 and files.index(ghcr[0]) > files.index(bases[0]), files
        elif native:
            # A packaged copy is replaced by this release's verified archive.
            archive = Path(ghcr[0]).parent
            assert archive.name == "0.21.1" and archive.parent.name == "compose", files
            assert [Path(v) for v in bases] == [archive / "docker-compose.yml"], files
            assert files[0] == bases[0] and files.index(ghcr[0]) > files.index(bases[0]), files


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_refuses_when_a_labelled_override_beside_ops_is_missing(tmp_path, native):
    # Review (Opus): a missing override in a checkout's ops/ was exempt
    # because its directory looked packaged; only a shipped file's packaged
    # copy is the archive's to replace. The Python updater already refused.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        missing = repo / "ops/docker-compose.engine-local.yml"
        state["running"]["Config"]["Labels"]["com.docker.compose.project.config_files"] += "," + str(missing)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "docker-compose.engine-local.yml" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("native", [True], ids=["native"])
def test_release_refuses_when_a_stack_file_is_missing_on_this_host(tmp_path, native):
    # Portainer records /data/compose/<id>/docker-compose.yml, a path inside
    # its own container. The release's files would replace the stack's
    # configuration, so both updaters refuse before changing anything.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        stack = tmp_path / "portainer-only/compose/12"
        labels["com.docker.compose.project.config_files"] = str(stack / "docker-compose.yml")
        labels["com.docker.compose.project.working_dir"] = str(repo / "ops")
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary if native else None,
                         ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "unavailable on this host" in result.stdout and "Nothing was changed" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("native", [True], ids=["native"])
@pytest.mark.parametrize("engine", ["", "rust"])
def test_release_keeps_a_user_override_whose_name_looks_like_an_engine_overlay(tmp_path, native, engine):
    # A user's own Compose override named docker-compose.engine-*.yml beside
    # the project was dropped as if it were one of the updater's overlays,
    # losing its settings on recreation. Only the updater's own directory holds those.
    binary = _native_binary()
    if native and not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        override = repo / "ops/docker-compose.engine-local.yml"
        override.write_text('services:\n  pseudolife-daemon:\n    environment:\n      FIXTURE_LOCAL: "1"\n')
        stale = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/docker-compose.engine-candidate-old.json"
        stale.parent.mkdir(parents=True, exist_ok=True)
        stale.write_text("{}")
        state = json.loads(state_path.read_text())
        state["running"]["Config"]["Labels"]["com.docker.compose.project.config_files"] += (
            "," + str(override) + "," + str(stale))
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1", "--rollback-tag", "pre-own"]
        if engine:
            args = ["--engine", engine, *args]
        result = run_arm(repo, env, binary if native else None, args)
        assert result.returncode == 0, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        up = next(a for a in calls if a[:1] == ["compose"] and "up" in a)
        assert str(override) in up, up
        # The updater's own stale candidate is still never reused.
        assert str(stale) not in up, up


@pytest.mark.parametrize("mode", ["release", "checkout"])
def test_changed_mount_or_wrong_checkout_endpoint_refuses_before_backup(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode=mode) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["volumes"].append({
            "type": "bind", "source": str(repo / "bundle/config.yaml"), "target": "/data/config.yaml", "read_only": True})
        state["running"]["Mounts"].append({"Type": "bind", "Source": str(repo / "ops/config.yaml"),
                                            "Destination": "/data/config.yaml", "RW": False})
        state_path.write_text(json.dumps(state))
        args = ["--tag", "0.21.1"] if mode == "release" else ["--checkout", str(repo)]
        result = run_arm(repo, env, binary, [*args, "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "mount" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("rollback_state", ["kept", "none"])
def test_plain_checkout_unavailable_rollback_prints_recovery(tmp_path, rollback_state):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "health", "checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["images"] = {} if rollback_state == "none" else {"pseudolife-daemon:0.21.0": "sha256:unvalidated"}
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-backup", "--no-test-login",
                                            "--no-cache-prune", "--health-retries", "1"])
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert report["rollback"]["state"] == rollback_state
        assert "docker compose" in result.stdout
        assert ("surviving rollback tag" if rollback_state == "kept" else "Restore the previous checkout") in result.stdout


def test_plain_checkout_allows_a_forwarded_health_endpoint(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["ports"][0]["published"] = "1"
        state_path.write_text(json.dumps(state))
        state["config"]["services"][SERVICE]["ports"][0]["host_ip"] = "0.0.0.0"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text()))[-1] == "up"


@pytest.mark.parametrize("missing", ["missing_sums", "missing_bundle", "missing_checksum"])
def test_release_without_native_bundle_names_a_release_that_ships_one(tmp_path, missing):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state[missing] = True
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--reinstall", "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        # The retired Python updater is no longer offered (1 December 2026).
        assert "--tag a release that ships pseudolife-compose-" in result.stdout, result.stdout
        assert "Python updater" not in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("engine", ["python", "rust"])
def test_discovered_checkout_backup_policy_uses_effective_engine(tmp_path, engine):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, "missing_state", "checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        labels.update({"org.pseudolife.engine": engine, "org.pseudolife.checkout": str(repo),
                       "org.pseudolife.activation": "accepted-fixture"})
        state_path.write_text(json.dumps(state))
        accepted = repo / "data/update-engine" / ("docker-compose.engine.json" if engine == "rust" else "docker-compose.python-accepted.json")
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        args = [] if engine == "rust" else ["--checkout", str(repo), "--no-test-login", "--no-cache-prune"]
        result = run_arm(repo, env, binary, [*args, "--json", "--health-retries", "1"])
        if engine == "rust":
            assert result.returncode != 0, result.stdout + result.stderr
            assert "state" in result.stdout
            # The Rust engine builds and provisions before its backup.
            assert stages(json.loads(state_path.read_text())) == ["tag", "build", "backup"]
        else:
            assert result.returncode == 0, result.stdout + result.stderr
            assert "continuing with the complete SQL dump" in result.stdout


def test_a_tokenless_python_activation_is_told_the_bearer_handover(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        labels.update({"org.pseudolife.engine": "python", "org.pseudolife.release": "0.21.0",
                       "org.pseudolife.activation": "accepted-fixture"})
        state["config"]["services"][SERVICE]["environment"].pop("PSEUDOLIFE_MCP_TOKEN")
        state["running"]["Config"]["Env"] = [entry for entry in state["running"]["Config"]["Env"]
                                             if not entry.startswith("PSEUDOLIFE_MCP_TOKEN=")]
        state_path.write_text(json.dumps(state))
        accepted = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/docker-compose.release-accepted.json"
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"])
        # An accepted Python activation no longer keeps Python, and the move
        # needs the bearer it lacks: the refusal names the handover.
        assert result.returncode == 2, result.stdout + result.stderr
        assert "the engine health gate needs bearer auth" in result.stdout
        assert "--allow-auth-change" in result.stdout
        assert _labels(state_path)["org.pseudolife.engine"] == "python"


def test_plain_checkout_refuses_a_container_from_another_project(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["running"]["Config"]["Labels"]["com.docker.compose.project"] = "other-project"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "project" in result.stdout and "engine verification" not in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


def test_release_with_native_bundle_is_not_rejected_by_version_cutoff(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["target_version"] = "0.21.0"
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.0", "--reinstall", "--daemon-only", "--json", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr


@pytest.mark.parametrize("previous", ["bind", "volume"])
@pytest.mark.parametrize("replacement", ["tmpfs", "anonymous"])
def test_ephemeral_mount_cannot_replace_persistent_contents(tmp_path, previous, replacement):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        desired = {"type": "tmpfs" if replacement == "tmpfs" else "volume", "target": "/cache"}
        state["config"]["services"][SERVICE]["volumes"].append(desired)
        state["running"]["Mounts"].append({"Type": previous, "Destination": "/cache", "RW": False,
                                            "Source": "/persistent/cache", "Name": "persistent-cache" if previous == "volume" else ""})
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "/cache" in result.stdout and "restore" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("previous", ["tmpfs", "anonymous", "absent"])
@pytest.mark.parametrize("replacement", ["tmpfs", "anonymous"])
def test_ephemeral_mount_remains_safe_to_recreate(tmp_path, previous, replacement):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["volumes"].append({
            "type": "tmpfs" if replacement == "tmpfs" else "volume", "target": "/cache"})
        if previous != "absent":
            state["running"]["Mounts"].append({"Type": "tmpfs" if previous == "tmpfs" else "volume",
                                                "Name": "generated", "Source": "/docker/generated", "Destination": "/cache", "RW": True})
        if previous == "anonymous":
            state["running"]["HostConfig"] = {"Mounts": [{"Type": "volume", "Target": "/cache"}]}
            state["volume_inspections"] = {"generated": [{"Name": "generated", "Labels": {"com.docker.volume.anonymous": ""}}]}
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert stages(json.loads(state_path.read_text()))[-1] == "up"


@pytest.mark.parametrize("declared_named", [False, True], ids=["anonymous", "declared-named"])
def test_inherited_anonymous_volume_survives_second_update(tmp_path, declared_named):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode="checkout") as (repo, env, state_path):
        name = "a" * 64
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["volumes"].append({"type": "volume", "target": "/cache"})
        state["running"]["Mounts"].append({"Type": "volume", "Name": name,
            "Source": f"/var/lib/docker/volumes/{name}/_data", "Destination": "/cache", "RW": True})
        state["running"]["HostConfig"] = {"Mounts": [{"Type": "volume", "Target": "/cache"}]}
        state["volume_inspections"] = {name: [{"Name": name, "Labels": {"com.docker.volume.anonymous": ""}}]}
        state_path.write_text(json.dumps(state))
        args = ["--checkout", str(repo), "--json", "--no-test-login", "--no-cache-prune", "--health-retries", "1"]
        first = run_arm(repo, env, binary, args)
        assert first.returncode == 0, first.stdout + first.stderr
        state = json.loads(state_path.read_text())
        assert stages(state)[-1] == "up"
        # Docker's second-generation inspect names the inherited anonymous
        # volume even though Compose still declares only its destination.
        state["running"]["HostConfig"]["Mounts"][0]["Source"] = name
        if declared_named:
            state["config"]["volumes"]["cache"] = {"name": name}
        state["calls"] = []
        state_path.write_text(json.dumps(state))
        second = run_arm(repo, env, binary, args)
        assert second.returncode == (2 if declared_named else 0), second.stdout + second.stderr
        calls = stages(json.loads(state_path.read_text()))
        if declared_named:
            assert "/cache" in second.stdout and "restore" in second.stdout
            assert calls == []
        else:
            assert calls[-1] == "up"
            third = run_arm(repo, env, binary, args)
            assert third.returncode == 0, third.stdout + third.stderr
            assert stages(json.loads(state_path.read_text())).count("up") == 2


def test_nonexistent_release_does_not_recommend_another_updater(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(missing_sums=True, missing_release=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "9.9.9", "--daemon-only", "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "9.9.9" in result.stdout and "published" in result.stdout
        assert "Python updater" not in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("mode", ["checkout", "release", "engine"])
@pytest.mark.parametrize("evidence", ["external", "inspect-failed", "malformed", "wrong-name", "missing-name", "unresolved-named-set"])
def test_anonymous_mount_requires_docker_volume_provenance(tmp_path, mode, evidence):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path, mode=mode) as (repo, env, state_path):
        name = "a" * 64
        state = json.loads(state_path.read_text())
        state["config"]["services"][SERVICE]["volumes"].append({"type": "tmpfs", "target": "/cache"})
        state["running"]["Mounts"].append({"Type": "volume", "Name": name,
            "Source": f"/var/lib/docker/volumes/{name}/_data", "Destination": "/cache", "RW": True})
        configured = {"Type": "volume", "Target": "/cache", "Source": name}
        state["running"]["HostConfig"] = {"Mounts": [configured]}
        record = {"Name": name, "Labels": {"com.docker.volume.anonymous": ""}}
        if evidence == "external":
            record["Labels"] = {}
        elif evidence == "inspect-failed":
            state["volume_inspect_failure"] = True
        elif evidence == "wrong-name":
            record["Name"] = "another-volume"
        elif evidence == "missing-name":
            state["running"]["Mounts"][-1].pop("Name")
            configured.pop("Source")
        elif evidence == "unresolved-named-set":
            state["config"]["volumes"]["unresolved"] = {}
            configured.pop("Source")
        state["volume_inspections"] = {name: {} if evidence == "malformed" else [record]}
        state_path.write_text(json.dumps(state))
        args = ["--json", "--daemon-only", "--health-retries", "1"]
        if mode == "release":
            args += ["--tag", "0.21.1"]
        else:
            args += ["--checkout", str(repo), "--no-test-login", "--no-cache-prune"]
            if mode == "engine":
                args += ["--engine", "rust"]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 2, result.stdout + result.stderr
        assert "/cache" in result.stdout and "declare" in result.stdout and "recreate" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


# The ownership order rule (cli::ownership, update/ownership.rs): probe
# first; repair the model cache if it needs it; a state volume the daemon
# account cannot use is backed up through the old container first and only
# then repaired; with no container able to read it, repaired then backed up.
def ownership_stages(state):
    """Every stage, with the ownership helpers named by what they do."""
    result = []
    for args in state["calls"]:
        if args[:1] == ["run"] and "--probe-access" in args:
            result.append("probe")
        elif args[:1] == ["run"] and "--list-root-owned" in args:
            roots = args[args.index("--list-root-owned") + 1:]
            result.append("list " + " ".join(roots))
        elif args[:1] == ["run"] and "--repair-ownership" in args:
            roots = args[args.index("--repair-ownership") + 1:]
            result.append("repair " + " ".join(roots))
        elif args[:1] == ["run"] and "check-config" in args:
            result.append("check-config")
        elif args[:1] == ["run"] and "provision" in args:
            result.append("provision")
        else:
            result.extend(stages({"calls": [args]}))
    return result


def ownership_host(tmp_path, mode, unusable=(), user="", running=True, models=False, failure=""):
    context = host(tmp_path, failure, mode)
    repo, env, state_path = context.__enter__()
    state = json.loads(state_path.read_text())
    state["ownership"] = {"unusable": [list(entry) for entry in unusable]}
    state["running"]["Config"]["User"] = user
    state["running"]["State"]["Running"] = running
    if models:
        state["running"]["Mounts"].append({"Type": "volume", "Name": "fixture-models", "Destination": "/models", "RW": True})
        state["running"]["Config"]["Env"].append("PSEUDOLIFE_DAEMON_MODELS_DIR=/models")
        # The project declares the same cache, so the mount identity holds.
        daemon = state["config"]["services"][SERVICE]
        daemon["volumes"].append({"type": "volume", "source": "models", "target": "/models"})
        daemon["environment"]["PSEUDOLIFE_DAEMON_MODELS_DIR"] = "/models"
        state["config"]["volumes"]["models"] = {"name": "fixture-models"}
        state["volume_inspections"]["fixture-models"] = [{"Name": "fixture-models"}]
    state_path.write_text(json.dumps(state))
    return context, repo, env, state_path


def ownership_args(mode, repo):
    common = ["--json", "--no-cache-prune", "--health-retries", "1", "--health-delay-ms", "0"]
    if mode == "release":
        return [*common, "--tag", "0.21.1", "--daemon-only"]
    if mode == "engine":
        # A checkout's engine selection: update::engine::deploy.
        return [*common, "--checkout", str(repo), "--no-test-login", "--engine", "rust"]
    return [*common, "--checkout", str(repo), "--no-test-login"]


def root_helpers(state):
    return [call for call in state["calls"] if "--cap-add" in call or "0:0" in call]


@pytest.mark.parametrize("mode", ["release", "checkout", "engine"])
def test_a_healthy_host_probes_before_any_change_and_runs_no_root_container_for_ownership(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, mode)
    try:
        result = run_arm(repo, env, binary, ownership_args(mode, repo))
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        seen = ownership_stages(state)
        # Only the image pull (which changes no volume) may come first.
        assert [s for s in seen if s != "pull"][0] == "probe", seen
        assert seen.count("probe") == 1 and not any(s.startswith("repair") for s in seen), seen
        assert root_helpers(state) == []
        probe = next(call for call in state["calls"] if "--probe-access" in call)
        assert probe[probe.index("--user") + 1] == "10001:10001"
        assert probe[probe.index("--cap-drop") + 1] == "ALL"
        assert "--read-only" in probe and probe[probe.index("--network") + 1] == "none"
        assert not (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "ownership-repair").exists()
    finally:
        context.__exit__(None, None, None)


def test_a_model_cache_is_listed_repaired_and_reprobed_and_the_state_is_untouched(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "release", unusable=[("0", "/models/m")], models=True)
    try:
        result = run_arm(repo, env, binary, ownership_args("release", repo))
        assert result.returncode == 0, result.stdout + result.stderr
        seen = ownership_stages(json.loads(state_path.read_text()))
        # The pull and the schema check change nothing and come first; the
        # undo list is written before the change, which is reprobed.
        start = seen.index("probe")
        assert seen.index("pull") < start, seen
        assert seen[start:start + 4] == ["probe", "list /models", "repair /models", "probe"], seen
        assert seen.index("repair /models") < seen.index("backup"), seen
        assert "repair /data" not in seen and "list /data" not in seen
        logs = list((Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "ownership-repair").iterdir())
        assert [log.name.endswith("-models.log") for log in logs] == [True]
        assert logs[0].read_text().endswith("0:0\t/models/m\n")
        assert "model volume" in result.stdout and str(logs[0]).replace("\\", "\\\\") in result.stdout
    finally:
        context.__exit__(None, None, None)


@pytest.mark.parametrize("mode", ["release", "checkout", "engine"])
def test_an_unusable_state_volume_is_backed_up_through_the_old_container_before_its_repair(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, mode, unusable=[("0", "/data/old")])
    try:
        result = run_arm(repo, env, binary, ownership_args(mode, repo))
        assert result.returncode == 0, result.stdout + result.stderr
        seen = ownership_stages(json.loads(state_path.read_text()))
        assert seen.count("backup") == 1, seen
        assert seen.index("probe") < seen.index("backup") < seen.index("list /data") < seen.index("repair /data") < seen.index("up"), seen
        # The repair is followed by its own probe, which found nothing left.
        assert seen[seen.index("repair /data") + 1] == "probe", seen
        log = next((Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "ownership-repair").iterdir())
        assert log.read_text().endswith("0:0\t/data/old\n")
        assert "state volume" in result.stdout
    finally:
        context.__exit__(None, None, None)


@pytest.mark.parametrize("user,running,first", [("10001:10001", True, "repair /data"), ("", False, "backup"),
                                                  ("10001:10001", False, "backup")])
def test_state_only_a_running_daemon_account_container_holds_is_repaired_before_the_backup(tmp_path, user, running, first):
    """A running container that already is the daemon account cannot archive
    root's files: repair, then back up. A stopped one is archived through
    the uid-0 read-only state helper first, as on a root-run host."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "checkout", unusable=[("0", "/data/old")], user=user, running=running)
    try:
        result = run_arm(repo, env, binary, ownership_args("checkout", repo))
        assert result.returncode == 0, result.stdout + result.stderr
        seen = ownership_stages(json.loads(state_path.read_text()))
        assert "repair /data" in seen and "backup" in seen, seen
        other = "backup" if first == "repair /data" else "repair /data"
        assert seen.index(first) < seen.index(other), seen
    finally:
        context.__exit__(None, None, None)


@pytest.mark.parametrize("mode", ["release", "checkout"])
def test_a_second_failed_probe_refuses_with_the_path_and_changes_nothing_more(tmp_path, mode):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    # uid 999 owns it: a repair of uid-0 entries cannot help.
    context, repo, env, state_path = ownership_host(tmp_path, mode, unusable=[("999", "/data/theirs")])
    try:
        result = run_arm(repo, env, binary, ownership_args(mode, repo))
        assert result.returncode != 0, result.stdout + result.stderr
        assert "/data/theirs" in result.stdout and "Give it to 10001:10001" in result.stdout
        assert "nothing was deployed" in result.stdout
        seen = ownership_stages(json.loads(state_path.read_text()))
        # Nothing root-owned to list: no chown helper, only the probe again.
        after = seen[seen.index("list /data") + 1:]
        assert after == ["probe"], seen
        assert "repair /data" not in seen
        assert seen.index("backup") < seen.index("list /data"), seen
    finally:
        context.__exit__(None, None, None)


def test_no_backup_with_an_unusable_state_volume_refuses_before_any_repair(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "release", unusable=[("0", "/data/old"), ("0", "/models/m")], models=True)
    try:
        # A Rust host: on a Python one --no-backup is refused before this guard.
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, [*ownership_args("release", repo), "--no-backup"])
        assert result.returncode != 0, result.stdout + result.stderr
        assert "--no-backup" in result.stdout and "/data/old" in result.stdout
        state = json.loads(state_path.read_text())
        assert ownership_stages(state) == ["pull", "probe"]
        assert root_helpers(state) == []
    finally:
        context.__exit__(None, None, None)


def test_a_state_archive_that_cannot_be_made_stops_before_the_repair(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "checkout", unusable=[("0", "/data/old")], failure="missing_state")
    try:
        for name in ("backup.sh", "backup.ps1"):
            (repo / "ops" / name).unlink(missing_ok=True)
        result = run_arm(repo, env, binary, ownership_args("checkout", repo))
        assert result.returncode != 0, result.stdout + result.stderr
        assert "ownership was not repaired" in result.stdout or "state volume backup" in result.stdout
        state = json.loads(state_path.read_text())
        assert not any(s.startswith("repair") for s in ownership_stages(state))
        assert root_helpers(state) == []
    finally:
        context.__exit__(None, None, None)


@pytest.mark.parametrize("code", [127, 70, 1])
def test_a_probe_that_cannot_run_refuses_before_anything_changes(tmp_path, code):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY to the built native CLI")
    context, repo, env, state_path = ownership_host(tmp_path, "release")
    try:
        state = json.loads(state_path.read_text())
        state["ownership"]["probe_code"] = code
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ownership_args("release", repo))
        assert result.returncode != 0, result.stdout + result.stderr
        assert "cannot check whether the daemon account can use its volumes" in result.stdout
        state = json.loads(state_path.read_text())
        assert ownership_stages(state) == ["pull", "probe"]
        # The failed helper is removed by its name.
        probe = next(call for call in state["calls"] if "--probe-access" in call)
        assert ["rm", "-f", "-v", probe[probe.index("--name") + 1]] in state["calls"]
    finally:
        context.__exit__(None, None, None)
TUNNEL_OWNER = "PseudolifeTunnelOwner:" + "3c3b30db37fcc1368d48917c2405a0b06b94add3faba142553cb8649e81527d7"


def _python_client_with_tunnel_service(env):
    """A machine on the Python client: its stable launcher is the Python
    selector, Claude Code runs it, and `tunnel service install` registered a
    systemd user unit for profile `dot` (issue #1632). Returns the launcher
    and the unit."""
    home = Path(env["HOME"])
    launcher = Path(env["PSEUDOLIFE_SHIM_LAUNCHER"])
    launcher.write_text("#!/bin/sh\n# Python selector fixture\nexit 0\n")
    launcher.chmod(0o755)
    (home / ".claude.json").write_text(json.dumps(
        {"mcpServers": {"pseudolife-memory": {"type": "stdio", "command": str(launcher), "args": []}}}))
    unit = home / ".config/systemd/user/pseudolife-tunnel-dot.service"
    unit.parent.mkdir(parents=True)
    unit.write_text(f"# {TUNNEL_OWNER}\n[Unit]\nDescription=Optional Pseudolife MCP tunnel (dot)\n[Service]\n"
                    f"ExecStart=\"{launcher}\" \"tunnel\" \"run\" \"--profile\" \"dot\"\nRestart=on-failure\n"
                    "RestartSec=5\n[Install]\nWantedBy=default.target\n")
    # The host chose the Python daemon, so an update to the running release
    # has nothing to do.
    choice = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/engine-choice.json"
    choice.parent.mkdir(parents=True, exist_ok=True)
    choice.write_text('{"engine": "python"}\n')
    return launcher, unit


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
@pytest.mark.parametrize("clients_only", [False, True], ids=["release", "clients-only"])
def test_a_registered_tunnel_service_keeps_the_python_client_and_changes_nothing(tmp_path, clients_only):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        launcher, unit = _python_client_with_tunnel_service(env)
        before = {p: p.read_bytes() for p in (launcher, unit, Path(env["HOME"]) / ".claude.json")}
        args = ["--tag", "0.21.1", "--health-retries", "1", "--rollback-tag", "pre-tunnel"]
        if clients_only:
            args = ["--clients-only", *args]
        result = run_arm(repo, env, binary, args)
        assert result.returncode == 2, result.stdout + result.stderr
        out = result.stdout + result.stderr
        assert "this machine runs the Python client and a tunnel is registered to start by itself through it, so the client was not moved" in out, out
        assert "pseudolife-mcp tunnel run" not in out, out
        assert "the native client retired the tunnel command, so it cannot run or remove that registration." in out, out
        assert "pseudolife-mcp tunnel prints the rest of the cleanup" in out, out
        assert ("cannot run " "a tunnel yet") not in out, out
        assert f"systemd user unit {unit}" in out, out
        assert "Nothing was changed" in out, out
        assert stages(json.loads(state_path.read_text())) == [], "no pull, backup or recreate"
        assert {p: p.read_bytes() for p in before} == before, "launcher, unit and registration are byte-identical"
        assert not Path(env["PSEUDOLIFE_SHIM_RUNTIMES"]).exists(), "no runtime was installed"


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_an_update_with_nothing_to_do_is_not_refused_for_a_tunnel_service(tmp_path):
    # The running daemon already is the release and nothing else changes:
    # the client steps never run, so the launcher would not move (Codex).
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        _python_client_with_tunnel_service(env)
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.0", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert "nothing to do" in result.stdout, result.stdout
        assert "stays on the Python client" not in result.stdout + result.stderr


@contextmanager
def _client_machine(tmp_path):
    """A disposable client machine: no Docker, a loopback daemon that
    answers only /health with release 0.21.1 (a client update reads the
    daemon's release first), and every path the native client reads under
    its own home."""
    class Health(BaseHTTPRequestHandler):
        def do_GET(self):
            body = json.dumps({"status": "ok", "version": "0.21.1"}).encode()
            self.send_response(200 if self.path == "/health" else 404)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Health)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    home = tmp_path / "client-home"
    home.mkdir()
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("PSEUDOLIFE_", "XDG_", "CLAUDE_", "CODEX_"))}
    env.update(HOME=str(home), USERPROFILE=str(home), PATH=os.environ.get("PATH", ""),
               CODEX_HOME=str(home / "codex"),
               PSEUDOLIFE_DOCKER=str(home / "no-docker-here"),
               PSEUDOLIFE_MCP_DATA_DIR=str(home / "data"),
               PSEUDOLIFE_MCP_DAEMON_URL=f"http://127.0.0.1:{server.server_address[1]}",
               # Never the real release: past the guard a download is a 404.
               PSEUDOLIFE_RELEASE_BASE_URL=f"http://127.0.0.1:{server.server_address[1]}",
               PSEUDOLIFE_RELEASE_API_BASE_URL=f"http://127.0.0.1:{server.server_address[1]}/releases/tags",
               PSEUDOLIFE_SHIM_RUNTIMES=str(home / "runtimes"),
               PSEUDOLIFE_SHIM_LAUNCHER=str(home / "bin/pseudolife-mcp"))
    Path(env["PSEUDOLIFE_SHIM_LAUNCHER"]).parent.mkdir(parents=True)
    try:
        yield env
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_a_client_machine_with_a_tunnel_service_stays_on_the_python_client(tmp_path):
    # The update bridge's usual target: a client machine on the Python client.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _client_machine(tmp_path) as env:
        launcher, unit = _python_client_with_tunnel_service(env)
        before = launcher.read_bytes()
        result = subprocess.run([binary, "update", "--clients-only", "--tag", "0.21.1"], env=env, cwd=tmp_path,
                                capture_output=True, text=True, timeout=60)
        assert result.returncode == 2, result.stdout + result.stderr
        out = result.stdout + result.stderr
        assert "this machine runs the Python client and a tunnel is registered to start by itself through it, so the client was not moved" in out, out
        assert "first remove the autostart, then rerun it with PSEUDOLIFE_SHIM_ENGINE=native in front of it;" in out, out
        assert "PSEUDOLIFE_SHIM_ENGINE=python" not in out, out
        assert f"pseudolife-mcp tunnel service remove --profile dot). Registered: systemd user unit {unit}" in out, out
        assert launcher.read_bytes() == before
        assert not Path(env["PSEUDOLIFE_SHIM_RUNTIMES"]).exists()
        # The same machine with the unit removed moves on past the guard.
        unit.unlink()
        moved = subprocess.run([binary, "update", "--clients-only", "--tag", "0.21.1"], env=env, cwd=tmp_path,
                               capture_output=True, text=True, timeout=60)
        assert "this machine runs the Python client and a tunnel is registered to start by itself through it" not in moved.stdout + moved.stderr, moved.stdout + moved.stderr


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_runtime_install_refuses_the_move_before_reading_its_archive(tmp_path):
    # What both native installers run; they refuse on exit 3.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _client_machine(tmp_path) as env:
        launcher, _unit = _python_client_with_tunnel_service(env)
        (Path(env["HOME"]) / ".claude.json").unlink()   # the installer moves with no registration
        before = launcher.read_bytes()
        probe = subprocess.run([binary, "runtime", "install", "--check"], env=env, cwd=tmp_path,
                               capture_output=True, text=True, timeout=60)
        assert probe.returncode == 3, probe.stdout + probe.stderr
        assert "the native client retired the tunnel command, so it cannot run or remove that registration." in probe.stderr
        missing = tmp_path / "never-read"
        result = subprocess.run([binary, "runtime", "install", "--archive", str(missing / "a.tar.gz"),
                                 "--sha256sums", str(missing / "SHA256SUMS"), "--version", "0.21.1"],
                                env=env, cwd=tmp_path, capture_output=True, text=True, timeout=60)
        assert result.returncode == 3, result.stdout + result.stderr
        assert "runtime install refused: this machine runs the Python client and a tunnel is registered to start by itself through it, so the client was not moved" in result.stderr
        assert "first remove the autostart, then rerun the installer;" in result.stderr
        assert "PSEUDOLIFE_SHIM_ENGINE=python" not in result.stderr
        assert launcher.read_bytes() == before
        assert not Path(env["PSEUDOLIFE_SHIM_RUNTIMES"]).exists()


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_the_unit_under_home_is_found_when_userprofile_points_elsewhere(tmp_path):
    # A WSL session may export a Windows USERPROFILE beside HOME; the Python
    # client wrote the unit under HOME, so the guard reads it there.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _client_machine(tmp_path) as env:
        launcher, unit = _python_client_with_tunnel_service(env)
        elsewhere = tmp_path / "windows-profile"
        elsewhere.mkdir()
        env = {**env, "USERPROFILE": str(elsewhere),
               # The layout follows its own override, as the installers set it.
               "PSEUDOLIFE_SHIM_LAUNCHER": str(launcher)}
        # The registration is read where runtime::home() looks: USERPROFILE.
        (elsewhere / ".claude.json").write_text((Path(env["HOME"]) / ".claude.json").read_text())
        result = subprocess.run([binary, "update", "--clients-only", "--tag", "0.21.1"], env=env, cwd=tmp_path,
                                capture_output=True, text=True, timeout=60)
        assert result.returncode == 2, result.stdout + result.stderr
        assert f"Registered: systemd user unit {unit}" in result.stdout + result.stderr


@pytest.mark.skipif(sys.platform != "linux", reason="the systemd user unit is the Linux registration")
def test_an_unattended_update_with_a_tunnel_service_updates_the_daemon_alone(tmp_path):
    # The daemon is not left behind every night for a client-side service:
    # the scheduled run deploys exactly as --daemon-only would, leaves the
    # client on Python, and says why in its output, its log and its notice.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        launcher, unit = _python_client_with_tunnel_service(env)
        before = launcher.read_bytes()
        state = json.loads(state_path.read_text())
        state["no_board_peer"] = True  # an idle board: the unattended run proceeds
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        env["PSEUDOLIFE_SHIM_ENGINE"] = "native"
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1",
                                             "--rollback-tag", "pre-tunnel"])
        out = result.stdout + result.stderr
        assert result.returncode == 0, out
        observed = stages(json.loads(state_path.read_text()))
        assert "tag" in observed and observed[-1] == "up", observed
        assert launcher.read_bytes() == before, "the client was not moved"
        assert not Path(env["PSEUDOLIFE_SHIM_RUNTIMES"]).exists(), "no shim runtime was installed"
        assert "updating the client side" not in out, out
        assert '"shim"' not in result.stdout and '"plugin"' not in result.stdout, result.stdout
        warning = "this machine runs the Python client and a tunnel is registered to start by itself through it, so this unattended run updates the daemon alone and leaves the client as it is"
        assert warning in out, out
        assert "clients not moved: a tunnel autostart service keeps this machine on the Python client" in out, out
        assert "Start a new session to run on the new shim runtime" not in out, out
        log = (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "unattended-update.log").read_text()
        assert warning in log and f"systemd user unit {unit}" in log, log
        assert out.count("after 1 February 2027 may") >= 2


def test_unattended_python_host_at_the_newest_release_holds(tmp_path):
    # Nothing newer to deploy is not "nothing to do" on a Python host: the
    # Python daemon is retired, so the scheduled run asks for the attended move.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        state = json.loads(state_path.read_text())
        state.update(target_version="0.21.0", no_board_peer=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.0", "--json"])
        assert result.returncode == 4, result.stdout + result.stderr
        assert not stages(json.loads(state_path.read_text()))
        notice, = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
        assert "The Python daemon is retired" in notice, notice
        # The near miss: a Rust host at the newest release has nothing to do.
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.0", "--json"])
        assert result.returncode == 3, result.stdout + result.stderr


def test_an_inconclusive_rust_manifest_probe_leaves_the_move_to_the_pull(tmp_path):
    # `docker manifest inspect` that cannot ask (a registry proxy only the
    # engine has) is not "not published": the move goes on, and the pull
    # decides. A conclusive "manifest unknown" is refused (the unpublished row).
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state.update(rust_published=False, rust_manifest_denied=True)
        state_path.write_text(json.dumps(state))
        result = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1",
                                             "--rollback-tag", "pre-probe"])
        assert result.returncode == 0, result.stdout + result.stderr
        pulled = [a[-1] for a in json.loads(state_path.read_text())["calls"] if a[:1] == ["pull"]]
        assert pulled == ["ghcr.io/pseudogiant-xr/pseudolife-daemon-rust:0.21.1"], pulled
        assert _labels(state_path)["org.pseudolife.engine"] == "rust"


# --- The full hand-off (full-update-v1) --------------------------------------
# A release-mode update whose target is newer than the running updater runs
# the whole update with the target's own updater. The built binary cannot be
# both releases, so these rows serve a "newer release" whose client is a
# native stand-in (a compiled execv wrapper on POSIX, the distlib launcher on
# Windows) running STAND_IN, which records what it was handed and answers as
# the newer code; the rows that need the real binary as the child start it
# with the hand-off markers themselves.
NEWER = "9.0.0"
FULL_PROTOCOLS = ("client-handoff-v1", "full-update-v1")
STAND_IN_C = r'''#include <unistd.h>
int main(int argc, char **argv) {
    char *args[argc + 2];
    args[0] = PYTHON;
    args[1] = SCRIPT;
    for (int i = 1; i < argc; i++) args[i + 1] = argv[i];
    args[argc + 1] = 0;
    execv(PYTHON, args);
    return 127;
}
'''
STAND_IN = r'''import json, os, pathlib, signal, sys, time
cfg = json.loads(pathlib.Path(__file__).with_suffix(".json").read_text())
args = sys.argv[1:]
if args == ["update", "--native-capability"]:
    print("pseudolife-mcp native-update-v1")
    sys.exit(0)
if args == ["update", "--client-handoff-protocols"]:
    print(cfg["version"])
    print(" ".join(cfg["protocols"]))
    sys.exit(0)
record = {"argv": args, "pid": os.getpid(),
          "handoff": os.environ.get("PSEUDOLIFE_UPDATE_HANDOFF"),
          "report_env": os.environ.get("PSEUDOLIFE_UPDATE_HANDOFF_REPORT"),
          "stdin_tty": bool(sys.stdin) and sys.stdin.isatty()}
data = pathlib.Path(os.environ["PSEUDOLIFE_MCP_DATA_DIR"])
pid_file = data / "update.lock.pid"
record["lock_pid"] = pid_file.read_text().strip() if pid_file.exists() else None
with open(data / "update.lock", "a+b") as lock:
    try:
        if os.name == "nt":
            import msvcrt
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(lock, fcntl.LOCK_UN)
        record["lock_held"] = False
    except OSError:
        record["lock_held"] = True
out = pathlib.Path(cfg["record"])
deliveries = None
def save(**more):
    if deliveries is not None:
        # One byte per signal the kernel delivered, even when Python ran one
        # handler for two: how often this process was signalled.
        try:
            more["deliveries"] = len(os.read(deliveries, 64))
        except BlockingIOError:
            more["deliveries"] = 0
    with out.open("a", encoding="utf-8") as f:
        f.write(json.dumps({**record, **more}) + "\n")
def stop(signum, frame):
    # The child owns its cleanup: it outlasts the 5 s a killing parent allows.
    time.sleep(cfg.get("cleanup", 0))
    save(signal=signum, cleaned=True)
    if cfg.get("die_by_signal"):
        signal.signal(signum, signal.SIG_DFL)
        os.kill(os.getpid(), signum)
    sys.exit(128 + signum)
if cfg.get("wait_for"):
    deliveries, wakeup = os.pipe()
    os.set_blocking(deliveries, False)
    os.set_blocking(wakeup, False)
    signal.set_wakeup_fd(wakeup, warn_on_full_buffer=False)
    for signum in (signal.SIGINT, signal.SIGTERM):
        signal.signal(signum, stop)
    pathlib.Path(cfg["wait_for"] + ".ready").write_text(str(os.getpid()))
    deadline = time.monotonic() + 60
    while not os.path.exists(cfg["wait_for"]) and time.monotonic() < deadline:
        time.sleep(0.02)
if cfg.get("prompt"):
    print(cfg["prompt"], flush=True)
    record["answer"] = sys.stdin.readline().strip()
save()
if cfg.get("exec_client"):
    if os.name == "nt":
        import subprocess
        sys.exit(subprocess.call([cfg["exec_client"], *args]))
    os.execv(cfg["exec_client"], [cfg["exec_client"], *args])
print(f"fixture {cfg['version']} updater: the newer code ran the daemon step", flush=True)
if cfg.get("report") is not None and record["report_env"]:
    pathlib.Path(record["report_env"]).write_text(json.dumps(cfg["report"]))
sys.exit(cfg.get("exit", 0))
'''


def _platform_target():
    import platform
    machine = platform.machine().lower()
    arm = machine in ("arm64", "aarch64")
    if sys.platform.startswith("linux"):
        return "aarch64-unknown-linux-gnu" if arm else "x86_64-unknown-linux-gnu"
    if sys.platform == "darwin":
        return "aarch64-apple-darwin" if arm else "x86_64-apple-darwin"
    return "x86_64-pc-windows-msvc"


def _stand_in(directory):
    if os.name == "nt":
        return _program(directory / "stand-in", STAND_IN)
    compiler = shutil.which("cc") or shutil.which("gcc") or shutil.which("clang")
    if not compiler:
        pytest.skip("a C compiler builds the native stand-in")
    source = directory / "stand-in.py"
    source.write_text(STAND_IN, encoding="utf-8")
    (directory / "stand-in.c").write_text(STAND_IN_C)
    binary = directory / "stand-in"
    subprocess.run([compiler, "-o", str(binary), f'-DPYTHON="{sys.executable}"', f'-DSCRIPT="{source}"',
                    str(directory / "stand-in.c")], check=True, capture_output=True, timeout=120)
    return binary


def _newer_release(env, state_path, version=NEWER, protocols=FULL_PROTOCOLS, code=0, report="default",
                   archive="ok", **behaviour):
    """Publish `version` with a stand-in client at PSEUDOLIFE_NATIVE_ARCHIVE_URL."""
    from rust.ci import release_assets
    home = Path(env["HOME"])
    work = home / f"release-{version}"
    work.mkdir()
    binary = _stand_in(work)
    if report == "default":
        report = {"mode": "release", "tier": "docker", "target": version, "ok": code == 0, "exit_code": code,
                  "steps": [f"fixture {version} updater: the newer code ran the daemon step"],
                  "from_the_newer_release": {"kept": True}}
    (work / "stand-in.json").write_text(json.dumps(
        {"version": version, "protocols": list(protocols), "exit": code, "report": report,
         "record": str(home / "child-runs.jsonl"), **behaviour}))
    if archive == "not-native":
        binary = work / "notes.txt"
        binary.write_text("not an executable\n")
    packed = release_assets.package(binary, version, _platform_target(), work / "assets")
    digest = hashlib.sha256(packed.read_bytes()).hexdigest()
    if archive == "tampered":
        digest = hashlib.sha256(b"another archive").hexdigest()
    sums = work / "assets/SHA256SUMS"
    sums.write_text(f"{digest}  {packed.name}\n")
    state = json.loads(state_path.read_text())
    state["native"] = {"SHA256SUMS": str(sums)}
    if archive != "missing":
        state["native"][packed.name] = str(packed)
    state_path.write_text(json.dumps(state))
    env["PSEUDOLIFE_NATIVE_ARCHIVE_URL"] = env["PSEUDOLIFE_MCP_DAEMON_URL"] + "/native"
    return work


def _child_runs(env):
    path = Path(env["HOME"]) / "child-runs.jsonl"
    return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []


def _native_requests(env):
    path = Path(env["HOME"]) / "native-requests.log"
    return path.read_text().split() if path.exists() else []


def _client_untouched(env):
    """No runtime installed, no launcher written, no staging folder left."""
    runtimes = Path(env["PSEUDOLIFE_SHIM_RUNTIMES"])
    entries = sorted(p.name for p in runtimes.iterdir()) if runtimes.exists() else []
    assert entries in ([], [".staged"]), entries
    if (runtimes / ".staged").exists():
        assert not list((runtimes / ".staged").iterdir()), "a staging folder outlived the run"
    assert not Path(env["PSEUDOLIFE_SHIM_LAUNCHER"]).exists()


def _only_probes(state_path):
    """The parent's own Docker calls before a hand-off are read-only probes
    (tier, labels); anything else means this run's code went on."""
    calls = json.loads(state_path.read_text())["calls"]
    others = [c for c in calls if c[:2] != ["inspect", "-f"]]
    assert not others, others


def _version(binary):
    return subprocess.run([binary, "version"], capture_output=True, text=True, timeout=30).stdout.split()[1]


@contextmanager
def _held_update_lock(env):
    """The update lock as an updater that handed off holds it, with its pid."""
    data = Path(env["PSEUDOLIFE_MCP_DATA_DIR"])
    data.mkdir(parents=True, exist_ok=True)
    with open(data / "update.lock", "a+b") as lock:
        if os.name == "nt":
            import msvcrt
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        (data / "update.lock.pid").write_text(f"{os.getpid()}\n")
        try:
            yield str(os.getpid())
        finally:
            if os.name == "nt":
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)


@pytest.mark.parametrize("shape", ["plain", "json", "daemon-only", "unattended", "result-file"])
def test_a_newer_release_runs_the_whole_update_with_its_own_updater(tmp_path, shape):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state["no_board_peer"] = True
        state_path.write_text(json.dumps(state))
        code = {"json": 5, "result-file": 3}.get(shape, 0)
        _newer_release(env, state_path, code=code)
        args = {"plain": [], "json": ["--json"], "daemon-only": ["--daemon-only"],
                "unattended": ["--unattended", "--json"],
                "result-file": ["--unattended", "--result-file", str(tmp_path / "result")]}[shape]
        if shape in ("unattended", "result-file"):
            env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        result = run_arm(repo, env, binary, ["--tag", NEWER, *args])
        assert result.returncode == code, result.stdout + result.stderr
        run, = _child_runs(env)
        # The user's arguments, the target pinned, never the result file.
        assert run["argv"] == ["update", "--tag", NEWER, *[a for a in args if a not in
                                                          ("--result-file", str(tmp_path / "result"))]], run
        # It borrows the lock this process holds (the pid it was given is the
        # holder's), so it is a hand-off child and never hands off again.
        assert run["lock_held"] and run["handoff"] == run["lock_pid"] and run["handoff"].isdigit(), run
        # This run made no daemon decision of its own, before or after the child.
        _only_probes(state_path)
        _client_untouched(env)
        if "--json" in args:
            report = json.loads(result.stdout)   # one document: the child's, this run's steps first
            assert report["steps"][0].startswith(f"release {NEWER} is newer than this updater"), report["steps"]
            assert f"fixture {NEWER} updater: the newer code ran the daemon step" in report["steps"]
            assert report["from_the_newer_release"] == {"kept": True}
            assert report["exit_code"] == code
        elif shape == "result-file":
            assert (tmp_path / "result").read_text() == f"{code}\n"
        else:
            assert f"==> release {NEWER} is newer than this updater" in result.stdout
            assert f"fixture {NEWER} updater: the newer code ran the daemon step" in result.stdout
        if shape in ("unattended", "result-file"):
            log = (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "unattended-update.log").read_text()
            assert f"release {NEWER} is newer than this updater" in log, log


@pytest.mark.parametrize("case", ["same-version", "older", "no-protocol"])
def test_no_full_hand_off_to_the_same_version_an_older_one_or_a_client_without_the_protocol(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        version = {"same-version": _version(binary), "older": "0.21.1", "no-protocol": NEWER}[case]
        _newer_release(env, state_path, version=version,
                       protocols=("client-handoff-v1",) if case == "no-protocol" else FULL_PROTOCOLS)
        result = run_arm(repo, env, binary, ["--tag", version, "--daemon-only", "--json", "--health-retries", "1"])
        report = json.loads(result.stdout)
        assert _child_runs(env) == [], result.stdout
        assert not any("is newer than this updater" in s for s in report["steps"]), report["steps"]
        if case == "no-protocol":
            assert report["steps"][0] == (f"release {NEWER}'s client predates running the whole update itself; this "
                                          f"update continues with {_version(binary)}'s code"), report["steps"]
            # This run's own release deploy took the target (only it sets it).
            assert report["target"] == NEWER, report
        else:
            # Nothing is fetched for a target that is not newer.
            assert _native_requests(env) == [], result.stdout
        _client_untouched(env)


@pytest.mark.parametrize("archive", ["tampered", "missing", "not-native"])
def test_a_client_that_cannot_be_fetched_or_checked_leaves_the_update_to_this_code(tmp_path, archive):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path, archive=archive)
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json", "--health-retries", "1"])
        report = json.loads(result.stdout)
        notes = [s for s in report["steps"] if f"release {NEWER}'s client" in s]
        assert len(notes) == 1 and notes[0] == report["steps"][0], report["steps"]
        assert notes[0].startswith(f"could not fetch release {NEWER}'s client"), notes
        assert notes[0].endswith(f"this update continues with {_version(binary)}'s code"), notes
        assert "\n" not in notes[0]
        assert {"tampered": "checksum mismatch", "missing": "returned 404",
                "not-native": "no native executable"}[archive] in notes[0], notes
        assert _child_runs(env) == []
        # The update went on, on this code: its release deploy took the target.
        assert report["target"] == NEWER, report
        _client_untouched(env)


@pytest.mark.parametrize("report", [True, False], ids=["its-report", "no-report"])
def test_a_failing_child_is_the_result_and_nothing_runs_after_it(tmp_path, report):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path, code=1, report="default" if report else None)
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json"])
        assert result.returncode == 1, result.stdout + result.stderr
        assert len(_child_runs(env)) == 1
        document = json.loads(result.stdout)
        assert document["ok"] is False and document["exit_code"] == 1
        if not report:
            assert any(f"release {NEWER}'s updater ended with exit 1 without writing its report" in s
                       for s in document["steps"]), document["steps"]
        # This run's own code never followed the child's failure.
        _only_probes(state_path)
        _client_untouched(env)


def test_a_run_handed_the_update_never_hands_off_again(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path)
        # The marker alone, with the lock free: only it can stop a hand-off
        # here (the lock borrow is the unattended row's).
        env["PSEUDOLIFE_UPDATE_HANDOFF"] = str(os.getpid())
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json", "--health-retries", "1"])
        report = json.loads(result.stdout)
        assert _native_requests(env) == [], result.stdout
        assert _child_runs(env) == []
        assert not any("is newer than this updater" in s for s in report["steps"]), report["steps"]
        # It ran on its own code: its release deploy took the target.
        assert report["target"] == NEWER, report


@pytest.mark.parametrize("marked", [True, False], ids=["handed", "near-miss-unmarked"])
def test_an_unattended_child_borrows_the_lock_and_still_holds_an_engine_change(tmp_path, marked):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        state["no_board_peer"] = True
        state_path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        with _held_update_lock(env) as holder:
            if marked:
                env["PSEUDOLIFE_UPDATE_HANDOFF"] = holder
            result = run_arm(repo, env, binary, ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert result.returncode == 4, result.stdout + result.stderr
        busy = "another pseudolife-mcp update is running" in result.stdout
        assert busy != marked, result.stdout
        state = json.loads(state_path.read_text())
        assert not stages(state), stages(state)
        if marked:
            # Past the lock, the child's own engine rule holds the Python host.
            notice, = [json.loads(line) for line in state_path.with_name("notices.jsonl").read_text().splitlines()]
            assert "The Python daemon is retired" in notice, notice


def test_clients_only_keeps_the_client_hand_off(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path)
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--clients-only", "--json"])
        assert "is newer than this updater" not in result.stdout
        assert not [run for run in _child_runs(env) if "--clients-only" not in run["argv"]], _child_runs(env)
        assert stages(json.loads(state_path.read_text())) == []


@pytest.mark.parametrize("attended", [False, True], ids=["unattended", "attended"])
def test_a_daemon_already_at_the_target_hands_off_only_an_attended_update(tmp_path, attended):
    # The daemon runs the target and this client is older: an unattended run
    # has no daemon step to hand over (and a daemon-only host would fetch the
    # client every night for nothing), so it reports nothing to do on this
    # code; an attended run still gets the target's own logic.
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state.update(running_version=NEWER, no_board_peer=True)
        state_path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _newer_release(env, state_path)
        args = ["--tag", NEWER, "--json"] if attended else ["--unattended", "--tag", NEWER, "--json"]
        result = run_arm(repo, env, binary, args)
        if attended:
            assert result.returncode == 0, result.stdout + result.stderr
            run, = _child_runs(env)
            assert run["argv"] == ["update", *args], run
        else:
            assert result.returncode == 3, result.stdout + result.stderr
            assert _child_runs(env) == [] and _native_requests(env) == []
            assert "nothing to do" in result.stdout
        assert stages(json.loads(state_path.read_text())) == []


def _terminal_session(argv, env, cwd):
    """Start argv as the foreground process group of a new terminal session,
    the way a shell starts it: a background group that reads the terminal is
    stopped (SIGTTIN)."""
    import pty
    master, slave = pty.openpty()
    bootstrap = ("import fcntl, os, signal, sys, termios; os.setsid(); "
                 "fcntl.ioctl(0, termios.TIOCSCTTY, 0); "
                 "[signal.signal(s, signal.SIG_DFL) for s in "
                 "(signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT, signal.SIGTSTP)]; "
                 "os.execv(sys.argv[1], sys.argv[1:])")
    proc = subprocess.Popen([sys.executable, "-c", bootstrap, *argv], env=env, cwd=cwd,
                            stdin=slave, stdout=slave, stderr=slave, close_fds=True)
    os.close(slave)
    return proc, master


def _read_until(master, text, timeout=30):
    import select
    seen = b""
    deadline = time.monotonic() + timeout
    while text.encode() not in seen and time.monotonic() < deadline:
        ready, _, _ = select.select([master], [], [], 0.1)
        if ready:
            try:
                seen += os.read(master, 4096)
            except OSError:
                break
    assert text.encode() in seen, seen.decode(errors="replace")
    return seen


@pytest.mark.skipif(sys.platform != "linux", reason="POSIX terminal job control")
def test_the_target_updater_can_ask_at_the_terminal(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path, prompt="Set them up now? [y/N]")
        proc, master = _terminal_session([binary, "update", "--tag", NEWER, "--daemon-only"], env, repo)
        try:
            _read_until(master, "Set them up now? [y/N]")
            os.write(master, b"y\n")
            assert proc.wait(timeout=30) == 0
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=15)
            os.close(master)
        run, = _child_runs(env)
        assert run["stdin_tty"] and run["answer"] == "y", run


@pytest.mark.skipif(sys.platform != "linux", reason="POSIX signals")
@pytest.mark.parametrize("signal_name", ["ctrl-c", "SIGINT", "SIGTERM"])
def test_an_interrupted_update_waits_for_the_target_updaters_own_cleanup(tmp_path, signal_name):
    # Ctrl-C at the terminal reaches the whole foreground group, so the child
    # has it already and gets it once; a signal a process sends to this pid
    # alone is forwarded. Either way this process waits for the child's
    # cleanup (longer than the 5 s a killing parent allows) and exits with
    # the child's code.
    import signal
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        gate = tmp_path / "release-child"
        # On Ctrl-C the child dies by the signal itself (this process reports
        # 128 + it); on SIGTERM it exits with that code.
        _newer_release(env, state_path, wait_for=str(gate), cleanup=7, die_by_signal=signal_name == "ctrl-c")
        proc, master = _terminal_session([binary, "update", "--tag", NEWER, "--daemon-only"], env, repo)
        number = signal.SIGINT if signal_name == "ctrl-c" else getattr(signal, signal_name)
        try:
            _await_file(Path(str(gate) + ".ready"), proc)
            if signal_name == "ctrl-c":
                os.write(master, b"\x03")    # the terminal's line discipline
            else:
                os.kill(proc.pid, number)     # this process alone
            assert proc.wait(timeout=40) == 128 + number
        finally:
            gate.touch()
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=15)
            os.close(master)
        run, = _child_runs(env)
        # It was signalled once: the terminal's Ctrl-C is not passed on again.
        assert run["signal"] == number and run["cleaned"] and run["deliveries"] == 1, run
        _client_untouched(env)


@pytest.mark.skipif(sys.platform != "linux", reason="POSIX open-file locks")
def test_the_update_lock_outlives_a_killed_parent_while_the_target_updater_runs(tmp_path):
    # Windows kills the child with its parent (the job object); on Unix the
    # child keeps the lock's open file, so no second update can start.
    import fcntl
    import signal
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        gate = tmp_path / "release-child"
        _newer_release(env, state_path, wait_for=str(gate))
        proc = subprocess.Popen([binary, "update", "--tag", NEWER, "--daemon-only", "--json"], env=env, cwd=repo,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        child = None
        try:
            _await_file(Path(str(gate) + ".ready"), proc)
            child = int(Path(str(gate) + ".ready").read_text())
            proc.send_signal(signal.SIGKILL)
            proc.wait(timeout=15)
            with open(Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update.lock", "a+b") as lock:
                with pytest.raises(BlockingIOError):
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            second = run_arm(repo, env, binary, ["--tag", "0.21.1", "--daemon-only", "--json"])
            assert second.returncode == 2, second.stdout + second.stderr
            assert "another pseudolife-mcp update is running" in second.stdout, second.stdout
        finally:
            gate.touch()
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=15)
            if child:
                deadline = time.monotonic() + 15
                while time.monotonic() < deadline and Path(f"/proc/{child}").exists():
                    time.sleep(0.05)


def test_an_unattended_run_with_the_daemon_knob_off_fetches_nothing(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state.update(unattended_daemon_off=True, no_board_peer=True)
        state_path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _newer_release(env, state_path)
        result = run_arm(repo, env, binary, ["--unattended", "--tag", NEWER, "--json"])
        assert result.returncode == 4, result.stdout + result.stderr
        assert "updates.unattended_daemon is off" in result.stdout, result.stdout
        assert "after 1 February 2027 may" not in result.stdout
        assert _native_requests(env) == [] and _child_runs(env) == []


def test_a_pending_legacy_import_gets_no_full_hand_off(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state_path.write_text(json.dumps(state))
        _newer_release(env, state_path)
        # The import pointer its own code reads (an unreadable one counts).
        pointer = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update-engine/pending-import"
        pointer.parent.mkdir(parents=True, exist_ok=True)
        pointer.write_text("not a recovery record\n")
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--daemon-only", "--json"])
        assert _native_requests(env) == [] and _child_runs(env) == [], result.stdout
        assert "is newer than this updater" not in result.stdout


def test_a_host_on_a_checkout_engine_gets_no_full_hand_off(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        labels = state["running"]["Config"]["Labels"]
        labels.update({"org.pseudolife.engine": "rust", "org.pseudolife.checkout": str(repo),
                       "org.pseudolife.activation": "accepted-fixture"})
        state_path.write_text(json.dumps(state))
        accepted = repo / "data/update-engine/docker-compose.engine.json"
        accepted.parent.mkdir(parents=True)
        accepted.write_text(json.dumps({"services": {SERVICE: {"labels": labels}}}))
        _newer_release(env, state_path)
        result = run_arm(repo, env, binary, ["--tag", NEWER, "--json"])
        assert result.returncode == 2, result.stdout + result.stderr
        assert "this host selected a checkout engine" in result.stdout, result.stdout
        assert _native_requests(env) == [] and _child_runs(env) == []


# The PostgreSQL step (issue #2170): a release whose PostgreSQL definition
# differs recreates that one service after the backup and before the daemon.

@contextmanager
def _pg_host(tmp_path, **state_changes):
    if not _native_binary():
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with host(tmp_path) as (repo, env, state_path):
        state = json.loads(state_path.read_text())
        _rust_host(state, env)
        state.update(state_changes)
        state_path.write_text(json.dumps(state))
        yield repo, env, state_path


def _edit(state_path, change):
    state = json.loads(state_path.read_text())
    change(state)
    state_path.write_text(json.dumps(state))
    return state


RELEASE = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "1"]


def test_release_recreates_postgres_after_the_backup_and_before_the_daemon(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert pg_stages(state) == ["pull", "pg-pull", "backup", "tag", "pg-tag", "pg-up", "daemon-up"], pg_stages(state)
        up = next(a for a in state["calls"] if a[:1] == ["compose"] and "up" in a and a[-1] == "pseudolife-pg")
        assert up[-9:] == ["up", "-d", "--no-deps", "--no-build", "--timeout", "120", "--pull", "never",
                           "pseudolife-pg"], up
        assert report["postgres"]["state"] == "recreated", report
        assert "--pull never --force-recreate pseudolife-pg" in report["rollback"]["postgres"]["restore"]
        assert any("PostgreSQL was brought in line above" in s for s in report["steps"]), report["steps"]
        # Never down, never a volume removed, never a chown.
        assert not any(a[:2] == ["compose", "down"] or "down" in a or a[:2] == ["volume", "rm"] for a in state["calls"])
        # (The documents step's own chown of the documents folder is not PostgreSQL's.)
        assert not any("chown" in " ".join(a) and ("pseudolife-mcp-postgres" in a or "pseudolife-pg" in a)
                       for a in state["calls"])
        # A rerun on the host now in line changes nothing in PostgreSQL and says so.
        rerun = run_arm(repo, env, _native_binary(), RELEASE)
        assert rerun.returncode == 0, rerun.stdout + rerun.stderr
        steps = json.loads(rerun.stdout)["steps"]
        assert "PostgreSQL container already matches this release's definition; nothing to change" in steps, steps


def test_release_with_postgres_in_line_says_so_once_and_moves_only_the_daemon(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert report["postgres"] == {"state": "current"}, report
        assert [s for s in report["steps"] if "PostgreSQL" in s] == [
            "PostgreSQL container already matches this release's definition; nothing to change"]
        assert pg_stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "daemon-up"]


def test_release_leaves_another_projects_postgres_alone_with_its_line(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        def other(state):
            _postgres_differs(state)
            state["postgres"]["Config"]["Labels"]["com.docker.compose.project"] = "someone-else"
        _edit(state_path, other)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert report["postgres"]["state"] == "left", report
        assert any(s.startswith("PostgreSQL container left as it is: it belongs to Compose project \"someone-else\"")
                   for s in report["steps"]), report["steps"]
        assert pg_stages(json.loads(state_path.read_text())) == ["pull", "backup", "tag", "daemon-up"]


def test_release_restores_postgres_that_never_becomes_healthy_and_keeps_the_daemon(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, lambda state: _postgres_differs(state, "unhealthy"))
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert pg_stages(state) == ["pull", "pg-pull", "backup", "tag", "pg-tag", "pg-up", "pg-restore"], pg_stages(state)
        assert report["postgres"]["state"] == "restored", report
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"], "the daemon was recreated"
        assert "its healthcheck reports unhealthy" in result.stdout


def test_unattended_reads_the_board_again_after_postgres_and_a_rerun_finishes(tmp_path):
    with _pg_host(tmp_path, board_peer_after_pg=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        held = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert held.returncode == 4, held.stdout + held.stderr
        state = json.loads(state_path.read_text())
        assert "after 1 February 2027 may" not in held.stdout
        # The first re-read is before the PostgreSQL recreate, the second
        # before the daemon's: the peer that arrived in between holds it.
        assert pg_stages(state) == ["pull", "pg-pull", "backup", "tag", "pg-tag", "pg-up"], pg_stages(state)
        assert not state["deployed"]
        assert "PostgreSQL is on this release's definition already and the daemon reports healthy on it; the daemon was not moved" in held.stdout
        assert "--pull never --force-recreate pseudolife-pg" in held.stdout
        # PostgreSQL restarted under the held daemon: it was checked again.
        assert "the daemon reports healthy on the PostgreSQL container" in held.stdout
        assert "To roll back" not in held.stdout
        _edit(state_path, lambda state: state.update(no_board_peer=True, calls=[]))
        rerun = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert rerun.returncode == 0, rerun.stdout + rerun.stderr
        state = json.loads(state_path.read_text())
        assert state["deployed"]
        assert pg_stages(state) == ["pull", "backup", "tag", "daemon-up"], pg_stages(state)
        assert "--force-rollback-tag" not in " ".join(" ".join(a) for a in state["calls"])


def test_unattended_with_the_daemon_current_never_reads_postgres(tmp_path):
    with _pg_host(tmp_path, running_version="0.21.1") as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json"])
        assert result.returncode == 3, result.stdout + result.stderr
        calls = json.loads(state_path.read_text())["calls"]
        assert not any("pseudolife-mcp-postgres" in a or "--hash" in a for a in calls), calls


def test_attended_update_with_the_daemon_current_still_brings_postgres_in_line(tmp_path):
    with _pg_host(tmp_path, running_version="0.21.1") as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert "already runs 0.21.1" in report["steps"][0], report["steps"]
        state = json.loads(state_path.read_text())
        assert pg_stages(state) == ["pg-pull", "backup", "pg-tag", "pg-up"], pg_stages(state)
        assert not state["deployed"]
        assert report["postgres"]["state"] == "recreated"
        assert "daemon reports healthy" in " ".join(report["steps"])


def test_release_without_a_backup_leaves_a_differing_postgres_alone(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), [*RELEASE, "--no-backup"])
        report = json.loads(result.stdout)
        assert report["postgres"]["state"] == "left", report
        assert "--no-backup" in report["postgres"]["detail"]
        state = json.loads(state_path.read_text())
        assert "pg-up" not in pg_stages(state) and "pg-pull" not in pg_stages(state), pg_stages(state)


# A release image built on other collation libraries (issue #2224): the bank's
# text indexes are sorted by them, so update keeps PostgreSQL as it is and
# moves the daemon, never backing up, tagging or recreating PostgreSQL for it.
TRIXIE_FACTS = "os=debian\nos_version=13\nlibc=glibc 2.41\nicu=libicuuc.so.76\npg_major=18\npg_version=18.1-1.pgdg13+2\n"


def _postgres_on_other_libraries(state):
    _postgres_differs(state)
    state["pg_image_facts"] = TRIXIE_FACTS


def test_release_leaves_postgres_when_its_image_has_other_collation_libraries(tmp_path):
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, _postgres_on_other_libraries)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert report["postgres"]["state"] == "left", report
        assert "C library glibc 2.41 (running: glibc 2.36)" in report["postgres"]["detail"], report
        assert "#2225" in report["postgres"]["detail"], report
        assert pg_stages(state) == ["pull", "pg-pull", "backup", "tag", "daemon-up"], pg_stages(state)
        assert not state.get("pg_ups"), state.get("pg_ups")
        assert state["deployed"]


def test_postgres_alone_leaves_postgres_when_its_image_has_other_collation_libraries(tmp_path):
    with _pg_host(tmp_path, running_version="0.21.1") as (repo, env, state_path):
        _edit(state_path, _postgres_on_other_libraries)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert report["postgres"]["state"] == "left", report
        assert "C library glibc 2.41 (running: glibc 2.36)" in report["postgres"]["detail"], report
        assert pg_stages(state) == ["pg-pull"], pg_stages(state)
        assert not state.get("pg_ups"), state.get("pg_ups")
        assert not state["deployed"]



def test_unattended_restored_postgres_lists_no_daemon_rollback(tmp_path):
    with _pg_host(tmp_path, no_board_peer=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, lambda state: _postgres_differs(state, "unhealthy"))
        result = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert result.returncode == 1, result.stdout + result.stderr
        state = json.loads(state_path.read_text())
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]
        assert "its previous container is running again and healthy, and the daemon was not changed" in result.stdout
        # The daemon never moved: its rollback commands would only mislead.
        assert "To roll back" not in result.stdout, result.stdout


def test_postgres_alone_is_put_back_when_the_daemon_does_not_recover_on_it(tmp_path):
    with _pg_host(tmp_path, running_version="0.21.1", daemon_down_on_new_pg=True) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 1, result.stdout + result.stderr
        report = json.loads(result.stdout)
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert report["postgres"]["state"] == "restored", report
        assert "so PostgreSQL's previous container is restored (same cluster) and the daemon reports healthy on it again" in result.stdout
        assert not state["deployed"]


def test_postgres_alone_changes_nothing_when_the_daemon_was_down_before_it(tmp_path):
    # Without a healthy daemon first, a daemon failing on the new PostgreSQL
    # could not be told from one already down: PostgreSQL is left as it is.
    with _pg_host(tmp_path, running_version="0.21.1", daemon_down=True) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), RELEASE)
        assert result.returncode == 0, result.stdout + result.stderr
        report = json.loads(result.stdout)
        assert report["postgres"]["state"] == "left", report
        assert "/health before anything changed" in report["postgres"]["detail"], report
        assert "--daemon-url" in report["postgres"]["detail"], report
        state = json.loads(state_path.read_text())
        assert pg_stages(state) == [], pg_stages(state)
        assert not state.get("pg_ups"), state.get("pg_ups")


def test_unattended_hold_puts_postgres_back_when_the_daemon_fails_on_it(tmp_path):
    with _pg_host(tmp_path, board_peer_after_pg=True, daemon_down_on_new_pg=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        held = run_arm(repo, env, _native_binary(), ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"])
        assert held.returncode == 4, held.stdout + held.stderr
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]
        assert ("PostgreSQL moved to this release's definition, but the daemon did not report healthy on it, so"
                " PostgreSQL's previous container is restored (same cluster) and the daemon reports healthy on it"
                " again; the daemon was not moved") in held.stdout, held.stdout
        assert "To roll back" not in held.stdout
        report = json.loads(held.stdout)
        assert report["postgres"]["state"] == "restored" and report["postgres"]["daemon"] == "healthy", report


def _held(tmp_path, **state_changes):
    return _pg_host(tmp_path, board_peer_after_pg=True, daemon_down_on_new_pg=True, **state_changes)


HELD = ["--unattended", "--tag", "0.21.1", "--json", "--health-retries", "1"]


def test_unattended_hold_says_when_the_daemon_is_still_down_after_the_put_back(tmp_path):
    with _held(tmp_path, daemon_down_after_put_back=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        held = run_arm(repo, env, _native_binary(), HELD)
        assert held.returncode == 4, held.stdout + held.stderr
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]
        assert ("so PostgreSQL's previous container is restored (same cluster) and the daemon still does not"
                " report healthy") in held.stdout, held.stdout
        report = json.loads(held.stdout)
        assert report["postgres"]["state"] == "restored" and report["postgres"]["daemon"] == "unhealthy", report


def test_unattended_hold_names_the_way_back_when_the_put_back_fails(tmp_path):
    with _held(tmp_path, pg_restore_fails=True) as (repo, env, state_path):
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        _edit(state_path, _postgres_differs)
        held = run_arm(repo, env, _native_binary(), HELD)
        assert held.returncode == 4, held.stdout + held.stderr
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-new"
        assert not state["deployed"]
        report = json.loads(held.stdout)
        assert "and restoring PostgreSQL's previous container failed too" in held.stdout, held.stdout
        assert "To bring PostgreSQL's previous container back by hand, run:" in held.stdout, held.stdout
        assert "--force-recreate pseudolife-pg" in held.stdout, held.stdout
        assert "fixture-restore-failed" not in held.stdout + held.stderr
        assert report["postgres"]["state"] == "restore_failed" and report["postgres"]["daemon"] == "unhealthy", report


@pytest.mark.skipif(sys.platform == "win32", reason="Unix signals; Windows Ctrl+C is #2175")
def test_sigint_during_the_put_back_runs_it_once_more_and_reports_the_outcome(tmp_path):
    # A real SIGINT while the previous PostgreSQL container is being put back
    # under a daemon that failed on the new one: the cut-short put-back runs
    # once more, and the run reports that outcome before it exits 128 + SIGINT.
    with _pg_host(tmp_path, running_version="0.21.1", daemon_down_on_new_pg=True,
                  pg_restore_slow=True) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        with subprocess.Popen([_native_binary(), "update", *RELEASE], cwd=repo, env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
            try:
                _await_file(state_path.with_name("pg-restore-started"), child)
                child.send_signal(signal.SIGINT)
                out, err = child.communicate(timeout=60)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.communicate(timeout=15)
        assert child.returncode == 128 + signal.SIGINT, out + err
        report = json.loads(out)
        assert report["postgres"]["state"] == "restored" and report["postgres"]["daemon"] == "healthy", report
        assert "running it once more" in out, out
        assert "so PostgreSQL's previous container is restored (same cluster)" in out, out
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]


@pytest.mark.skipif(sys.platform == "win32", reason="Unix signals; Windows Ctrl+C is #2175")
def test_sigint_during_the_postgres_wait_restores_it_and_reports_the_outcome(tmp_path):
    # A real SIGINT to the running update: the recreate's wait stops, the
    # previous container is restored, and the run still reports the outcome
    # before it exits 128 + SIGINT.
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, lambda state: _postgres_differs(state, "starting"))
        args = ["--tag", "0.21.1", "--daemon-only", "--json", "--health-retries", "100", "--health-delay-ms", "100"]
        with subprocess.Popen([_native_binary(), "update", *args], cwd=repo, env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
            try:
                _await_file(state_path.with_name("pg-up-requested"), child)
                child.send_signal(signal.SIGINT)
                out, err = child.communicate(timeout=60)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.communicate(timeout=15)
        assert child.returncode == 128 + signal.SIGINT, out + err
        report = json.loads(out)
        assert report["postgres"]["state"] == "restored", report
        assert "the update was interrupted" in report["postgres"]["detail"], report
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release", "restore"], state["pg_ups"]
        assert state["postgres"]["Id"] == "pg-restored"
        assert not state["deployed"]


def test_a_terminal_run_keeps_compose_output_off_the_screen(tmp_path):
    # Without --json the steps print as they happen, but Compose's own output
    # for the PostgreSQL recreate (which can carry interpolated values) does not.
    with _pg_host(tmp_path) as (repo, env, state_path):
        _edit(state_path, _postgres_differs)
        result = run_arm(repo, env, _native_binary(), ["--tag", "0.21.1", "--daemon-only", "--health-retries", "1"])
        assert result.returncode == 0, result.stdout + result.stderr
        assert "PostgreSQL is healthy on this release's definition (same cluster)" in result.stdout, result.stdout
        state = json.loads(state_path.read_text())
        assert state["pg_ups"] == ["release"], state["pg_ups"]
        assert "fixture-compose-up" not in result.stdout + result.stderr, result.stdout + result.stderr


def _return_arm(repo, env, binary, args):
    # Native diagnostics and recovery files use UTF-8 independently of the parent locale.
    return run_arm(repo, env, binary, args, encoding="utf-8")


@contextmanager
def _return_host(tmp_path, failure=""):
    with host(tmp_path, failure, python_build=False) as (repo, env, path):
        state = json.loads(path.read_text())
        labels = {"org.pseudolife.engine": "rust", "org.pseudolife.checkout": str(repo),
                  "org.pseudolife.activation": "a" * 32}
        running = state["running"]
        running["Config"]["Labels"].update(labels)
        running["Config"]["Labels"]["com.docker.compose.project.config_files"] += (
            "," + str(repo / "ops/docker-compose.rust-daemon.yml"))
        running["Config"]["Image"] = "pseudolife-daemon-rust:checkout"
        running["Config"]["Env"].append("PSEUDOLIFE_DAEMON_MODELS_DIR=/models")
        running["Mounts"].append({"Type": "volume", "Name": "fixture-project_pseudolife_rust_models",
                                  "Destination": "/models", "RW": True})
        selection = repo / "data/update-engine/docker-compose.engine.json"
        selection.parent.mkdir(parents=True)
        selection.write_text(json.dumps({"services": {SERVICE: {
            "image": running["Config"]["Image"], "labels": labels}}}))
        manifest = repo / "rust/shim/Cargo.toml"
        manifest.write_text(manifest.read_text().replace("0.21.1", "0.31.0"))
        env["HTTPS_PROXY"] = env["https_proxy"] = env["PSEUDOLIFE_MCP_DAEMON_URL"]
        (repo / CHECKOUT_SCHEMA_PLAN).write_text(json.dumps({"schema_version": 62}))
        # Compose config already quotes literal dollar signs for re-parsing.
        state["config"]["services"][SERVICE]["healthcheck"] = {"test": ["CMD-SHELL", 'test -n "$$PATH"']}
        state.update(running_version="0.31.0", target_version="0.31.0", models_overlay=True,
                     running_schema=62, target_schema=62,
                     replacement_id="release-container", return_marker={
                         "version": "0.31.0", "commit": "a" * 40,
                         "images": {"pseudolife-daemon-rust": "sha256:" + "b" * 64}})
        path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        yield repo, env, path, selection


@pytest.mark.parametrize("args", [["--tag", "0.31.0"], ["--reinstall"], ["--allow-downgrade"],
                                  ["--env-file", "ops/.env"], ["--engine", "python", "--checkout", "."]])
def test_return_to_release_guidance(tmp_path, args):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _return_host(tmp_path) as (repo, env, path, selection):
        result = _return_arm(repo, env, binary, [*args, "--json"])
        assert result.returncode == 2
        assert "pseudolife-mcp update --return-to-release --tag" in result.stdout
        assert not stages(json.loads(path.read_text()))


def test_return_to_release_installer_refusal(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _return_host(tmp_path) as (repo, env, path, selection):
        result = subprocess.run([binary, "installer", "engine", "prepare", "--repo", str(repo),
                                 "--engine", "rust-checkout"], cwd=repo, env=env, capture_output=True,
                                encoding="utf-8", timeout=30)
        assert result.returncode != 0
        assert "pseudolife-mcp update --return-to-release --tag" in result.stderr
        assert not stages(json.loads(path.read_text()))


def test_return_to_release_even_at_same_version(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _return_host(tmp_path) as (repo, env, path, selection):
        original = selection.read_bytes()
        assert not _accepted(env).exists()
        result = _return_arm(repo, env, binary, ["--return-to-release", "--tag", "0.31.0", "--json"])
        assert result.returncode == 0, result.stdout + result.stderr
        state = json.loads(path.read_text())
        assert stages(state) == ["pull", "backup", "tag", "up"]
        assert not state.get("pg_ups")
        assert state["running"]["Image"] == "sha256:replacement"
        accepted = json.loads(_accepted(env).read_text(encoding="utf-8"))["services"][SERVICE]
        assert accepted["image"].endswith("@sha256:" + "b" * 64)
        labels = _labels(path)
        assert labels["org.pseudolife.release"] == "0.31.0"
        assert "org.pseudolife.checkout" not in labels
        assert labels["org.pseudolife.activation"] == accepted["labels"]["org.pseudolife.activation"]
        assert selection.read_bytes() == original
        assert not (_accepted(env).parent / "pending-return").exists()
        detected = subprocess.run([binary, "installer", "engine", "detect", "--repo", str(repo)],
                                  env=env, cwd=repo, capture_output=True, encoding="utf-8", timeout=30)
        assert detected.returncode == 0 and detected.stdout.strip() == "rust"
        plain = _return_arm(repo, env, binary, ["--json"])
        assert json.loads(plain.stdout)["mode"] == "release"


@pytest.mark.parametrize("case", ["conflicting", "missing", "ambiguous", "schema", "digest", "backup", "unrequested",
                                  "changed", "foreign", "malformed", "unauthorized"])
def test_return_to_release_refuses_before_cutover(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _return_host(tmp_path) as (repo, env, path, selection):
        state = json.loads(path.read_text())
        labels = state["running"]["Config"]["Labels"]
        if case == "conflicting":
            labels["org.pseudolife.release"] = "0.31.0"
        elif case == "missing":
            selection.unlink()
        elif case == "ambiguous":
            state["failure"] = "ambiguous_project_daemon"
        elif case == "changed":
            state["change_on_tag"] = True
        elif case == "foreign":
            labels["com.docker.compose.project"] = "other"
        elif case == "malformed":
            selection.write_text("{")
        elif case == "unauthorized":
            state["config"]["services"][SERVICE]["environment"]["PSEUDOLIFE_MCP_TOKEN"] = "other"
        elif case == "schema":
            state["target_schema"] = 63
        elif case == "digest":
            state["return_marker"]["images"].clear()
        elif case == "backup":
            state["failure"] = "backup"
        path.write_text(json.dumps(state))
        args = [] if case == "unrequested" else ["--return-to-release", "--tag", "0.31.0"]
        result = _return_arm(repo, env, binary, [*args, "--json"])
        if case == "unrequested":
            assert json.loads(result.stdout)["mode"] == "checkout"
            assert stages(json.loads(path.read_text())) == ["tag", "build", "backup", "up"]
        else:
            assert result.returncode != 0
            assert "up" not in stages(json.loads(path.read_text()))
        assert not _accepted(env).exists()


@pytest.mark.parametrize("cut", ["health", "interrupt", "accepted", "changed-rollback", "ambiguous", "settings", "cutover"])
def test_return_to_release_recovers_checkout(tmp_path, cut):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _return_host(tmp_path, "health") as (repo, env, path, selection):
        original = selection.read_bytes()
        state = json.loads(path.read_text())
        state.update(wait_for_rust=cut == "interrupt", edit_at_up=cut == "cutover")
        path.write_text(json.dumps(state))
        args = ["--return-to-release", "--tag", "0.31.0", "--json"]
        pending = _accepted(env).parent / "pending-return"
        if cut == "interrupt":
            with subprocess.Popen([binary, "update", *args, "--health-retries", "100"],
                                  env=env, cwd=repo, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
                try:
                    _await_file(path.with_name("rust-health-requested"), child)
                    assert pending.exists()
                    busy = _return_arm(repo, env, binary, args)
                    assert "another pseudolife-mcp update" in busy.stdout
                finally:
                    if child.poll() is None:
                        child.kill()
                    child.communicate(timeout=15)
        else:
            failed = _return_arm(repo, env, binary, [*args, "--health-retries", "1"])
            assert failed.returncode != 0
        assert pending.exists() and not _accepted(env).exists()
        installer = subprocess.run([binary, "installer", "engine", "prepare", "--repo", str(repo),
                                    "--engine", "rust"], env=env, cwd=repo, capture_output=True,
                                   encoding="utf-8", timeout=30)
        assert installer.returncode != 0 and "unfinished" in installer.stderr
        if cut in ("settings", "ambiguous", "cutover"):
            if cut == "cutover":
                assert json.loads(path.read_text())["frozen_port"] == state["config"]["services"][SERVICE]["ports"]
            elif cut == "settings":
                _edit(path, lambda s: s["config"]["services"][SERVICE]["environment"].update(EXTRA="changed"))
            else:
                _edit(path, lambda s: s.update(failure="ambiguous_project_daemon"))
            refused = _return_arm(repo, env, binary, ["--json"])
            # The rollback refuses the same state, which the message says beside its command.
            assert refused.returncode != 0 and "--rollback-return" in refused.stdout
            assert "The rollback makes the same check, so resolve this first." in refused.stdout
            assert pending.exists()
            return
        for retry in ([], ["--unattended"], args[:-1]):
            refused = _return_arm(repo, env, binary, [*retry, "--json"])
            assert refused.returncode != 0 and "to roll back" in refused.stdout
        record = json.loads(pending.read_text(encoding="utf-8"))
        if cut == "accepted":
            # The activation was published but the process did not remove the marker.
            _accepted(env).write_text(json.dumps({"services": {SERVICE: record["candidate"]}}), encoding="utf-8")
            _edit(path, lambda s: s.update(failure=""))
            plain = _return_arm(repo, env, binary, ["--json"])
            assert json.loads(plain.stdout)["mode"] == "release", json.loads(plain.stdout)["steps"]
            assert not pending.exists()
            return
        if cut == "changed-rollback":
            overlay = Path(record["rollback"]["overlay"])
            content = overlay.read_text(encoding="utf-8")
            overlay.write_text(content.replace(record["rollback"]["tag"], "foreign"), encoding="utf-8")
            refused = _return_arm(repo, env, binary, ["--json"])
            assert refused.returncode != 0 and "--rollback-return" in refused.stdout
            assert "The rollback makes the same check, so resolve this first." in refused.stdout
            assert pending.exists()
            return
        commands = record["commands"]
        assert all(line in "\n".join(json.loads(refused.stdout)["steps"]) for line in commands)
        assert "--rollback-return" in commands[-1]
        shell = ([shutil.which("pwsh") or "pwsh", "-NoProfile", "-NonInteractive", "-Command"]
                 if os.name == "nt" else ["/bin/sh", "-ec"])
        subprocess.run([*shell, "\n".join(commands)], cwd=repo, env=env, check=True, timeout=30)
        assert selection.read_bytes() == original
        assert _labels(path)["org.pseudolife.checkout"] == str(repo)
        assert json.loads(path.read_text())["running"]["Image"] == "sha256:validated"
        _edit(path, lambda s: s.update(failure="build", wait_for_rust=False))
        plain = _return_arm(repo, env, binary, ["--json"])
        assert json.loads(plain.stdout)["mode"] == "checkout"
        assert not pending.exists()


@pytest.mark.skipif(os.name == "nt", reason="Windows contains Compose in the updater job")
@pytest.mark.parametrize("rollback", [False, True])
def test_return_to_release_child_keeps_lock(tmp_path, rollback):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _return_host(tmp_path) as (repo, env, path, selection):
        args = ["--return-to-release", "--tag", "0.31.0", "--json"]
        if rollback:
            assert _return_arm(repo, env, binary, args).returncode == 0
            args = ["--rollback-return", _labels(path)["org.pseudolife.activation"], "--json"]
        _edit(path, lambda s: s.update(hold_recreate=True))
        pending = _accepted(env).parent / "pending-return"
        with subprocess.Popen([binary, "update", *args], cwd=repo, env=env,
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as child:
            try:
                _await_file(path.with_name("compose-running"), child)
                child.kill()
                child.wait(timeout=15)
                busy = _return_arm(repo, env, binary, ["--check", "--tag", "0.31.0", "--json"])
                assert "another pseudolife-mcp update" in busy.stdout
                assert pending.exists()
            finally:
                path.with_name("release-compose").touch()
                deadline = time.monotonic() + 15
                while not path.with_name("compose-settled").exists() and time.monotonic() < deadline:
                    time.sleep(.02)
        assert path.with_name("compose-settled").exists()
        deadline = time.monotonic() + 15
        while True:
            next_run = _return_arm(repo, env, binary, ["--check", "--tag", "0.31.0", "--json"])
            if "another pseudolife-mcp update" not in next_run.stdout:
                break
            assert time.monotonic() < deadline
        if rollback:
            assert not pending.exists()
        else:
            assert pending.exists() and "--rollback-return" in next_run.stdout


def test_return_to_release_partial_rollback_names_checkout_replacement(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_RUST_BINARY")
    with _return_host(tmp_path) as (repo, env, path, selection):
        original = _labels(path)["org.pseudolife.activation"]
        result = _return_arm(repo, env, binary, ["--return-to-release", "--tag", "0.31.0", "--json"])
        assert result.returncode == 0
        activation = _labels(path)["org.pseudolife.activation"]
        _edit(path, lambda s: s.update(rollback_duplicate=True))
        args = ["--rollback-return", activation, "--json"]
        assert _return_arm(repo, env, binary, args).returncode != 0
        for attempt in (args, ["--json"]):
            refused = _return_arm(repo, env, binary, attempt)
            assert refused.returncode != 0
            assert "release-container" in refused.stdout and original in refused.stdout
            assert "sha256:validated" in refused.stdout
            assert (_accepted(env).parent / "pending-return").exists()
            steps = "\n".join(json.loads(refused.stdout)["steps"])
            command, = [line for line in steps.splitlines() if "--rollback-return" in line]
        # Remove only the simulated stopped duplicate. The live release is
        # healthy and accepted, so a plain update would resume release mode.
        state = _edit(path, lambda s: s.update(rollback_duplicate=False, failure=""))
        assert state["running"]["Id"] == "release-container"
        assert json.loads(_accepted(env).read_text(encoding="utf-8"))["services"][SERVICE]["labels"][
            "org.pseudolife.activation"] == activation
        shell = ([shutil.which("pwsh") or "pwsh", "-NoProfile", "-NonInteractive", "-Command"]
                 if os.name == "nt" else ["/bin/sh", "-ec"])
        subprocess.run([*shell, command], cwd=repo, env=env, check=True, timeout=30)
        assert _labels(path)["org.pseudolife.activation"] == original
        assert not (_accepted(env).parent / "pending-return").exists()
        assert not json.loads(path.read_text()).get("pg_ups")


# One representative for each indistinguishable input group above. Before
# a health read, varying the daemon policy cannot change the decision.
@pytest.mark.parametrize("lock,health,journal,code,diagnostic,posts", [
    ("denied", "on", False, 2, "cannot take the update lock", 0),
    ("denied", "on", True, 2, "cannot take the update lock", 0),
    ("held", "on", False, 4, "pid {pid}", 1),
    ("held", "off", False, 4, "pid {pid}", 0),
    ("held", "down", False, 4, "pid {pid}", 0),
    ("held", "on", True, 4, "pid {pid}", 0),
    ("held", "current", False, 4, "pid {pid}", 0),
    ("free", "on", True, 2, "Cannot read the return record", 0),
    *[(owner, health, False, code, message, count)
      for owner in ("free", "borrowed")
      for health, code, message, count in (
          ("on", 3, "is the newest release", 0),
          ("current-off", 3, "is the newest release", 0),
          ("missing", 2, "this install is neither", 0),
          ("overflow", 2, "newest release number could not be understood", 0),
          ("off", 4, "unattended_daemon is off", 0),
          ("down", 2, "did not answer /health", 0),
      )],
])
@pytest.mark.parametrize("sink", ["writable", "open"] + (["write"] if sys.platform == "linux" else []))
def test_scheduled_exit(tmp_path, lock, health, journal, code, diagnostic, posts, sink):
    from . import lease_fixture

    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    probes = []

    def on_health():
        # Observe the live holder and sink before the HTTP response.
        if lock == "held":
            probes.append((lease_fixture.probe(guard), log.is_dir(), log.is_symlink()))

    with host(tmp_path, on_health=on_health) as (repo, env, path):
        state = json.loads(path.read_text())
        _rust_host(state, env)
        state.update(unattended_daemon_off=health in ("off", "current-off"),
                     canonical_missing=health == "missing", archived_python=health == "down",
                     bridge_health_offline=health == "down")
        path.write_text(json.dumps(state))
        env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-bearer"
        data = Path(env["PSEUDOLIFE_MCP_DATA_DIR"])
        data.mkdir(exist_ok=True)
        pending = _accepted(env).parent / "pending-return"
        if journal:
            pending.write_bytes(b"invalid")
        log = data / "unattended-update.log"
        if sink == "open":
            log.mkdir()
        elif sink == "write":
            log.symlink_to("/dev/full")
        guard = data / "update.lock"
        if lock == "denied":
            guard.touch()
            guard.chmod(0o400)
            if os.access(guard, os.W_OK):
                # Root can still write a mode-0400 file.
                guard.unlink()
                guard.mkdir()
        held = lock in ("held", "borrowed")
        with _held_update_lock(env) if held else nullcontext() as pid:
            if lock == "borrowed":
                env["PSEUDOLIFE_UPDATE_HANDOFF"] = pid
            target = "0.21.0" if code == 3 or health == "current" else "0.21.1"
            if health == "overflow":
                target = "18446744073709551616.0.0"
            result = _return_arm(repo, env, binary, ["--unattended", "--tag", target, "--json"])
            if held:
                assert lease_fixture.probe(guard) and (data / "update.lock.pid").read_text().strip() == pid
            if lock == "denied":
                assert guard.is_dir() or not os.access(guard, os.W_OK)
                if guard.is_file():
                    guard.chmod(0o600)
        if lock == "held":
            expected = (True, sink == "open", sink == "write")
            assert probes == ([] if journal else [expected])
        if journal:
            assert pending.read_bytes() == b"invalid"
        assert not stages(json.loads(path.read_text()))
        diagnostic = diagnostic.format(pid=pid)
        if sink != "writable":
            posts = 0
            if lock == "held":
                code = 1
            elif lock != "denied" and not journal:
                code, diagnostic = 1, "cannot read or save update files"
            if lock in ("held", "denied") or journal:
                assert log.name in result.stdout
            assert log.is_dir() if sink == "open" else log.is_symlink()
            recorded = ""
        else:
            recorded = log.read_text(encoding="utf-8")
            assert recorded.count(diagnostic) == 1
        assert result.returncode == code and diagnostic in result.stdout
        if lock == "denied":
            # With a journal the words are the return's: nothing else can go on either.
            advice = "nothing can finish or undo it" if journal else "check the data directory's access and retry"
            assert advice in result.stdout
            if recorded:
                assert advice in recorded
        notices = path.with_name("notices.jsonl")
        sent = notices.read_text(encoding="utf-8") if notices.exists() else ""
        assert len(sent.splitlines()) == posts
        if posts:
            assert diagnostic in sent
        assert env["PSEUDOLIFE_MCP_TOKEN"] not in result.stdout + result.stderr + recorded + sent
        if lock == "held" and not journal and sink != "writable":
            if sink == "open":
                log.rmdir()
            else:
                log.unlink()
            _edit(path, lambda s: s.update(archived_python=False, bridge_health_offline=False))
            again = _return_arm(repo, env, binary, ["--unattended", "--tag", "0.21.0", "--json"])
            assert again.returncode == 3 and "is the newest release" in log.read_text(encoding="utf-8")
            assert not notices.exists() and not stages(json.loads(path.read_text()))


@pytest.mark.parametrize("scenario,code,diagnostic", [
    ("revoked", 4, "off after taking the update lock"),
    ("offline-again", 2, "did not answer /health after the update lock was taken"),
    ("invalid-again", 2, "carries no version"),
    ("moved-before-lock", 3, "another update moved it"),
])
def test_scheduled_exit_recheck(tmp_path, scenario, code, diagnostic):
    from .test_native_unattended import _docker, _endpoint, _environment

    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    with _endpoint(scenario) as (url, requests):
        env = _environment(tmp_path, url, _docker(tmp_path))
        result = _return_arm(tmp_path, env, binary, ["--unattended", "--tag", "0.15.1", "--json"])
        assert requests.count(("GET", "/health")) == 2
        assert requests.count(("POST", "/api/coordination/agents")) == 1
        assert ("POST", "/api/daemon-notice") not in requests
        assert result.returncode == code and diagnostic in result.stdout
        log = (tmp_path / "data/unattended-update.log").read_text(encoding="utf-8")
        assert log.count(diagnostic) == 1
        assert env["PSEUDOLIFE_MCP_TOKEN"] not in result.stdout + result.stderr + log


@pytest.mark.parametrize("route,ambiguous", [
    ("local", False), ("local", True), ("fallback", False),
    ("child", False), ("child", True), ("busy", False),
    ("downtime", False), ("removed", False), ("interrupted", False), ("log-open", False),
    *([("log-append", False)] if sys.platform == "linux" else []),  # /dev/full
])
def test_return_to_release_scheduled_recovery(tmp_path, route, ambiguous):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    if ambiguous and route == "child":
        # CP1252 rejects one UTF-8 sequence and silently misreads the other.
        tmp_path = tmp_path / "Áé"
    with _return_host(tmp_path) as (repo, env, path, selection):
        def older(state):
            state.update(running_version="0.30.0", target_version="0.30.0", no_board_peer=True)
            state["return_marker"]["version"] = "0.30.0"

        _edit(path, older)
        original = _labels(path)["org.pseudolife.activation"]

        def run(*args):
            return _return_arm(repo, env, binary, [*args, "--json"])

        assert run("--return-to-release", "--tag", "0.30.0").returncode == 0
        activation = _labels(path)["org.pseudolife.activation"]
        pending = _accepted(env).parent / "pending-return"
        local = route in ("local", "interrupted")
        target = "0.31.0" if local else NEWER
        if not local:
            # Negotiate a newer version, then execute the actual client under the parent's lock.
            _newer_release(env, path, version=target, exec_client=binary,
                           archive="missing" if route == "fallback" else "ok")
        several = "lists more than one daemon container"
        retry = ["--rollback-return", activation]
        cmd = [binary, "update", "--json"]
        log = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "unattended-update.log"

        def logged():
            return log.read_text(encoding="utf-8") if log.exists() else ""

        assert not logged()
        log_failure = route in ("log-open", "log-append")
        downtime = route in ("downtime", "removed") or log_failure
        contended = downtime or route == "busy"
        if route == "downtime":
            # The fixture's offline bridge returns HTTP 503 from /health.
            _edit(path, lambda s: s.update(archived_python=True, bridge_health_offline=True))
            alone = run("--unattended", "--tag", "0.31.0")
            assert alone.returncode == 2 and "did not answer /health" in alone.stdout
            assert "did not answer /health" in logged()
            _edit(path, lambda s: s.update(archived_python=False, bridge_health_offline=False))
        # Compare native UTF-8 diagnostics with the log even on legacy Windows code pages.
        with subprocess.Popen([*cmd, "--unattended", "--tag", target], cwd=repo,
                              env=dict(env, FIXTURE_PAUSE_SCHEDULE="1"), encoding="utf-8",
                              stdout=subprocess.PIPE) as scheduled:
            try:
                # First Docker call is after execute's pending-return check, before locking.
                _await_file(path.with_name("scheduled"), scheduled)
                assert not pending.exists()
                stop = "removed" if route == "interrupted" else "before"
                _edit(path, lambda s: s.update(hold_recreate=True, interrupted_recreate=stop))
                with subprocess.Popen([*cmd, *retry], cwd=repo, env=env,
                                      stdout=subprocess.DEVNULL) as rollback:
                    try:
                        marker = path.with_name("compose-running")
                        _await_file(marker, rollback)
                        if os.name == "nt":
                            import _winapi
                            compose = _winapi.OpenProcess(0x100000, False, int(marker.read_text()))
                        assert json.loads(pending.read_text(encoding="utf-8"))["rollback_from"] == "release-container"
                        if route == "busy":
                            # A second scheduler sees the journal already present at entry.
                            journal, snapshot = pending.read_bytes(), path.read_bytes()
                            log.mkdir()
                            failed = [run("--unattended", "--tag", target)]
                            log.rmdir()
                            if sys.platform == "linux":
                                log.symlink_to("/dev/full")  # Open succeeds, append fails.
                                failed.append(run("--unattended", "--tag", target))
                                log.unlink()
                            for result in failed:
                                assert result.returncode == 1 and f"pid {rollback.pid}" in result.stdout
                                assert log.name in result.stdout
                                assert env["PSEUDOLIFE_MCP_TOKEN"] not in result.stdout + result.stderr
                            late = run("--unattended", "--tag", target)
                            early_log = logged()
                            assert rollback.poll() is None
                            assert pending.read_bytes() == journal and path.read_bytes() == snapshot
                            attended = run("--tag", target)
                            assert attended.returncode == 2 and f"pid {rollback.pid}" in attended.stdout
                            assert logged() == early_log
                        if route == "interrupted" and os.name == "nt":
                            # Windows kills Compose before it saves its final state.
                            _edit(path, lambda s: s.update(canonical_missing=True))
                        if downtime:
                            journal = pending.read_bytes()
                            before = logged()
                            if log_failure:
                                if route == "log-open":
                                    log.mkdir()
                                else:
                                    log.symlink_to("/dev/full")
                            else:
                                _edit(path, lambda s: s.update(
                                    archived_python=True, bridge_health_offline=True,
                                    canonical_missing=route == "removed"))
                            prior_stages = stages(json.loads(path.read_text()))
                            path.with_name("resume").touch()
                            output, _ = scheduled.communicate(timeout=25)
                            assert rollback.poll() is None
                            assert not path.with_name("compose-settled").exists()
                            assert pending.read_bytes() == journal
                            assert stages(json.loads(path.read_text())) == prior_stages
                            if log_failure:
                                assert scheduled.returncode == 1 and log.name in output
                                assert f"pid {rollback.pid}" in output
                                if route == "log-open":
                                    log.rmdir()
                                else:
                                    log.unlink()
                                entry = ""
                            else:
                                assert scheduled.returncode == 4
                                entry = logged()[len(before):]
                                assert entry.count(f"pid {rollback.pid}") == 1 and "held off" in entry
                                assert "did not answer" not in entry and f"pid {rollback.pid}" in output
                            assert env["PSEUDOLIFE_MCP_TOKEN"] not in entry + output
                            assert not _native_requests(env)
                    finally:
                        rollback.kill()
                        rollback.wait(timeout=15)
                        if os.name != "nt":
                            path.with_name("release-compose").touch()
                if os.name == "nt":
                    # The updater job must terminate Compose without releasing the barrier.
                    try:
                        assert _winapi.WaitForSingleObject(compose, 15000) == 0
                        assert not path.with_name("compose-settled").exists()
                    finally:
                        _winapi.CloseHandle(compose)
                else:
                    import fcntl
                    if not downtime:
                        _await_file(path.with_name("compose-settled"), scheduled)
                    # Wait for the orphan to close its inherited descriptor.
                    with (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "update.lock").open("a+b") as lock:
                        fcntl.flock(lock, fcntl.LOCK_EX)
                    assert path.with_name("compose-settled").exists()
                if route == "interrupted":
                    journal = pending.read_bytes()
                    stopped = _edit(path, lambda s: s.update(calls=[], hold_recreate=False, interrupted_recreate=False))
                    assert stopped["canonical_missing"]
                    path.with_name("resume").touch()
                    output, _ = scheduled.communicate(timeout=90)
                    assert scheduled.returncode == 1 and f"--rollback-return {activation}" in output
                    assert logged().count(f"--rollback-return {activation}") == 1
                    assert env["PSEUDOLIFE_MCP_TOKEN"] not in output + logged()
                    assert pending.read_bytes() == journal and not stages(json.loads(path.read_text()))
                    assert not _native_requests(env) and not _child_runs(env)
                    assert run(*retry).returncode == 0
                    assert not pending.exists() and _labels(path)["org.pseudolife.activation"] == original
                    assert not json.loads(path.read_text()).get("pg_ups")
                    return
                state = _edit(path, lambda s: s.update(
                    calls=[], hold_recreate=False, interrupted_recreate=False, next_release=target,
                    archived_python=False, bridge_health_offline=False, canonical_missing=False,
                    failure="ambiguous_project_daemon" if ambiguous else ""))
                assert state["running"]["Id"] == "release-container"
                if route == "busy":
                    with _held_update_lock(env) as holder:
                        path.with_name("resume").touch()
                        output, _ = scheduled.communicate(timeout=90)
                        both = logged()
                        assert both.startswith(early_log)
                        for code, report, entry, pid in (
                            (scheduled.returncode, output, both[len(early_log):], holder),
                            (late.returncode, late.stdout, early_log, rollback.pid),
                        ):
                            assert code == 4
                            step, = [s for s in json.loads(report)["steps"] if f"pid {pid}" in s]
                            assert "held off" in step and "next scheduled run" in step
                            assert entry.count(step) == entry.count(f"pid {pid}") == 1
                            assert env["PSEUDOLIFE_MCP_TOKEN"] not in entry + report
            finally:
                path.with_name("resume").touch()
            if not contended:
                output, _ = scheduled.communicate(timeout=90)
        state = json.loads(path.read_text())
        if route == "child" and not ambiguous:
            child, = _child_runs(env)
            assert child["lock_held"] and child["handoff"] == child["lock_pid"] == str(scheduled.pid)
        else:
            assert not _child_runs(env)
        if route == "fallback":
            assert "could not fetch release" in output
        if contended or ambiguous:
            assert not _native_requests(env)
            if ambiguous:
                assert scheduled.returncode == 2 and several in output
                assert f"--rollback-return {activation}" in output
                cause, = [step.removeprefix("WARNING: ") for step in json.loads(output)["steps"]
                          if several in step]
                if route == "child":
                    assert "Áé" in cause
                command, = [line for line in cause.splitlines() if "--rollback-return" in line]
                first = logged()
                # A fresh scheduler encounters the same journal at entry.
                again = run("--unattended", "--tag", target)
                assert again.returncode == 2 and "WARNING: " + cause in json.loads(again.stdout)["steps"]
                both = logged()
                assert both.startswith(first)
                for entry in (first, both[len(first):]):
                    assert entry.count(cause) == entry.count(command) == 1
                    assert env["PSEUDOLIFE_MCP_TOKEN"] not in entry
                assert not _native_requests(env) and not stages(json.loads(path.read_text()))
            assert not stages(state) and pending.exists()
            assert _labels(path)["org.pseudolife.activation"] == activation
            if ambiguous:
                for args in ([], retry):
                    assert several in run(*args).stdout
                    assert pending.exists()
                    assert logged() == both
                _edit(path, lambda s: s.update(failure=""))
            if contended:
                # After release, a scheduler can reconcile the journal and see a current daemon.
                assert run("--unattended", "--tag", "0.30.0").returncode == 3
                assert not pending.exists() and not stages(json.loads(path.read_text()))
                assert _labels(path)["org.pseudolife.activation"] == activation
            assert "could not reach GitHub" in run().stdout  # Discovery is deliberately offline.
            assert run("--check", "--tag", "0.30.0").returncode == 3
            assert not pending.exists()
            assert run(*retry).returncode == 0
            assert _labels(path)["org.pseudolife.activation"] == original
        else:
            assert scheduled.returncode == 0 and not pending.exists()
            assert stages(state) == ["pull", "backup", "tag", "up"]
            current = _labels(path)["org.pseudolife.activation"]
            assert current != activation
            assert json.loads(_accepted(env).read_text(encoding="utf-8"))["services"][SERVICE]["labels"][
                "org.pseudolife.activation"] == current
            assert "could not reach GitHub" in run().stdout
            assert run("--check", "--tag", target).returncode == 3
            assert run(*retry).returncode == 2
            assert _labels(path)["org.pseudolife.activation"] == current
        assert not pending.exists() and not json.loads(path.read_text()).get("pg_ups")

def _return_refusal(run, args, path, selection, accepted, *messages):
    def snapshot():
        state = json.loads(path.read_text())
        files = [selection, *accepted.parent.glob("*")]
        return (stages(state), state["running"], state["images"],
                {p: (p.stat().st_mtime_ns, p.read_bytes()) for p in files if p.is_file()})

    before = snapshot()
    refused = run(*args)
    assert refused.returncode == 2, refused.stdout
    assert snapshot() == before
    for text in messages:
        assert text in refused.stdout, refused.stdout


@pytest.mark.parametrize(("case", "message"), [
    ("activation", "activation label: expected a string, found missing or unreadable"),
    ("unaccepted", "checkout selection: expected accepted activation, found no verifiable match"),
    ("bad-id", "activation format: expected a valid ID, found invalid ID"),
    ("files", "Compose files: expected the Rust override, found no Rust override"),
    ("version", "health version: expected a release version, found invalid version"),
    ("schema", "health schema: expected an integer, found missing or unreadable"),
    ("stopped", "checkout state: expected running, found stopped. Start the daemon"),
    ("env", "Compose environment: expected only checkout ops/.env, found different file list"),
    ("marker", "release digest: expected a string, found missing or unreadable"),
    ("future", "client version: expected support for the target, found newer target"),
    ("receipt", "The receipt records a different activation from the one requested."),
    ("image", "Stopped while looking up the rollback image."),
    ("removed", "return container: expected present, found absent"),
    ("missing-source", "There is no daemon container."),
    ("inspection", "Stopped while reading the daemon container's details from Docker."),
    ("moved", "There is nothing here to roll back with this receipt."),
    ("stale", "There is nothing here to roll back with this receipt."),
    ("repeated", "There is nothing here to roll back with this receipt."),
    ("matching", None),
])
def test_return_to_release_refusal_guidance(tmp_path, case, message):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    with _return_host(tmp_path) as (repo, env, path, selection):
        def run(*args):
            result = _return_arm(repo, env, binary, [*args, "--json"])
            assert secret not in result.stdout + result.stderr
            return result

        args = ["--return-to-release", "--tag", "0.31.0"]
        accepted = _accepted(env)
        state = json.loads(path.read_text())
        secret = "never-print-return-config"
        state["config"]["x-private"] = secret
        labels = state["running"]["Config"]["Labels"]
        if case == "activation":
            labels.pop("org.pseudolife.activation")
        elif case == "unaccepted":
            labels["org.pseudolife.engine"] = secret
        elif case == "bad-id":
            labels["org.pseudolife.activation"] = secret
        elif case == "files":
            files = "com.docker.compose.project.config_files"
            labels[files] = labels[files].rsplit(",", 1)[0]
        elif case == "version":
            state["running_version"] = secret
        elif case == "schema":
            state["running_schema"] = secret
        elif case == "stopped":
            state["running"]["State"]["Running"] = False
        elif case == "env":
            other = repo / "other.env"
            other.write_bytes((repo / "ops/.env").read_bytes())
            labels["com.docker.compose.project.environment_file"] = str(other)
        elif case == "marker":
            state["return_marker"]["images"].clear()
        elif case == "future":
            args[-1] = "999.0.0"
        else:
            path.write_text(json.dumps(state))
            assert run(*args).returncode == 0
            activation = _labels(path)["org.pseudolife.activation"]
            receipt = accepted.parent / f"return-{activation}.json"
            record = json.loads(receipt.read_text(encoding="utf-8"))
            if case != "removed":
                args = ["--rollback-return", activation]
            if case in ("matching", "repeated"):
                assert run(*args).returncode == 0
                assert _labels(path)["org.pseudolife.checkout"] == str(repo)
                if case == "matching":
                    return
            state = json.loads(path.read_text())
            if case == "receipt":
                record["candidate"]["labels"]["org.pseudolife.activation"] = "c" * 32
                receipt.write_text(json.dumps(record), encoding="utf-8")
            elif case in ("image", "repeated"):
                del state["images"][record["rollback"]["tag"]]
            elif case in ("removed", "missing-source"):
                state["canonical_missing"] = True
            elif case == "inspection":
                env["PSEUDOLIFE_DOCKER"] = str(_program(tmp_path / "inspect-error", f"""
import subprocess, sys
if sys.argv[1] == "inspect" and len(sys.argv) == 3:
    raise SystemExit(1)
raise SystemExit(subprocess.call([{env["PSEUDOLIFE_DOCKER"]!r}, *sys.argv[1:]]))
"""))
            elif case in ("moved", "stale"):
                labels = state["running"]["Config"]["Labels"]
                labels["org.pseudolife.activation"] = "c" * 32
                if case == "moved":
                    labels["com.docker.compose.project"] = "new-project"
                    state["failure"] = "missing_project_daemon"
                else:
                    state["config"]["services"][SERVICE]["environment"]["LATER"] = secret
        path.write_text(json.dumps(state))
        assert not (accepted.parent / "pending-return").exists()
        switching = args[0] == "--return-to-release"
        _return_refusal(run, args, path, selection, accepted, message, "The switch did not start. It did not replace the "
                        "daemon" if switching else "This command changed nothing.")
        # Without a journal there is nothing to finish and nothing to undo.
        assert "to roll back:" not in run(*args).stdout


@pytest.mark.parametrize("case", ["rollback", "reconcile", "rerun", "endpoint", "offline", "changed", "retired"])
def test_return_to_release_next_command(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    with _return_host(tmp_path, "health" if case == "offline" else "") as (repo, env, path, selection):
        def run(*args):
            return _return_arm(repo, env, binary, [*args, "--json"])

        def installer(*args):
            return subprocess.run([binary, "installer", "engine", *args, "--repo", str(repo)],
                                  cwd=repo, env=env, capture_output=True, encoding="utf-8", timeout=30)

        args = ["--return-to-release", "--tag", "0.31.0", "--health-retries", "1"]
        original = selection.read_bytes()
        accepted = _accepted(env)
        pending = accepted.parent / "pending-return"
        if case == "endpoint":
            url = env.pop("PSEUDOLIFE_MCP_DAEMON_URL")
            wrong = run(*args)
            assert wrong.returncode == 2 and f"--daemon-url {url}" in wrong.stdout
            assert not stages(json.loads(path.read_text())) and not pending.exists()
            args.extend(["--daemon-url", url])
        result = run(*args)
        if case == "offline":
            assert result.returncode == 1
            journal = pending.read_bytes()
            docker = env["PSEUDOLIFE_DOCKER"]
            env["PSEUDOLIFE_DOCKER"] = str(_program(tmp_path / "offline", """
import pathlib
pathlib.Path("docker-offline").touch()
raise SystemExit(1)
"""))
            failed = run("--check")
            assert (repo / "docker-offline").exists() and pending.read_bytes() == journal
            assert failed.returncode == 2 and "Docker did not answer. Start Docker" in failed.stdout
            env["PSEUDOLIFE_DOCKER"] = docker
            assert "--rollback-return" in run("--check").stdout
            assert pending.read_bytes() == journal
            return
        assert result.returncode == 0, result.stdout
        activation = _labels(path)["org.pseudolife.activation"]
        if case == "rerun":
            repeated = run(*args)
            assert repeated.returncode == 2 and "already release-managed" in repeated.stdout
            assert "pseudolife-mcp update" in repeated.stdout and not pending.exists()
            assert _labels(path)["org.pseudolife.activation"] == activation
            assert json.loads(run().stdout)["mode"] == "release"
            return
        if case == "endpoint":
            return
        assert accepted.stat().st_mtime_ns >= selection.stat().st_mtime_ns
        assert installer("detect").stdout.strip() == "rust"
        original_release = accepted.read_bytes()
        if case in ("reconcile", "changed", "retired"):
            _edit(path, lambda s: s.update(daemon_down=True))
            assert run("--rollback-return", activation, "--health-retries", "1").returncode != 0
            assert pending.exists() and accepted.exists()
            assert _labels(path)["org.pseudolife.checkout"] == str(repo)
            _edit(path, lambda s: s.update(daemon_down=False))
            if case == "changed":
                journal = pending.read_bytes()
                other = json.loads(original_release)
                other["services"][SERVICE]["labels"]["org.pseudolife.activation"] = "c" * 32
                changed = json.dumps(other).encode()
                accepted.write_bytes(changed)
                _return_refusal(run, ["--check", "--tag", "0.31.0"], path, selection, accepted,
                                "docker-compose.release-accepted.json holds a selection", "This command changed nothing.",
                                "The checkout daemon is in place and passed its checks.", "--rollback-return")
                assert pending.read_bytes() == journal and accepted.read_bytes() == changed
                accepted.write_bytes(original_release)
            if case == "retired":
                # Crash between the acceptance rename and journal removal.
                accepted.rename(accepted.with_name("rolled-back-release-fixture.json"))
            run("--check", "--tag", "0.31.0")
        else:
            assert run("--rollback-return", activation).returncode == 0
        assert not pending.exists() and selection.read_bytes() == original
        assert installer("detect").stdout.strip() == "rust-checkout"
        _edit(path, lambda s: s.update(canonical_missing=True))
        detected = installer("detect")
        assert detected.returncode == 0 and detected.stdout.strip() == "rust-checkout"
        refused = installer("prepare", "--engine", detected.stdout.strip())
        assert refused.returncode != 0 and "--return-to-release" in refused.stderr
        assert not accepted.exists()
        backup, = accepted.parent.glob("rolled-back-release-*.json")
        assert backup.read_bytes() == original_release
        # The fixture would otherwise reuse the checkout container ID on retry.
        _edit(path, lambda s: s.update(canonical_missing=False, replacement_id="retry-container"))
        again = run(*args)
        assert again.returncode == 0, again.stdout


@pytest.mark.skipif(sys.platform != "linux", reason="systemd timer and token")
def test_return_to_release_unschedule(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    with _return_host(tmp_path, "health") as (repo, env, path, selection):
        def run(*args):
            return _return_arm(repo, env, binary, [*args, "--json"])

        home = Path(env["HOME"])
        token = Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "unattended-update.token"
        ctl = Path(env["PATH"].split(os.pathsep)[0]) / "systemctl"
        ctl.write_text('#!/bin/sh\necho "$2" >> "$HOME/actions"\n')
        ctl.chmod(0o755)
        shutil.copy2(binary, env["PSEUDOLIFE_SHIM_LAUNCHER"])
        assert run("--schedule", "04:00").returncode == 0
        timer, = home.rglob("*.timer")
        assert run("--return-to-release", "--tag", "0.31.0", "--health-retries", "1").returncode == 1
        pending = _accepted(env).parent / "pending-return"
        journal = pending.read_bytes()
        assert timer.exists() and token.exists()
        assert run("--unschedule").returncode == 0
        assert "disable" in (home / "actions").read_text()
        assert not timer.exists() and not token.exists() and pending.read_bytes() == journal
        assert "--rollback-return" in run("--check").stdout
        assert run("--unschedule").returncode == 0


# What a failing return says (#2110). Once its journal exists the daemon may
# have been replaced, so no shared helper's words may be shown, what was done
# is stated and the recorded way back comes last. FAULT stands for a helper's
# or Docker's own output. A fault picks one Docker call by its arguments, on
# one side of the journal, and replies, or first changes the fixture.
FAULT = "SENTINEL-shared-output"
SHARED_WORDS = (FAULT, "othing was changed", "othing was deployed", "restore that service", "before updating",
                "health gate", "running daemon is unaffected", "restore the original", "cannot inspect")
FAULTY_DOCKER = '''
import json,os,pathlib,shutil,sys
_state=pathlib.Path(os.environ["UPDATE_FIXTURE_STATE"]);_rule=_state.with_name("fault.json");_hit=None
engine=pathlib.Path(os.environ["PSEUDOLIFE_MCP_DATA_DIR"])/"update-engine";journal=engine/"pending-return"
accepted=engine/"docker-compose.release-accepted.json"
if _rule.exists():
 _f=json.loads(_rule.read_text())
 if _f["past"]==journal.exists() and set(_f["match"])<=set(sys.argv) and not set(_f["without"])&set(sys.argv):
  _f["nth"]-=1;_rule.write_text(json.dumps(_f))
  if _f["nth"]==-1:_hit=_f
if _hit:
 if _hit["change"]:
  s=json.loads(_state.read_text());exec(_hit["change"]);_state.write_text(json.dumps(s))
 if _hit["reply"] is not None:
  sys.stdout.write(_hit["reply"]);sys.stderr.write("%s");raise SystemExit(_hit["code"])
try:exec(compile(%r,"docker","exec"))
except SystemExit:
 if not (_hit and _hit["late"]):raise
 sys.stderr.write("%s");raise SystemExit(1)
'''


def _faulty(tmp_path, env):
    env["PSEUDOLIFE_DOCKER"] = str(_program(tmp_path / "faulty-docker", FAULTY_DOCKER % (FAULT, DOCKER, FAULT)))


def _fault(path, *match, past=True, nth=0, without=(), reply=FAULT, code=1, change=None, late=False):
    if change or late:
        reply = None
    path.with_name("fault.json").write_text(json.dumps({
        "past": past, "match": match, "nth": nth, "without": without, "reply": reply, "code": code,
        "change": change, "late": late}), encoding="utf-8")


DAEMON = "pseudolife-mcp-daemon"
LOOKED_AT = {"match": ("inspect", DAEMON), "without": ("-f",)}
LISTED = {"match": ("ps", "pseudolife-daemon")}
MAY = "the daemon may have been replaced"
RELEASED = "The release daemon is in place."
RESTORED = "The checkout daemon is back in place."
STOPPED = 's["running"]["State"]["Running"]=False'
UNKNOWN = 's["running"]["State"]["Running"]="unknown"'
MOUNTED = 's["running"]["Mounts"].append({"Type":"bind","Source":"/x","Destination":"/x","RW":True})'
KEPT = 'journal.rename(engine/"kept-journal");journal.mkdir();(journal/"x").touch()'
OTHER = ('accepted.write_text(json.dumps({"services":{"pseudolife-daemon":{"labels":'
         '{"org.pseudolife.engine":"rust","org.pseudolife.activation":"c"*32}}}}))')


def _faults(table, *windows):
    """A table's cases. Hosted Windows runs them one after another in a bounded step, so it takes those that
    rest on its paths, quoting or file replacement; the rest are the same Rust. PSEUDOLIFE_RETURN_FAULTS=all
    runs every case there too, as the Windows dev VM does."""
    assert set(windows) <= set(table)
    every = os.name != "nt" or os.environ.get("PSEUDOLIFE_RETURN_FAULTS") == "all"
    return [case if every or case in windows else pytest.param(case, marks=pytest.mark.skip(
        reason="same path as on Linux; PSEUDOLIFE_RETURN_FAULTS=all runs it")) for case in table]


def _quoted(value):
    return "'" + str(value).replace("'", "''" if os.name == "nt" else "'\"'\"'") + "'"


def _command(binary, arguments, url):
    call = "& " if os.name == "nt" else ""
    return f"{call}{_quoted(binary)} update {arguments} --daemon-url {_quoted(url)}"


def _shell(command, repo, env, check=True):
    shell = ([shutil.which("pwsh") or "pwsh", "-NoProfile", "-NonInteractive", "-Command"]
             if os.name == "nt" else ["/bin/sh", "-ec"])
    return subprocess.run([*shell, command], cwd=repo, env=env, check=check, timeout=60, capture_output=True,
                          encoding="utf-8")


def _everything(result, env, path):
    """All a run can show: its streams, its report, the unattended log and the desktop notices."""
    shown = [result.stdout, result.stderr]
    for record in (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "unattended-update.log", path.with_name("notices.jsonl")):
        if record.exists():
            shown.append(record.read_text(encoding="utf-8"))
    return "\n".join(shown)


def _halted(result, env, path, said, back, code=1):
    """The failure of a run whose journal exists: its own words, what was done, the way back last."""
    assert result.returncode == code, result.stdout + result.stderr
    shown = _everything(result, env, path)
    for words in SHARED_WORDS:
        assert words not in shown, shown
    report = json.loads(result.stdout)
    assert report["exit_code"] == code and not report["ok"]
    message = report["steps"][-1]
    assert message.startswith("WARNING: "), message
    for text in said:
        assert text in message, message
    head, _, command = message.rpartition("\nto roll back:\n")
    assert head and command == back, message
    assert sum("to roll back" in step for step in report["steps"]) == 1
    return message


def _undo(state):
    """What Docker itself no longer shows once the injected change is over."""
    state["running"]["State"]["Running"] = True
    state["running"]["Mounts"] = [m for m in state["running"]["Mounts"] if m["Destination"] != "/x"]


def _return_switched(run, path, env, tag="0.31.0"):
    assert run("--return-to-release", "--tag", tag).returncode == 0
    return _labels(path)["org.pseudolife.activation"]


SWITCH_FAULTS = {
    "frozen config": ({"match": ("config",)}, "Stopped while checking the temporary Compose file", None),
    "up": ({"match": ("up",)}, "Stopped while running Docker Compose", MAY),
    "up after replacing": ({"match": ("up",), "late": True}, "Stopped while running Docker Compose", MAY),
    "up without replacing": ({"match": ("up",), "reply": "", "code": 0},
                             "The daemon is not the release daemon of this switch.", MAY),
    "health": ("health", "Stopped while waiting for the daemon to pass its health check.", MAY),
    "bank read": ("read", "Stopped while waiting for the daemon to pass its health check.", MAY),
    "postgres ps": ({"match": ("ps", "pseudolife-pg")}, "asking Docker Compose for the PostgreSQL container", MAY),
    "postgres changed": ({"match": ("ps", "pseudolife-pg"), "reply": "another-pg", "code": 0},
                         "The PostgreSQL container changed.", MAY),
    "image": ({"match": ("image", "inspect")}, "Stopped while looking up the rollback image.", MAY),
    "acceptance unreadable": ({"match": ("image", "inspect"), "change": 'accepted.write_text("{")'},
                              "Stopped while reading the accepted release selection.", MAY),
    "overlay unreadable": ({"match": ("image", "inspect"), "change":
                            '[f.write_text("{") for f in engine.glob("docker-compose.rollback-*")]'},
                           "Stopped while reading the rollback overlay.", MAY),
    "checkout selection": ({"match": ("image", "inspect"), "change":
                            'f=pathlib.Path(s["config"]["selection"]);f.rename(f.with_name("kept-selection"))'},
                           "Stopped while checking the checkout's accepted selection.", MAY),
    "checkout config": ({"match": ("config",), "nth": 1}, "reading the checkout's Compose configuration", MAY),
    "release config": ({"match": ("config",), "nth": 2}, "reading the release's Compose configuration", MAY),
    "inspect": (LOOKED_AT, "Stopped while reading the daemon container's details from Docker.", MAY),
    "stopped": ({**LOOKED_AT, "change": STOPPED}, "The daemon is stopped.", MAY),
    "state unreadable": ({**LOOKED_AT, "change": UNKNOWN}, "Docker did not say whether the daemon is running.", MAY),
    "daemon ps": (LISTED, "Stopped while asking Docker Compose for the daemon container.", RELEASED),
    "none listed": ({**LISTED, "reply": "", "code": 0}, "lists no daemon container", RELEASED),
    "several listed": ({**LISTED, "reply": "one\ntwo", "code": 0}, "lists more than one daemon container", RELEASED),
    "mounts": ({**LOOKED_AT, "change": MOUNTED}, "comparing the daemon with its Compose project", RELEASED),
    "accept": ({**LISTED, "change": "accepted.mkdir()"},
               "Stopped while recording the release as accepted.", "The release may have been recorded as accepted."),
    "clear": ({**LISTED, "change": KEPT},
              "Stopped while removing the record of this switch.", "The release is recorded as accepted."),
}


@pytest.mark.parametrize("case", _faults(SWITCH_FAULTS, "up after replacing", "daemon ps", "accept", "clear"))
def test_return_to_release_failure_after_its_journal(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    fault, cause, changed = SWITCH_FAULTS[case]
    with _return_host(tmp_path, fault if isinstance(fault, str) else "") as (repo, env, path, selection):
        def run(*args):
            return _return_arm(repo, env, binary, [*args, "--json", "--health-retries", "1"])

        # The fixture's configuration carries the path for the case that moves it.
        _edit(path, lambda s: s["config"].update(selection=str(selection)))
        original, checkout = selection.read_bytes(), _labels(path)["org.pseudolife.activation"]
        _faulty(tmp_path, env)
        if isinstance(fault, dict):
            _fault(path, *fault["match"], **{k: v for k, v in fault.items() if k != "match"})
        # The command names the recorded address, which the default is not.
        url = env.pop("PSEUDOLIFE_MCP_DAEMON_URL")
        failed = run("--return-to-release", "--tag", "0.31.0", "--daemon-url", url)
        engine = _accepted(env).parent
        pending = engine / "pending-return"
        kept = engine / "kept-journal"
        record = json.loads((kept if kept.exists() else pending).read_text(encoding="utf-8"))
        activation = record["candidate"]["labels"]["org.pseudolife.activation"]
        back = _command(binary, f"--rollback-return {activation}", url)
        message = _halted(failed, env, path, [cause, changed or "recorded as unfinished"], back)
        assert pending.exists() and selection.exists() == (case != "checkout selection")
        if changed is None:
            assert "replaced" not in message and "in place" not in message
        assert (RELEASED in message) == (changed not in (None, MAY)), message
        assert ("to finish" in message) == (case == "clear")
        # Undo only what the fault itself put in the way, then run what was printed.
        path.with_name("fault.json").unlink(missing_ok=True)
        _edit(path, _undo)
        if case == "accept":
            _accepted(env).rmdir()
        elif case == "acceptance unreadable":
            _accepted(env).unlink()
        elif case == "overlay unreadable":
            overlay, = engine.glob("docker-compose.rollback-*")
            overlay.write_text(json.dumps({"services": {SERVICE: record["restore_service"]}}), encoding="utf-8")
        elif case == "checkout selection":
            selection.with_name("kept-selection").rename(selection)
        elif case == "clear":
            shutil.rmtree(pending)
            kept.rename(pending)
            finish, = [line for line in message.splitlines() if "--check" in line]
            assert finish == _command(binary, "--check", url)
            # Discovery is offline, so the check itself fails after finishing.
            _shell(finish, repo, env, check=False)
            assert not pending.exists() and _labels(path)["org.pseudolife.release"] == "0.31.0"
        _shell(back, repo, env)
        assert _labels(path)["org.pseudolife.activation"] == checkout
        assert json.loads(path.read_text())["running"]["Image"] == "sha256:validated"
        assert selection.read_bytes() == original and not pending.exists()


ROLLBACK_FAULTS = {
    "frozen config": ({"match": ("config",)}, "Stopped while checking the temporary Compose file", None, 2),
    "up": ({"match": ("up",)}, "Stopped while running Docker Compose", MAY, 1),
    "up after replacing": ({"match": ("up",), "late": True}, "Stopped while running Docker Compose", MAY, 1),
    "up without replacing": ({"match": ("up",), "reply": "", "code": 0},
                             "The daemon is not the recorded checkout daemon.", MAY, 2),
    "inspect": (LOOKED_AT, "Stopped while reading the daemon container's details from Docker.", MAY, 2),
    "daemon ps": (LISTED, "Stopped while asking Docker Compose for the daemon container.", MAY, 2),
    "none listed": ({**LISTED, "reply": "", "code": 0}, "lists no daemon container", MAY, 2),
    "several listed": ({**LISTED, "reply": "one\ntwo", "code": 0}, "Keep the source daemon release-container.", MAY, 2),
    "stopped": ({**LOOKED_AT, "change": STOPPED}, "The daemon is stopped.", RESTORED, 2),
    "mounts": ({**LOOKED_AT, "change": MOUNTED}, "comparing the daemon with its Compose project", RESTORED, 2),
    "health": ({"match": ("up",), "change": 's["daemon_down"]=True'},
               "Stopped while waiting for the daemon to pass its health check.", RESTORED, 1),
    "docker silent": ({"match": ("inspect", "{{.Id}}", DAEMON)}, "Docker did not answer.", RESTORED, 2),
    "final config": ({"match": ("config",), "nth": 1},
                     "Stopped while reading the checkout's Compose configuration.", RESTORED, 2),
    "final ps": ({**LISTED, "nth": 1}, "Stopped while asking Docker Compose for the daemon container.", RESTORED, 2),
    "other acceptance": ({**LISTED, "nth": 1, "change": OTHER},
                         "holds a selection that this switch neither wrote nor replaced", RESTORED, 2),
    "clear": ({**LISTED, "nth": 1, "change": KEPT},
              "Stopped while removing the record of this switch.", "The accepted release selection was moved aside.", 1),
}


@pytest.mark.parametrize("case", _faults(ROLLBACK_FAULTS, "several listed", "clear"))
def test_return_to_release_failure_of_its_rollback(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    fault, cause, changed, code = ROLLBACK_FAULTS[case]
    with _return_host(tmp_path) as (repo, env, path, selection):
        def run(*args):
            return _return_arm(repo, env, binary, [*args, "--json", "--health-retries", "1"])

        checkout = _labels(path)["org.pseudolife.activation"]
        url = env["PSEUDOLIFE_MCP_DAEMON_URL"]
        activation = _return_switched(run, path, env)
        accepted = _accepted(env)
        release = accepted.read_bytes()
        _faulty(tmp_path, env)
        _fault(path, *fault["match"], **{k: v for k, v in fault.items() if k != "match"})
        failed = run("--rollback-return", activation)
        back = _command(binary, f"--rollback-return {activation}", url)
        message = _halted(failed, env, path, [cause, changed or "recorded as unfinished"], back, code)
        assert (RESTORED in message) == (changed not in (None, MAY)), message
        assert ("to finish" in message) == (case == "clear")
        assert "An earlier switch" not in message
        pending = accepted.parent / "pending-return"
        assert pending.exists()
        path.with_name("fault.json").unlink()
        _edit(path, _undo)
        if case == "health":
            _edit(path, lambda s: s.update(daemon_down=False))
        elif case == "other acceptance":
            accepted.write_bytes(release)
        elif case == "clear":
            shutil.rmtree(pending)
            pending.with_name("kept-journal").rename(pending)
        _shell(back, repo, env)
        assert _labels(path)["org.pseudolife.activation"] == checkout
        assert not pending.exists() and not accepted.exists()


RECOVERY_FAULTS = {
    # The release daemon runs but was never accepted, so only a rollback is left.
    "unfinished": (None, "This command cannot finish the recorded switch.", 1),
    "docker silent": ({"match": ("inspect", "{{.Id}}", DAEMON)}, "Docker did not answer.", 2),
    "config": ({"match": ("config",)}, "Stopped while reading the checkout's Compose configuration.", 2),
    "daemon ps": (LISTED, "Stopped while asking Docker Compose for the daemon container.", 2),
    "several listed": ({**LISTED, "reply": "one\ntwo", "code": 0}, "Keep the source daemon fixture-daemon.", 2),
    "image": ({"match": ("image", "inspect")}, "Stopped while looking up the rollback image.", 2),
    "address": ("address", "This switch was recorded for the daemon at ", 2),
    "moved": ("moved", "The daemon is neither the recorded checkout daemon nor the recorded release daemon.", 2),
    # The release was accepted and only the journal was left behind.
    "accepted, unhealthy": ("unhealthy", "The daemon does not report that it is healthy.", 2),
    "accepted, mounts": ({**LOOKED_AT, "change": MOUNTED}, "comparing the daemon with its Compose project", 2),
    "accepted, clear": ({**LISTED, "change": KEPT}, "Stopped while removing the record of this switch.", 1),
}


@pytest.mark.parametrize("case", _faults(RECOVERY_FAULTS, "address", "accepted, clear"))
def test_return_to_release_failure_of_its_recovery(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    fault, cause, code = RECOVERY_FAULTS[case]
    with _return_host(tmp_path) as (repo, env, path, selection):
        def run(*args):
            return _return_arm(repo, env, binary, [*args, "--json", "--health-retries", "1"])

        checkout, url = _labels(path)["org.pseudolife.activation"], env["PSEUDOLIFE_MCP_DAEMON_URL"]
        engine = _accepted(env).parent
        pending = engine / "pending-return"
        _faulty(tmp_path, env)
        if case.startswith("accepted"):
            _fault(path, *LISTED["match"], change=KEPT)
        else:
            _edit(path, lambda s: s.update(failure="health"))
        assert run("--return-to-release", "--tag", "0.31.0").returncode == 1
        activation = _labels(path)["org.pseudolife.activation"]
        path.with_name("fault.json").unlink(missing_ok=True)
        if case.startswith("accepted"):
            assert _accepted(env).exists()
            shutil.rmtree(pending)
            (engine / "kept-journal").rename(pending)
        _edit(path, lambda s: s.update(failure="health" if fault == "unhealthy" else ""))
        if fault == "address":
            del env["PSEUDOLIFE_MCP_DAEMON_URL"]
        elif fault == "moved":
            _edit(path, lambda s: s["running"]["Config"]["Labels"].update({"org.pseudolife.activation": "c" * 32}))
        journal, before = pending.read_bytes(), json.loads(path.read_text())["running"]
        back = _command(binary, f"--rollback-return {activation}", url)
        # Every entry says the same: a plain update, a check and a scheduled run.
        for args in ([], ["--check"], ["--unattended", "--tag", "0.31.0"]):
            if isinstance(fault, dict):
                _fault(path, *fault["match"], **{k: v for k, v in fault.items() if k != "match"})
            result = run(*args)
            message = _halted(result, env, path, [cause], back, code)
            path.with_name("fault.json").unlink(missing_ok=True)
            if case == "accepted, clear":
                assert "may still be there. The release daemon is in place and passed its checks." in message
                assert "An earlier switch" not in message
                shutil.rmtree(pending)
                (engine / "kept-journal").rename(pending)
            else:
                assert "This command changed nothing. An earlier switch to release 0.31.0" in message
            _edit(path, _undo)
            finish = _command(binary, "--check", url)
            assert (finish in message) == (case in ("accepted, clear", "address")), message
            assert pending.read_bytes() == journal
            state = json.loads(path.read_text())
            assert state["running"] == before and stages(state) == ["pull", "backup", "tag", "up"]
        log = (Path(env["PSEUDOLIFE_MCP_DATA_DIR"]) / "unattended-update.log").read_text(encoding="utf-8")
        assert log.count("stopped: ") == 1 and log.rstrip().endswith(back)
        if fault == "moved":
            _edit(path, lambda s: s["running"]["Config"]["Labels"].update({"org.pseudolife.activation": activation}))
        _edit(path, lambda s: s.update(failure=""))
        _shell(back, repo, env)
        assert _labels(path)["org.pseudolife.activation"] == checkout and not pending.exists()


PREPARATION_FAULTS = {
    # The decisive control: the same lookup may keep the shared words here.
    "daemon ps": (LISTED, "restore that service in this Compose project before updating", 2),
    "postgres ps": ({"match": ("ps", "pseudolife-pg")}, "restore that service in this Compose project", 2),
    "docker silent": ({"match": ("inspect", "{{.Id}}", DAEMON)}, "start Docker", 2),
    "inspect": (LOOKED_AT, "return inspection: ", 2),
    "project config": ({"match": ("config",)}, "cannot resolve the Compose project", 2),
    "checkout config": ({"match": ("config",), "nth": 1}, "cannot resolve the original checkout", 2),
    "pull": ({"match": ("pull",)}, "docker pull", 1),
    "published image": ({"match": ("image", "inspect")}, "published image: ", 2),
    "image schema": ({"match": ("run", "--schema-version")}, "schema version", 2),
    "backup": ("backup", "", None),
    "check-config": ({"match": ("run", "check-config")}, "could not check this bank's configuration", 1),
    "provision": ({"match": ("run", "provision")}, "", 1),
    "tag": ({"match": ("tag",)}, "could not tag the running image for rollback", 1),
    "recheck postgres": ({"match": ("ps", "pseudolife-pg"), "nth": 2},
                         "Stopped while asking Docker Compose for the PostgreSQL container.", 2),
    "recheck config": ({"match": ("config",), "nth": 2}, "reading the checkout's Compose configuration", 2),
    "recheck stopped": ({**LOOKED_AT, "nth": 2, "change": STOPPED}, "found stopped. Start the daemon and retry", 2),
    "recheck replaced": ({**LOOKED_AT, "nth": 2, "change": STOPPED + ';s["running"]["Id"]="other"'},
                         "found a stopped container.", 2),
}


@pytest.mark.parametrize("case", _faults(PREPARATION_FAULTS, "daemon ps", "recheck stopped"))
def test_return_to_release_failure_before_its_journal(tmp_path, case):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    fault, words, code = PREPARATION_FAULTS[case]
    with _return_host(tmp_path, fault if isinstance(fault, str) else "") as (repo, env, path, selection):
        accepted = _accepted(env)
        accepted.parent.mkdir(parents=True, exist_ok=True)
        previous = {"services": {SERVICE: {"image": "x", "labels": {
            "org.pseudolife.engine": "rust", "org.pseudolife.activation": "b" * 32}}}}
        accepted.write_text(json.dumps(previous), encoding="utf-8")
        _faulty(tmp_path, env)
        if isinstance(fault, dict):
            _fault(path, *fault["match"], past=False, **{k: v for k, v in fault.items() if k != "match"})
        before = json.loads(path.read_text())["running"]
        kept = [selection.read_bytes(), accepted.read_bytes()]
        failed = _return_arm(repo, env, binary, ["--return-to-release", "--tag", "0.31.0", "--json"])
        assert failed.returncode == (code or failed.returncode) != 0, failed.stdout
        message = json.loads(failed.stdout)["steps"][-1]
        assert words in message, message
        assert message.endswith("The switch did not start. It did not replace the daemon or change its selection "
                                "files or the bank's contents."), message
        assert "to roll back" not in message
        assert not (accepted.parent / "pending-return").exists()
        assert [selection.read_bytes(), accepted.read_bytes()] == kept
        state = json.loads(path.read_text())
        assert "up" not in stages(state) and not state.get("pg_ups")
        if "change" not in (fault if isinstance(fault, dict) else {}):
            assert state["running"] == before
        assert ("Start the daemon" in message) == (case == "recheck stopped")


def test_return_to_release_names_a_program_that_exists(tmp_path):
    """The journal records the client that made the switch. A later update prunes its runtime, and a
    build of a checkout is cleaned: the running client then stands in, the rest as recorded."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    with _return_host(tmp_path, "health") as (repo, env, path, selection):
        checkout, url = _labels(path)["org.pseudolife.activation"], env["PSEUDOLIFE_MCP_DAEMON_URL"]
        old = tmp_path / "it's an old runtime" / Path(binary).name
        old.parent.mkdir()
        shutil.copy2(binary, old)
        args = ["--return-to-release", "--tag", "0.31.0", "--json", "--health-retries", "1"]
        failed = _return_arm(repo, env, str(old), args)
        activation = _labels(path)["org.pseudolife.activation"]
        for program in (old, binary):
            back = _command(program, f"--rollback-return {activation}", url)
            if program == binary:
                old.unlink()
            message = json.loads(_return_arm(repo, env, binary, ["--check", "--json"]).stdout)["steps"][-1]
            assert message.endswith("\nto roll back:\n" + back), message
        assert _command(old, f"--rollback-return {activation}", url) in failed.stdout.replace("\\\"", "\"").replace(
            "\\\\", "\\")
        _shell(back, repo, env)
        assert _labels(path)["org.pseudolife.activation"] == checkout


def test_return_to_release_lock_and_unreadable_record(tmp_path):
    """No command helps here: the rollback takes the same lock and reads the same record."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    with _return_host(tmp_path, "health") as (repo, env, path, selection):
        def run(*args):
            return _return_arm(repo, env, binary, [*args, "--json", "--health-retries", "1"])

        assert run("--return-to-release", "--tag", "0.31.0").returncode == 1
        activation = _labels(path)["org.pseudolife.activation"]
        pending = _accepted(env).parent / "pending-return"
        journal = pending.read_bytes()
        rollback = ["--rollback-return", activation]
        with _held_update_lock(env) as holder:
            for args in ([], ["--check"], rollback):
                held = run(*args)
                message = json.loads(held.stdout)["steps"][-1]
                assert held.returncode == 2 and f"is running (pid {holder})" in message
                assert "this command changed nothing. Run it again when that one has ended" in message
                assert not any(words in _everything(held, env, path) for words in SHARED_WORDS)
                assert "to roll back" not in message
        pending.write_bytes(b"{")
        for args in ([], ["--check"], rollback):
            refused = run(*args)
            message = json.loads(refused.stdout)["steps"][-1]
            assert refused.returncode == 2 and str(pending) in message and "its contents are not valid" in message
            assert "Nothing can finish or undo that switch until this file can be read. Keep it" in message
            assert "to roll back" not in message and pending.read_bytes() == b"{"
            assert not any(words in _everything(refused, env, path) for words in SHARED_WORDS)
        installer = [binary, "installer", "engine", "prepare", "--repo", str(repo), "--engine", "rust"]
        refused = subprocess.run(installer, cwd=repo, env=env, capture_output=True, encoding="utf-8", timeout=30)
        assert refused.returncode != 0 and str(pending) in refused.stderr and "Keep the file" in refused.stderr
        pending.write_bytes(journal)
        refused = subprocess.run(installer, cwd=repo, env=env, capture_output=True, encoding="utf-8", timeout=30)
        assert refused.returncode != 0
        assert _command(binary, "--check", env["PSEUDOLIFE_MCP_DAEMON_URL"]) in refused.stderr


@pytest.mark.parametrize("fault", ["", "up", "tag"])
def test_return_to_release_shows_no_secret(tmp_path, fault):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    with _return_host(tmp_path) as (repo, env, path, selection):
        secrets = ["planted-in-config", "planted-in-env-file", "planted-in-address", "fixture-bearer"]
        _edit(path, lambda s: s["config"].update({"x-private": secrets[0]}))
        with (repo / "ops/.env").open("a", encoding="utf-8") as file:
            file.write(f"OTHER_SECRET={secrets[1]}\n")
        url = env["PSEUDOLIFE_MCP_DAEMON_URL"]
        env["PSEUDOLIFE_MCP_DAEMON_URL"] = url.replace("://", f"://user:{secrets[2]}@")
        _faulty(tmp_path, env)
        if fault:
            _fault(path, fault, past=fault == "up")
        shown = []

        def run(*args):
            # Text and JSON output, both with the user part still in the address.
            result = _return_arm(repo, env, binary, args)
            shown.append(_everything(result, env, path))
            return result

        result = run("--return-to-release", "--tag", "0.31.0")
        assert (result.returncode == 0) == (not fault), shown[-1]
        path.with_name("fault.json").unlink(missing_ok=True)
        activation = _labels(path)["org.pseudolife.activation"]
        if fault != "tag":
            receipt, = _accepted(env).parent.glob("return-*.json")
            activation = json.loads(receipt.read_text(encoding="utf-8"))["candidate"]["labels"][
                "org.pseudolife.activation"]
            assert f"--daemon-url {_quoted(url)}" in shown[-1]
            run("--check", "--tag", "0.31.0", "--json")
            # An address that differs only in its user part is the recorded one.
            assert run("--rollback-return", activation, "--json").returncode == (0 if not fault else 2)
        for text in shown:
            assert not [secret for secret in secrets if secret in text], text


def test_return_to_release_after_an_ownership_repair(tmp_path):
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    unaffected = "only owners changed, and the running daemon is unaffected"
    for fault, past in (("tag", False), ("up", True)):
        with _return_host(tmp_path / fault) as (repo, env, path, selection):
            _edit(path, lambda s: s.update(ownership={"unusable": [["0", "/data/config.yaml"]]}))
            _faulty(tmp_path / fault, env)
            _fault(path, fault, past=past)
            failed = _return_arm(repo, env, binary, ["--return-to-release", "--tag", "0.31.0", "--json"])
            assert failed.returncode == 1, failed.stdout
            steps = json.loads(failed.stdout)["steps"]
            assert "repair /data" in ownership_stages(json.loads(path.read_text()))
            assert sum("gave 1 root-owned entry" in step for step in steps) == (1 if past else 2)
            assert any(unaffected in step for step in steps) != past
            assert ("--rollback-return" in steps[-1]) == past


def test_an_ordinary_update_keeps_its_own_ownership_note(tmp_path):
    """The note a failed return leaves out, on the update it was written for."""
    binary = _native_binary()
    if not binary:
        pytest.skip("set PSEUDOLIFE_UPDATE_TEST_BINARY")
    context, repo, env, path = ownership_host(tmp_path, "release", unusable=[("0", "/data/config.yaml")], failure="up")
    try:
        failed = run_arm(repo, env, binary, ownership_args("release", repo))
        assert failed.returncode == 1, failed.stdout
        last = json.loads(failed.stdout)["steps"][-1]
        assert last.startswith("WARNING: before that, this update gave 1 root-owned entry in the daemon's state volume")
        assert last.endswith("; only owners changed, and the running daemon is unaffected")
    finally:
        context.__exit__(None, None, None)
