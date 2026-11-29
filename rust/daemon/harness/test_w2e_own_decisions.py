"""A scenario's automatic-decision checks read its own decisions only.

On the real bank's copy the meta table already holds the bank's automatic
decisions (2,851 records on the forced run's seed, 2026-11-08). A check that
matched any decision with the right queue and state could then hold, or fail,
on those alone: a false pass or a false difference. Each check now names the
scenario's own pair, entity or rationale, so foreign decisions change nothing.
"""
import json
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
import w2e  # noqa: E402
import w2e_queue_judges  # noqa: E402

KEY = "automatic_review_decision_v1"


def exists_parts(query: str) -> list[str]:
    """Each ``EXISTS (...)`` in ``query`` that reads decisions, as its own
    SELECT: a conjunction is checked part by part, so a scoped part cannot
    hide an unscoped one by keeping the whole false."""
    parts, at = [], 0
    while (start := query.find("EXISTS (", at)) != -1:
        depth, i = 0, start + len("EXISTS ")
        for i in range(i, len(query)):
            depth += {"(": 1, ")": -1}.get(query[i], 0)
            if depth == 0:
                break
        inner = query[start:i + 1]
        if KEY in inner:
            parts.append("SELECT " + inner)
        at = start + 1
    return parts


def decision_checks() -> list[tuple[str, str]]:
    """Every SELECT a w2e scenario runs that reads automatic decisions, each
    EXISTS part on its own too, and the candidate fingerprint check's query."""
    found = set()

    def walk(name, node):
        if isinstance(node, str):
            if KEY in node and node.lstrip().upper().startswith("SELECT"):
                found.add((name, node))
                found.update((name, part) for part in exists_parts(node))
        elif isinstance(node, dict):
            for value in node.values():
                walk(name, value)
        elif isinstance(node, (list, tuple)):
            for value in node:
                walk(name, value)

    for name, scenario in w2e.SCENARIOS.items():
        walk(name, scenario)  # ops, settles, seeds: wherever a check may sit
    walk("candidate-auto-reopen", w2e_queue_judges.candidate_reopen_wait("1" * 64, "a" * 64).as_string())
    # Run-time: the records Python's candidate fingerprint check compares.
    found.add(("fingerprint_diffs",
               f"SELECT count(*) FROM ({w2e_queue_judges.candidate_records_sql()}) own"))
    return sorted(found)


def test_conjunction_parts_are_checked_on_their_own():
    wait = w2e_queue_judges.candidate_reopen_wait("1" * 64, "a" * 64).as_string()
    parts = exists_parts(wait)
    assert len(parts) == 2 and all("value->'pair' IN" in p for p in parts)


def test_the_decision_checks_are_found():
    names = {name for name, _ in decision_checks()}
    assert {"candidate-auto", "candidate-auto-reopen", "junk-auto", "junk-auto-reopen",
            "link-auto", "link-auto-reopen", "fingerprint_diffs"} <= names


# Decisions no scenario made: every queue, state and action, naming pairs,
# entities and rationales that are not the scenarios' own (a real bank's).
FOREIGN = [
    {"queue": queue, "state": state, "action": action, "target": f"{queue}:foreign",
     "pair": ["aaa-foreign", "zzz-foreign"],
     "candidate": {"src": "aaa-foreign", "dst": "zzz-foreign"},
     "proposal": {"id": 990000 + n, "entity_id": 990000 + n, "kind": "junk", "reason": "compound",
                  "rationale": "detector: foreign"}}
    for n, (queue, action) in enumerate((("candidate", "dismiss"), ("junk", "keep"),
                                          ("junk", "delete"), ("link", "reject"),
                                          ("merge", "reject")))
    for state in ("active", "reopened")
]


@pytest.fixture
def bank():
    import pgdisposable
    if not pgdisposable.LOGIN_FILE.exists():
        import database_gate
        database_gate.unavailable("no disposable-bank login here",
                                  "create it once on the daemon host with `pseudolife-mcp test-login "
                                  "create`, or point PSEUDOLIFE_TEST_PG_LOGIN_FILE at it")
    import psycopg
    from rust.harness_support.import_blocker import cold_harness_imports
    pg = pgdisposable.Slice("w2e")
    name = pg.name("pl_cf_w2e_own_decisions")
    dsn = pg.create(name)
    try:
        with psycopg.connect(dsn, autocommit=True) as conn:
            with cold_harness_imports():
                from rust.harness_support.schema import ensure_schema

                ensure_schema(conn)
            yield conn
    finally:
        pg.drop(name)


def test_foreign_decisions_change_no_scenario_check(bank):
    checks = decision_checks()

    def answers():
        return [bank.execute(query).fetchone()[0] for _, query in checks]

    before = answers()
    for n, record in enumerate(FOREIGN):
        bank.execute("INSERT INTO meta (key, value) VALUES (%s, %s::jsonb)",
                     (f"automatic_review_decision_v1:foreign-{n}", json.dumps(record)))
    after = answers()
    moved = [name for (name, _), b, a in zip(checks, before, after) if b != a]
    assert moved == [], f"checks that read decisions they did not make: {sorted(set(moved))}"


class _BeforeTemplate(Exception):
    """Raised by a stand-in prepare_template: the live run got past its refusals."""


@pytest.mark.parametrize("documents", [True, False])
def test_a_live_documents_scenario_is_refused_before_any_bank_work(monkeypatch, documents):
    # Documents scenarios compared with, and recorded from, the frozen Python
    # daemon's parser, which left with the Python oracle; a live run of one
    # is refused before a template or daemon is made. Any other scenario
    # (the near miss) still reaches its template.
    import w2e_documents

    def template(*args, **kwargs):
        raise _BeforeTemplate
    monkeypatch.setattr(w2e, "prepare_template", template)
    if documents:
        name = next(iter(w2e_documents.SCENARIOS))
    else:
        name = next(n for n, s in w2e.SCENARIOS.items()
                    if n not in w2e_documents.SCENARIOS and not s.get("clean_stop"))
    expected = SystemExit if documents else _BeforeTemplate
    with pytest.raises(expected) as raised:
        w2e._run_live(name, {}, "t", Path("rust-bin"), Path("root"), False, {}, None, [], {})
    if documents:
        assert "retired with the Python oracle" in str(raised.value)


class _FirstScenario(Exception):
    """Raised by a stand-in run_scenario: main() reached its first scenario."""


@pytest.mark.parametrize("mode", ["live", "calibrate", "mutants", "golden"])
def test_a_full_live_run_skips_the_documents_scenarios_and_an_explicit_one_is_refused(
        monkeypatch, tmp_path, mode):
    # A full live run (no --only) must not stop at the first documents
    # scenario after running the ones before it: it plans without them. An
    # explicit --only of one is refused before any scenario runs. Golden
    # replay (the near miss) still plans them.
    import w2e_documents

    documents = sorted(w2e_documents.SCENARIOS)
    started = []

    def run_scenario(name, *args, **kwargs):
        started.append(name)
        if mode == "mutants":
            return {"steps": []}
        raise _FirstScenario
    monkeypatch.setattr(w2e, "run_scenario", run_scenario)
    monkeypatch.setattr(w2e, "run_root", lambda *a, **k: tmp_path)
    monkeypatch.setattr(w2e, "_DATABASE_TURN_MARKER", tmp_path / "no-turn")
    out = tmp_path / "receipt.json"
    argv = ["w2e.py", mode, "--rust-bin", "rust-bin", "--out", str(out)]
    if mode == "mutants":
        # Mutants mode writes no receipt: it runs every planned scenario
        # against each mutant, so one mutant shows the whole plan.
        monkeypatch.setattr(sys, "argv", argv + ["--mutants", w2e.MUTANTS[0]])
        w2e.main()
        assert started and not set(started) & set(documents)
    else:
        monkeypatch.setattr(sys, "argv", argv)
        with pytest.raises(_FirstScenario):
            w2e.main()
        planned = json.loads(out.read_text(encoding="utf-8"))["planned_scenarios"]
        assert planned and (set(documents) <= set(planned)) == (mode == "golden")

    started.clear()
    monkeypatch.setattr(sys, "argv", ["w2e.py", mode, "--rust-bin", "rust-bin", "--only", documents[0]])
    expected = _FirstScenario if mode == "golden" else SystemExit
    with pytest.raises(expected) as raised:
        w2e.main()
    if mode != "golden":
        assert "retired with the Python oracle" in str(raised.value)
        assert started == []
