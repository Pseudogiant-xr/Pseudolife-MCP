"""The model-free pruning scenario, added to the existing daemon harness."""
from __future__ import annotations

import copy
import time

import psycopg

import dbstate
from background_seed import seed_bank
from rust.harness_support.bank_fixture import assert_fixture_database


PRUNED_TABLES = ("dream_runs", "dream_run_slots", "retrieval_events", "lesson_search_events")


def register(harness):
    class SweepPruning(harness.Scenario):
        name = "sweep-pruning"
        settle = False
        snapshot_settle = False  # model-free timeline observes pruning directly in storage
        start_stages = ("principals",)  # model-free: the sweep runs whether or not init finishes
        native_validation = True
        golden_replay = True
        golden_db_state = True
        config_yaml = ("memory:\n  dream:\n    enabled: false\n    sweep_interval_seconds: 0.2\n"
                       "    runs_keep: 2\n  compaction:\n    enabled: false\n"
                       "  retrieval_log:\n    enabled: true\n    retention_days: 1\n")
        env = {"PSEUDOLIFE_SESSION_REAP_SECONDS": "3600", "PSEUDOLIFE_MCP_AUTOSAVE_SECONDS": "3600"}

        def prepare_template(self, dsn):
            seed_bank(dsn, "pruning")
            # Measure pruning on a bank that already has its identity. That
            # keeps the sweep's exact post-state independent of startup UUIDs.
            with psycopg.connect(dsn) as conn:
                assert_fixture_database(conn)
                conn.execute(
                    "INSERT INTO public.meta (key, value) "
                    "VALUES ('coordination_bank_id', to_jsonb(%s::text)) "
                    "ON CONFLICT (key) DO NOTHING",
                    ("00000000-0000-4000-8000-000000000001",),
                )
            self.before = self.snapshot_db(dsn)

        def validate_snapshot(self, state, before):
            validate_pruning(state, self.before)

        def timeline(self, procs, holders):
            arms = {}
            for side, daemon in procs.items():
                deadline = time.monotonic() + 120
                while True:
                    state = self.snapshot_db(daemon.env["PSEUDOLIFE_MCP_DATABASE_URL"])
                    runs = state["rows"].get("public.dream_runs", {}).get("rows", [])
                    events = state["rows"].get("public.retrieval_events", {}).get("rows", [])
                    lessons = state["rows"].get("public.lesson_search_events", {}).get("rows", [])
                    run_columns = state["rows"].get("public.dream_runs", {}).get("columns", [])
                    event_columns = state["rows"].get("public.retrieval_events", {}).get("columns", [])
                    lesson_columns = state["rows"].get("public.lesson_search_events", {}).get("columns", [])
                    if len(runs) == 2 and all(r[run_columns.index("status")] != "running" for r in runs):
                        if not any(r[event_columns.index("created_at")] == 100.0 for r in events) and not any(r[lesson_columns.index("created_at")] == 100.0 for r in lessons): break
                    if time.monotonic() > deadline: raise RuntimeError(f"{side} sweep milestone not reached; log {daemon.log}")
                    time.sleep(0.1)
                clean = harness.scrub_declared_rows(state, self.before)["state"]
                self.validate_snapshot(clean, self.before)
                normalized = self.normalize_db(clean, self.before, side)
                arms[side] = {"status": 200, "headers": {}, "json": normalized}
            c = harness.case("bank after dreams-off pruning and journal cascade", "OBSERVE", "/background/sweep-state")
            c["_answers"] = (None, arms["rust"])
            return [c]

        def normalize_db(self, state, before, side):
            # Template relation seeds have fresh wall clocks on each replay;
            # no maintenance operation changes those clocks. All other
            # fields and every affected table/sequence remain exact.
            relation_table = "public.relations"
            columns = state["rows"][relation_table]["columns"]
            clock = columns.index("created_at")
            prior = {row[0]: row for row in dbstate.prior_rows(before, relation_table)}
            for row in state["rows"][relation_table]["rows"]:
                if row[0] in prior and row[clock] != prior[row[0]][clock]:
                    raise RuntimeError("sweep changed a seeded relation clock")
            normalized = dbstate.normalize(state, harness.DB_NONDETERMINISTIC, before)
            # Only relation seeds have deliberately portable clocks, checked
            # against this run's baseline above. Retrieval seeds stay exact.
            normalized = dbstate.normalize(normalized, {
                ("relations", "created_at"): harness.DB_NONDETERMINISTIC[("relations", "created_at")]})
            # Catalog version/owner metadata varies between the bench and
            # hosted disposable PostgreSQL. Prove it stayed byte-equal to
            # this arm's seeded baseline before emitting a portable marker.
            # Sequence state remains exact and is compared across arms.
            for key, value in state["catalog"].items():
                if key != "sequences":
                    if value != before["catalog"][key]:
                        raise RuntimeError(f"sweep changed catalog {key}")
                    normalized["catalog"][key] = "<unchanged seeded catalog>"
            return normalized

    return {SweepPruning.name: SweepPruning}


def validate_pruning(state, before):
    """Expect only the known writer-open and pruning effects on the seeded bank."""
    expected = copy.deepcopy(before)
    rows = expected["rows"]
    for key_value in rows["public.meta"]["rows"]:
        if key_value[0] == "writer_lease_epoch":
            key_value[1] += 1
    cutoff = time.time() - 86400.0
    runs = rows["public.dream_runs"]
    rid, status, started = map(runs["columns"].index, ("id", "status", "started_at"))
    retained = set(sorted(row[rid] for row in runs["rows"])[-2:])
    runs["rows"] = [row for row in runs["rows"] if row[rid] in retained]
    for row in runs["rows"]:
        if row[status] == "running" and row[started] < cutoff:
            row[status] = "failed"
    slots = rows["public.dream_run_slots"]
    parent = slots["columns"].index("run_id")
    slots["rows"] = [row for row in slots["rows"] if row[parent] in retained]
    for name in ("retrieval_events", "lesson_search_events"):
        events = rows["public." + name]
        stamp = events["columns"].index("created_at")
        events["rows"] = [row for row in events["rows"] if row[stamp] >= cutoff]
    if differences := dbstate.diff(expected, state):
        raise RuntimeError(f"pruning bank differs from the fixture contract: {differences[:8]}")
