"""Daemons start ready: ``Daemon.start`` waits for /health ``ready: true``
(rust/harness_support/readiness.py), which both daemons report only once
initialized with their stored-principal view loaded. Before that view's
first read, a bearer no environment token matches is answered 503
principals_unavailable instead of 401, which scenarios once had to wait for
one by one (PRs #826, #827)."""
import json
import os
import socket
import sys
import urllib.request

import pytest

import daemons
import run
from principal_fixtures import env_auth, environment_principal
from rust.harness_support.test_readiness import (  # noqa: F401
    test_cold_import_blocker_rejects_product_and_evicts_cached_fixture,
    test_cold_import_restores_namespace_binding,
    test_harness_imports_without_product_package,
    test_read_health_bypasses_proxies_and_preserves_http_errors,
    test_ready_requires_success_and_true,
    test_stage_completion_is_distinct_from_readiness,
    test_timeout_diagnostics_distinguish_unanswered_malformed_and_pending,
    test_transport_failure_propagates_to_the_harness,
)

# Collected by the existing security-admission step, without a workflow change.
from test_principal_fixtures import (  # noqa: F401
    blocked,
    test_environment_vectors_and_wrong_parser_control,
    test_fixture_guards_precede_connections_and_writes,
    test_readiness_classification_imports_without_package,
    test_runner_guard_keeps_slice_restriction_without_package,
    test_seed_paths_without_package_or_connections,
    test_principal_seed_refuses_bench_before_writing,
    test_static_contract_is_package_independent_and_detects_wrong_headers,
)

# The principal-store golden harness's own controls (principals.py), likewise.
from test_principals_harness import (  # noqa: F401
    test_harness_imports_without_the_product_package,
    test_fixture_ddl_is_the_daemons_own_statements,
    test_schema_statement_refuses_a_missing_repeated_or_open_statement,
    test_schema_statement_stops_at_the_first_end,
    test_operator_routes_are_the_daemons_declaration,
    test_operator_routes_refuse_a_changed_declaration,
    test_operator_routes_accept_a_new_route_in_both_daemon_lists_even_wrapped,
    test_operator_routes_accept_a_wrapped_auth_policy,
    test_operator_routes_name_a_changed_auth_policy_shape_as_such,
    test_operator_routes_refuse_a_policy_that_names_other_routes,
    test_pairing_alphabet_is_the_daemons_and_refuses_a_changed_declaration,
    test_golden_inspections_ask_exactly_the_current_operator_requests,
    test_golden_steps_are_the_scenario_steps_in_order,
    test_step_comparison_reports_label_output_state_and_length,
    test_the_race_must_prove_two_queued_callers_and_one_winner,
    test_a_golden_record_past_the_last_step_is_a_difference,
    test_invite_fixture_inserts_a_new_name_with_ownership_only_when_set,
    test_invite_fixture_reissues_a_pending_or_replaced_name,
    test_invite_fixture_refuses_states_the_scenario_never_reaches,
    test_record_candidate_dry_run_exits_1_and_write_keeps_unchanged_records,
    test_record_candidate_writes_the_committed_golden_back_unchanged_but_for_the_change,
    test_record_candidate_refuses_a_failed_check_host_path_or_unwritable_record,
    test_committed_golden_holds_its_records_and_at_most_provenance,
    test_retired_and_inconsistent_modes_are_refused,
    test_record_candidate_refuses_a_selected_mutant,
)


def test_fixture_controls_are_imported_for_parity():
    import test_principal_fixtures
    import test_principals_harness
    from rust.harness_support import test_readiness

    for source in (test_readiness, test_principal_fixtures, test_principals_harness):
        missing = sorted(name for name, test in vars(source).items()
                         if name.startswith("test_") and globals().get(name) is not test)
        assert not missing, f"import {source.__name__} tests in the principal parity module: {', '.join(missing)}"


def store_bearers(scn) -> list[str]:
    """Cases whose bearer the environment does not match, so Python and
    Rust consult the stored-principal view (principals.py)."""
    mapped, singular = env_auth(scn.env)
    if not mapped and singular is None:
        return []
    names = []
    for c in scn.cases():
        for key, value in c["headers"]:
            if key.lower() != "authorization":
                continue
            text = value.decode("latin-1") if isinstance(value, bytes) else value
            scheme, _, presented = text.partition(" ")
            if scheme.lower() == "bearer" and presented.strip(" \t") \
                    and environment_principal(text, mapped, singular) is None:
                names.append(c["name"])
    return names


def test_scenarios_reaching_the_store_start_ready():
    # An unreachable bank's view never loads, so principals_unavailable is
    # its recorded answer. Blind spot: only cases() is read, so a timeline
    # scenario's own requests are not.
    reaching = {}
    for name, cls in run.SCENARIOS.items():
        scn = cls()
        if scn.unreachable_database:
            continue
        found = store_bearers(scn)
        if found:
            reaching[name] = found
            assert scn.start_stages is None or "principals" in scn.start_stages, (
                f"{name}: {found} reach the stored principals before they load")
    # Every scenario that did is gone, so the finder is shown to find one: the
    # near miss that flaked on hosted runners (run 38855230133).
    assert not reaching
    probe = run.Scenario()
    probe.env = {"PSEUDOLIFE_MCP_TOKENS": "caf\u00e9:alice"}
    probe.cases = lambda: [run.case("matched", "GET", "/", [("Authorization", b"Bearer caf\xc3\xa9")]),
                           run.case("unmatched", "GET", "/", [("Authorization", b"Bearer \xff\xfe")])]
    assert store_bearers(probe) == ["unmatched"]


def test_only_never_ready_scenarios_wait_for_less_than_ready():
    # Opting out is for daemons that cannot become ready by design, and
    # each still waits for every stage it can finish, so /health `pending`
    # never depends on how fast the runner is.
    for name, cls in run.SCENARIOS.items():
        scn = cls()
        if scn.start_stages is None:
            continue
        assert scn.unreachable_database or scn.hold_lease or not scn.snapshot_settle, name
        reachable = () if scn.unreachable_database else ("principals",)
        assert scn.start_stages == reachable, name


@pytest.mark.parametrize("settle", [False, True])
def test_settle_before_cases_runs_only_the_declared_settle(monkeypatch, settle):
    waits = []
    monkeypatch.setattr(run, "wait_settled", lambda ports, **kw: waits.append((ports, kw)))
    scn = run.Scenario()
    scn.env = {"PSEUDOLIFE_MCP_TOKEN": "tok"}
    scn.settle = settle
    run.settle_before_cases(scn, [5555])
    assert waits == ([([5555], {"token": "tok", "check_db": True})] if settle else [])


# ---- Daemon.start against a stand-in daemon ---------------------------------

# Answers /health like a daemon that starts in stages: the first half of the
# `early` answers are a 503 with both stages pending, the rest `ready: false`
# with only init pending, then `ready: true`; every answer is logged to a
# file, so the test sees how many came before start returned.
STAND_IN = """
import json, os, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
early, log = int(sys.argv[1]), sys.argv[2]
seen = [0]
class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self):
        seen[0] += 1
        if seen[0] <= early // 2:
            status, body = 503, {'status': 'degraded', 'ready': False, 'pending': ['init', 'principals']}
        elif seen[0] <= early:
            status, body = 200, {'status': 'ok', 'ready': False, 'pending': ['init']}
        else:
            status, body = 200, {'status': 'ok', 'ready': True, 'pending': []}
        with open(log, 'a') as f:
            f.write(json.dumps(body['ready']) + '\\n')
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers(); self.wfile.write(raw)
ThreadingHTTPServer(('127.0.0.1', int(os.environ['PORT'])), Handler).serve_forever()
"""


def stand_in(tmp_path, early):
    port = daemons.free_port()
    log = tmp_path / "answers.log"
    env = dict(os.environ, PORT=str(port))
    return daemons.Daemon("stand-in", [sys.executable, "-c", STAND_IN, str(early), str(log)],
                          env, tmp_path, port, tmp_path / "stand-in.log"), log


def answers(log):
    return [json.loads(line) for line in log.read_text().splitlines()]


def test_start_waits_through_every_not_ready_answer(tmp_path):
    d, log = stand_in(tmp_path, early=6)
    try:
        d.start(30)
        # Returned on the first ready answer, not on the first 503.
        assert answers(log) == [False] * 6 + [True]
    finally:
        d.stop()


def test_start_with_no_stages_returns_on_the_first_answer(tmp_path):
    d, log = stand_in(tmp_path, early=6)
    try:
        d.start(30, stages=())
        assert answers(log) == [False]
    finally:
        d.stop()


def test_start_for_a_stage_returns_once_it_is_no_longer_pending(tmp_path):
    d, log = stand_in(tmp_path, early=6)
    try:
        d.start(30, stages=("principals",))
        # The 503s list both stages; the ready-false answers only init.
        assert answers(log) == [False] * 4
    finally:
        d.stop()


def test_a_daemon_that_never_becomes_ready_fails_start(tmp_path):
    d, _log = stand_in(tmp_path, early=10**9)
    with pytest.raises(RuntimeError, match=r"did not report ready within 2s.*pending \['init', 'principals'\]"):
        d.start(2)
    assert d.proc is None  # stopped by PID before raising
