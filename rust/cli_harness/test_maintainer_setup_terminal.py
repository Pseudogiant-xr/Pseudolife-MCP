"""``maintainer setup`` in a real terminal, from the link to the owner's yes.

A program stands in for Docker and keeps the bank's keys and codes in one
file; the test changes that file as the browser, another window or a restarted
container would. Each conversation runs the built native client.
"""
import json
import os
import shlex
import sys
import time

import pytest

from ._terminal_dialogue import talk
from .fixture_daemon import FixtureDaemon, json_body

CODE = "FIXTUREKEY"
SIGNIN = "ABCD-EFGH-JKMN"
ID = "-dashKeyAAAA"
ASK = "Is this yours?"
SETUP = "pseudolife-mcp maintainer setup"

_DOCKER = r'''
import hashlib, json, os, pathlib, sys, time
path = pathlib.Path(__file__).with_name("state.json")
state = json.loads(path.read_text(encoding="utf-8"))
a = sys.argv[1:]

def save(*call):
    state["calls"].append(list(call))
    fresh = path.with_suffix(".docker")
    fresh.write_text(json.dumps(state), encoding="utf-8")
    for attempt in range(100):
        try:
            os.replace(fresh, path)
            return
        except PermissionError:
            time.sleep(0.02)
    raise SystemExit("could not save the fixture state")

if a[0] == "inspect":
    if a[-1] not in state["containers"]:
        sys.exit("Error: No such object: " + a[-1])
    if "Running" in a[2]: print("true" if state["containers"][a[-1]] else "false")
    elif "Ports" in a[2]: print(json.dumps({"8765/tcp": [{"HostIp": "127.0.0.1", "HostPort": state["port"]}]}))
    else: print("rust")
    raise SystemExit
if a[0] == "ps":
    assert a[1:] == ["--filter", "label=org.pseudolife.engine", "--format", "{{.Names}}"], a
    print("\n".join(name for name, running in state["containers"].items() if running))
    raise SystemExit
assert a[:4] == ["exec", "-e", "PSEUDOLIFE_DAEMON_EXEC=1", state["container"]] or a[:2] == ["exec", state["container"]], a
if state.get("down"):
    sys.exit("Error response from daemon: container is restarting")
a = a[a.index("pseudolife-mcp") + 1:]
if a == ["console", "--no-open", "--json"]:
    if state.get("no_token"): sys.exit(3)
    save("console")
    print(json.dumps({"state": "printed", "code": "ABCD-EFGH-JKMN", "url": "https://elsewhere.example/"}))
    raise SystemExit
assert a[0] == "maintainer", a
a = a[1:]
if a == ["setup", "--host-state"]:
    print(json.dumps({"config_path": "/data/config.yaml", "rp_id": "localhost", "origin": state["origin"],
                      "problem": None, "keys": state["keys"], "codes": state["codes"], "keys_error": None}))
elif a == ["setup", "--host-owner"] and not state.get("old_image"):
    print(json.dumps({"owner": state.get("container_owner", True)}))
elif a[:2] == ["setup", "--host-reject"] and not state.get("old_image"):
    if state.pop("yes_first", False):  # another window's yes got there first
        for k in state["keys"]: k["state"] = "active"
    removed = [k for k in state["keys"] if k["prefix"] == a[2] and k["state"] == "pending"]
    for k in removed: k["state"] = "revoked"
    save("reject", a[2])
    print(json.dumps({"removed": bool(removed)}))
elif a[:1] == ["setup"]:
    print("refused: usage: pseudolife-mcp maintainer setup --host-state | --host-write <rp_id> <origin>", file=sys.stderr)
    raise SystemExit(2)
elif a == ["enrol-code", "--no-wait"]:
    if state.get("refuse"):
        print("fixture-refusal", file=sys.stderr)
        raise SystemExit(2)
    if any(k["state"] != "revoked" for k in state["keys"]):
        print("refused: a passkey is already pending or active", file=sys.stderr)
        raise SystemExit(1)
    code = "FIXTUREKEY" if not any(c[0] == "enrol-code" for c in state["calls"]) else "SECONDCODE"
    state["codes"] = [{"id": hashlib.sha256(code.encode()).hexdigest()[:16], "failed_attempts": 0}]
    save("enrol-code")
    print("One-time enrolment code: " + code + "\nValid for 10 minutes. Enter it in the Console.")
elif a[:2] in (["confirm", "--"], ["revoke", "--"]):
    found = [k for k in state["keys"] if k["prefix"] == a[2] and (a[0] == "revoke" or k["state"] == "pending")]
    if len(found) != 1:
        print("refused: no single passkey matches that prefix", file=sys.stderr)
        raise SystemExit(1)
    found[0]["state"] = {"confirm": "active", "revoke": "revoked"}[a[0]]
    if a[0] == "confirm" and state.get("down_after_yes"): state["down"] = True
    save(*a)
    print("ok")
elif a == ["reset", "--yes"]:
    for key in state["keys"]: key["state"] = "revoked"
    save(*a)
    print("ok")
else:
    raise AssertionError(a)
'''


def key(**fields):
    return {"prefix": ID, "label": "Chrome on Windows", "state": "pending", "created_at": time.time(),
            "active_from": None, "last_used_at": None, "signs_in": True, **fields}


def active(**fields):
    return key(state="active", active_from=time.time() - 3600, last_used_at=time.time() - 7200, **fields)


class Host:
    def __init__(self, tmp_path, *arguments, containers=None, token=True, **state):
        self.folder, self.arguments = tmp_path, arguments
        candidate = os.environ.get("R1_PAIR_CANDIDATE") or os.environ.get("PSEUDOLIFE_RUST_BINARY")
        if not candidate:
            pytest.skip("R1_PAIR_CANDIDATE is required for the native proof")
        self.candidate = candidate
        self.daemon = FixtureDaemon({"/health": json_body({"status": "ok", "auth": True})})
        port = self.daemon.url.rsplit(":", 1)[1]
        self.origin = f"http://localhost:{port}"
        self.daemon.routes["/api/maintainer"] = json_body({"rp_id": "localhost", "origin": self.origin})
        if token:
            self.daemon.routes["/api/console/link"] = json_body({"code": SIGNIN, "url": "https://elsewhere.example/"})
        self.state = tmp_path / "state.json"
        containers = containers or {"pseudolife-mcp-daemon": True}
        self.state.write_text(json.dumps({
            "containers": containers, "container": next(iter(containers)), "port": port, "origin": self.origin,
            "keys": [], "codes": [], "calls": [], **state}), encoding="utf-8")
        script = tmp_path / "docker_fixture.py"
        script.write_text(_DOCKER, encoding="utf-8")
        docker = tmp_path / ("docker.cmd" if os.name == "nt" else "docker")
        docker.write_text(
            f'@echo off\n"{sys.executable}" "{script}" %*\n' if os.name == "nt" else
            f'#!/bin/sh\nexec {shlex.quote(sys.executable)} {shlex.quote(str(script))} "$@"\n', encoding="utf-8")
        docker.chmod(0o700)
        self.env = {k: v for k, v in os.environ.items()
                    if not k.startswith(("PSEUDOLIFE_", "SSH_"))}
        self.env.update(HOME=str(tmp_path), USERPROFILE=str(tmp_path), USER="owner",
                        PSEUDOLIFE_MCP_DATA_DIR=str(tmp_path / "data"), PSEUDOLIFE_DOCKER=str(docker))
        if token:
            self.env["PSEUDOLIFE_MCP_TOKEN"] = "fixture-console-token"

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.daemon.close()

    def talk(self, *steps, readonly=False):
        """The conversation; the whole screen on one line, and the exit code."""
        result = talk([self.candidate, "maintainer", "setup", *self.arguments], self.env, list(steps),
                      self.state, self.folder, readonly)
        return result["exit_code"], result["screen"].replace("\n", "")

    def now(self):
        return json.loads(self.state.read_text(encoding="utf-8"))

    def calls(self, *names):
        return [c for c in self.now()["calls"] if not names or c[0] in names]


def test_one_link_one_question_and_done(tmp_path):
    with Host(tmp_path) as host:
        code, screen = host.talk(
            {"expect": "Waiting for the key."},
            # Typed too early: it must not answer a question nobody has seen.
            {"send": "y"},
            {"set": {"keys": [key()]}},
            {"expect": ASK},
            {"send": ""},
            {"expect": ASK, "times": 2},
            {"send": "y"})
        assert code == 0, screen
        assert f"{host.origin}/ui/#/signin?code={SIGNIN}&to=settings&key={CODE}" in screen
        assert "elsewhere.example" not in screen
        assert screen.count("/ui/#/") == 1
        assert "Chrome on Windows" in screen and ID in screen and "just now" in screen
        assert 'Done. "Chrome on Windows" signs you in to the Console' in screen
        assert host.calls("confirm", "reject", "revoke") == [["confirm", "--", ID]]
        assert len(host.calls("enrol-code")) == 1


@pytest.mark.parametrize("readonly", [False, True], ids=["usual", "input-without-write-right"])
@pytest.mark.parametrize("early", ["y", "n"])
def test_what_was_typed_before_the_question_appeared_never_answers_it(tmp_path, early, readonly):
    """The first question of a run comes after several silent calls: a person
    who types meanwhile has not seen the key."""
    with Host(tmp_path, keys=[key()]) as host:
        code, screen = host.talk({"send": early}, {"send": early}, {"expect": ASK}, {"send": ""},
                                 {"expect": ASK, "times": 2}, {"interrupt": True}, readonly=readonly)
        assert code == 130, screen
        assert host.calls() == [] and host.now()["keys"][0]["state"] == "pending"
    if early == "n" or readonly:
        return
    with Host(tmp_path, "--replace", keys=[active()]) as host:
        code, screen = host.talk({"send": early}, {"expect": "[y/N]:"}, {"send": ""})
        assert code == 0 and "Nothing changed." in screen, screen
        assert host.calls() == [] and host.now()["keys"][0]["state"] == "active"


def test_no_removes_the_key_and_goes_on_with_a_new_link(tmp_path):
    with Host(tmp_path) as host:
        code, screen = host.talk(
            {"expect": "Waiting for the key."},
            {"set": {"keys": [key()]}},
            {"expect": ASK},
            {"send": "n"},
            {"expect": "&key=SECONDCODE"},
            {"interrupt": True})
        assert code == 130, screen
        assert "Removed: nobody can use that key." in screen and "Here is a new link:" in screen
        assert host.calls("confirm", "reject", "revoke") == [["reject", ID]]


def test_a_yes_in_another_window_that_comes_first_keeps_the_key(tmp_path):
    with Host(tmp_path, keys=[key()], yes_first=True) as host:
        code, screen = host.talk({"expect": ASK}, {"send": "n"})
        assert code == 0, screen
        assert "Another window already answered. Done." in screen and "Removed" not in screen
        assert host.now()["keys"][0]["state"] == "active" and host.calls("revoke") == []


def test_an_older_image_still_removes_the_key(tmp_path):
    with Host(tmp_path, keys=[key()], old_image=True) as host:
        code, screen = host.talk({"expect": ASK}, {"send": "n"}, {"expect": f"&key={CODE}"}, {"interrupt": True})
        assert "Removed: nobody can use that key." in screen, screen
        assert host.calls("reject", "revoke") == [["revoke", "--", ID]]


def test_a_yes_that_was_given_is_said_even_when_the_bank_goes_away(tmp_path):
    with Host(tmp_path, keys=[key()], down_after_yes=True) as host:
        code, screen = host.talk({"expect": ASK}, {"send": "y"})
        assert code == 0 and "Done." in screen, screen
        assert host.now()["keys"][0]["state"] == "active"

@pytest.mark.parametrize("stop", ["interrupt", "end"])
def test_stopping_at_the_question_decides_nothing_and_the_next_run_asks_again(tmp_path, stop):
    with Host(tmp_path, keys=[key(created_at=time.time() - 8.2 * 86400)]) as host:
        code, screen = host.talk({"expect": ASK}, {stop: True})
        assert code == (130 if stop == "interrupt" else 4), screen
        assert "still waits" in screen and SETUP in screen
        # The key was found waiting: no link, and when it was made.
        assert "/ui/#/" not in screen and "8 days ago" in screen
        assert host.calls() == [] and host.now()["keys"][0]["state"] == "pending"
        code, screen = host.talk({"expect": ASK}, {"send": "yes"})
        assert code == 0, screen
        assert host.calls() == [["confirm", "--", ID]]


def test_a_restarted_container_keeps_the_link(tmp_path):
    with Host(tmp_path) as host:
        code, screen = host.talk(
            {"expect": "Waiting for the key."},
            {"set": {"down": True}},
            {"expect": "The daemon does not answer. Waiting for it."},
            {"set": {"down": False}},
            {"expect": "It is back."},
            {"set": {"keys": [key()]}},
            {"expect": ASK},
            {"send": "y"})
        assert code == 0, screen
        assert len(host.calls("enrol-code")) == 1


def test_another_window_that_was_faster_is_believed(tmp_path):
    with Host(tmp_path, keys=[key()]) as host:
        # Yes there, then n here: the working key must survive.
        code, screen = host.talk({"expect": ASK}, {"set": {"keys": [active()]}}, {"send": "n"})
        assert code == 0, screen
        assert "Another window already answered. Done." in screen
        assert host.calls("revoke") == [] and host.now()["keys"][0]["state"] == "active"
        # Removed there, then y here: nothing to accept, so a new link.
        host.talk({"set": {"keys": [key()]}}, {"expect": ASK}, {"set": {"keys": [key(state="revoked")]}},
                  {"send": "y"}, {"expect": "this key was removed"}, {"expect": f"&key={CODE}"}, {"interrupt": True})
        assert host.calls("confirm") == []


def test_a_burnt_code_offers_a_new_link_and_a_newer_link_ends_this_one(tmp_path):
    import hashlib
    first = hashlib.sha256(CODE.encode()).hexdigest()[:16]
    with Host(tmp_path) as host:
        code, screen = host.talk(
            {"expect": "Waiting for the key."},
            # Enter before the link is over changes nothing.
            {"send": ""},
            {"set": {"codes": [{"id": first, "failed_attempts": 5}]}},
            {"expect": "typed wrong 5 times"},
            {"send": ""},
            {"expect": "&key=SECONDCODE"},
            {"expect": "Waiting for the key.", "times": 2},
            {"set": {"codes": [{"id": "0" * 16, "failed_attempts": 0}]}})
        assert code == 4, screen
        assert "Another window printed a newer link." in screen
        assert len(host.calls("enrol-code")) == 2


def test_a_working_key_is_left_alone_and_replaced_only_on_request(tmp_path):
    with Host(tmp_path, keys=[active()]) as host:
        code, screen = host.talk()
        assert code == 0, screen
        assert 'Your key "Chrome on Windows" works (last used 2 hours ago). Nothing changed.' in screen
        assert f"{SETUP} --replace" in screen and "[y" not in screen
        host.arguments = ("--replace",)
        code, screen = host.talk({"expect": "signed out within seconds. [y/N]:"}, {"send": ""})
        assert code == 0 and "Nothing changed." in screen, screen
        assert host.calls() == []
        code, screen = host.talk({"expect": "[y/N]:"}, {"send": "y"}, {"expect": f"&key={CODE}"},
                                 {"set": {"keys": [key()]}}, {"expect": ASK}, {"send": "y"})
        assert code == 0, screen
        assert [c[0] for c in host.calls("revoke", "enrol-code", "confirm")] == ["revoke", "enrol-code", "confirm"]


def test_with_several_keys_a_number_removes_one_and_all_starts_again(tmp_path):
    phone = active(prefix="phoneKey_qua", label="Phone")
    with Host(tmp_path, "--replace", keys=[active(), phone]) as host:
        code, screen = host.talk({"expect": "Enter changes nothing:"}, {"send": "3"})
        assert code == 0 and "Nothing changed." in screen and host.calls() == [], screen
        code, screen = host.talk({"expect": "Enter changes nothing:"}, {"send": "2"})
        assert code == 0 and 'Removed "Phone".' in screen and "/ui/#/" not in screen, screen
        assert host.calls() == [["revoke", "--", "phoneKey_qua"]]
        code, screen = host.talk({"set": {"keys": [active(), phone]}}, {"expect": "Enter changes nothing:"},
                                 {"send": "all"}, {"expect": f"&key={CODE}"}, {"interrupt": True})
        assert ["reset", "--yes"] in host.calls()


def test_without_a_bearer_the_link_still_carries_the_key_code(tmp_path):
    with Host(tmp_path, token=False, no_token=True) as host:
        host.env["SSH_CONNECTION"] = "10.0.0.5 50000 10.0.0.9 22"
        code, screen = host.talk({"expect": "Waiting for the key."}, {"interrupt": True})
        assert code == 130, screen
        assert f"{host.origin}/ui/#/signin?to=settings&key={CODE}" in screen
        port = host.origin.rsplit(":", 1)[1]
        assert f"ssh -L {port}:localhost:{port} owner@10.0.0.9" in screen


def test_the_containers_own_bearer_signs_in_when_the_host_has_none(tmp_path):
    with Host(tmp_path, token=False) as host:
        _, screen = host.talk({"expect": "Waiting for the key."}, {"interrupt": True})
        assert f"code={SIGNIN}&to=settings" in screen and host.calls("console")


NOT_OWNER = {"error": "principal_not_allowed", "reason": "not_owner"}


def test_a_token_that_is_not_the_owners_makes_no_link(tmp_path):
    """The board admits this client, so it reads the keys; but a key made after
    its sign-in would not sign the owner in."""
    with Host(tmp_path) as host:
        host.daemon.routes["/api/console/passkey-bind"] = json_body(NOT_OWNER, 403)
        host.daemon.routes["/api/console/link"] = json_body({"code": "XXXX-XXXX-XXXX", "url": ""})
        _, screen = host.talk({"expect": "Waiting for the key."}, {"interrupt": True})
        assert f"code={SIGNIN}&to=settings" in screen and "XXXX" not in screen, screen
        assert host.calls("console")
        # The owner's own token, with no key made yet to put a challenge to.
        host.daemon.routes["/api/console/passkey-bind"] = json_body({"error": "maintainer_not_enrolled"}, 409)
        _, screen = host.talk({"expect": "Waiting for the key."}, {"interrupt": True})
        assert "code=XXXX-XXXX-XXXX&to=settings" in screen, screen


def test_without_any_token_of_the_owners_the_link_says_who_must_sign_in(tmp_path):
    with Host(tmp_path, container_owner=False) as host:
        host.daemon.routes["/api/console/passkey-bind"] = json_body(NOT_OWNER, 403)
        _, screen = host.talk({"expect": "Waiting for the key."}, {"interrupt": True})
        assert f"/ui/#/signin?to=settings&key={CODE}" in screen, screen
        assert "sign in as the owner of this bank" in screen and not host.calls("console")


@pytest.mark.skipif(os.name == "nt", reason="a console tells the end of input only to somebody who reads")
def test_the_end_of_input_while_waiting_ends_the_command(tmp_path):
    with Host(tmp_path) as host:
        code, screen = host.talk({"expect": "Waiting for the key."}, {"end": True})
        assert code == 4 and "Stopped. Run" in screen, screen
        assert host.calls("confirm", "reject", "revoke") == []


def test_a_daemon_that_never_read_the_address_is_restarted_first(tmp_path):
    """The address is written, but the daemon was started before that: its page
    would only name this command again."""
    health = {"status": "ok", "auth": True, "coordination": {"enabled": True},
              "console_signin": {"link": True, "passkey": False}}
    with Host(tmp_path, token=False) as host:
        host.daemon.routes["/health"] = json_body(health)
        code, screen = host.talk({"expect": "Make these changes? [y/N]:"}, {"send": ""})
        assert code == 2 and "restart  the daemon container" in screen, screen
        assert host.calls("enrol-code") == []
        # With the board off no restart helps, so none is offered.
        host.daemon.routes["/health"] = json_body({**health, "coordination": {"enabled": False}})
        _, screen = host.talk({"expect": "Waiting for the key."}, {"interrupt": True})
        assert "restart" not in screen, screen


def test_a_daemon_under_another_name_is_found_and_two_are_never_guessed(tmp_path):
    with Host(tmp_path, containers={"second-daemon": True, "old-daemon": False}, keys=[active()]) as host:
        code, screen = host.talk()
        assert code == 0 and "works" in screen, screen
    with Host(tmp_path, containers={"second-daemon": True, "third-daemon": True}, keys=[active()]) as host:
        code, screen = host.talk()
        assert code == 4, screen
        for name in ("second-daemon", "third-daemon"):
            assert f"{SETUP} --container {name}" in screen
    with Host(tmp_path, containers={"pseudolife-mcp-daemon": False}) as host:
        code, screen = host.talk()
        assert code == 4 and "docker start pseudolife-mcp-daemon" in screen, screen


def test_a_refused_code_shows_the_reason(tmp_path):
    with Host(tmp_path, refuse=True) as host:
        code, screen = host.talk()
        assert code == 4, screen
        assert "fixture-refusal" in screen and "no code could be made" in screen
