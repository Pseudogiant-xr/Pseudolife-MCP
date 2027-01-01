"""Background lifecycle scenarios for the existing daemon harness.

Each milestone observes the native daemon and dumps the disposable bank.
Close clocks are checked against the daemon's invocation window.
"""
from __future__ import annotations

import copy
import json
import math
import os
import signal
import time

import dbstate
from background_seed import seed_bank
from stub_extractor import StubExtractor


# A model that reads the note and finds nothing to keep. Without one the
# session-end dream would leave the note waiting (#2503).
FINDS_NOTHING = [{"kind": kind, "content": json.dumps({kind: []})} for kind in ("claims", "events", "relations")]


def register(harness):
    class SessionClose(harness.Scenario):
        """What the registered scenarios below share; not one itself."""
        # The digest and the inferred outcomes are off: with a model they
        # would write a closed session's story, which is not checked here.
        config_yaml = ("memory:\n  dream:\n    enabled: false\n    digest_enabled: false\n"
                       "  lessons:\n    infer_outcomes: false\n  retrieval_log:\n    enabled: false\n")
        env = {"PSEUDOLIFE_SESSION_IDLE_SECONDS": "0", "PSEUDOLIFE_SESSION_REAP_SECONDS": "0.2",
               "PSEUDOLIFE_SESSION_RESUME_SECONDS": "3600", "PSEUDOLIFE_MCP_AUTOSAVE_SECONDS": "3600"}
        sweep = False
        restart = False
        expected_triggers = 1
        resume_refusal = False
        auto_title = False
        native_validation = True

        def prepare_home(self, home):
            self.ci_fixture = True  # needs an embedder to become ready, not a real model
            env = super().prepare_home(home)
            self.model = StubExtractor({"replies": FINDS_NOTHING}, self.name).start()
            return {**env, "PSEUDOLIFE_DREAM_BASE_URL": self.model.base_url, "PSEUDOLIFE_DREAM_MODEL": "stub-model"}

        def cleanup_home(self, home):
            self.model.close()
            super().cleanup_home(home)

        def prepare_template(self, dsn):
            seed_bank(dsn, "sessions", auto_title=self.auto_title)
            self.before = self.snapshot_db(dsn)

        def snapshot_db(self, dsn):
            return dbstate.dump(dsn)

        def timeline(self, procs, holders):
            rows = []
            arms = {}
            self.starts = {side: d.started_at_unix for side, d in procs.items()}
            self.closed_states = {}
            for side, daemon in procs.items():
                dsn = daemon.env["PSEUDOLIFE_MCP_DATABASE_URL"]
                deadline = time.monotonic() + 120
                settle, waiting = StableFor(REFRESH_SETTLE_S), "the session milestone"
                while True:
                    waiting = "the session milestone"  # what this pass still lacks
                    # A reaper tick writes each part in a commit of its own
                    # and logs after the last, so only a bank read after that
                    # line holds them all. One tick closes the sessions, the
                    # next sweeps the empty one. A refused resume setting
                    # logs an error instead: the second failing tick shows
                    # that the first one's closes survive.
                    log = daemon.log.read_text(errors="replace")
                    written = log.count("session reaper error:") >= 2 if self.resume_refusal \
                        else log.count("idle sessions closed or swept") >= 1 + self.sweep
                    state = dbstate.dump(dsn)
                    table = state["rows"]["public.episodes"]
                    episodes = [dict(zip(table["columns"], row)) for row in table["rows"]]
                    empty = [ep for ep in episodes if ep["session_key"] == "empty"]
                    work = [ep for ep in episodes if ep["session_key"] == "work"]
                    reached = written and bool(work and all(ep["ended_at"] is not None for ep in work))
                    reached &= not empty if self.sweep else bool(empty and empty[0]["ended_at"] is not None)
                    # Read again: a second dream while the bank was read counts.
                    triggers = daemon.log.read_text(errors="replace").count("session-end dream trigger:")
                    reached &= triggers == self.expected_triggers
                    if self.expected_triggers:
                        # The fired dream has acknowledged what it pulled.
                        entries = state["rows"].get("public.entries", {"columns": [], "rows": []})
                        col = entries["columns"].index("dream_state") \
                            if "dream_state" in entries["columns"] else None
                        reached &= col is None or all(row[col] != "pending"
                                                      for row in entries["rows"])
                        # ...and, on a bank with live edges, refreshed it and
                        # finished writing (REFRESH_SETTLE_S).
                        if reached:
                            why = refresh_wait(state, daemon.started_at_unix, live_edges(dsn),
                                               settle, time.monotonic())
                            if why:
                                reached, waiting = False, why
                    if reached: break
                    if time.monotonic() > deadline:
                        raise RuntimeError(f"{side} did not reach {self.name} milestone (waiting for "
                                           f"{waiting}); log {daemon.log}")
                    time.sleep(0.1)
                captured = time.time()
                self.validate_expected(state)
                self.closed_states[side] = state
                normalized = normalize_closes(state, self.before, daemon.started_at_unix, captured)
                validate_session_writes(normalized, self.before, self.sweep, self.auto_title,
                                        self.expected_triggers, raw=state)
                scrubbed = keyed_meta(normalize_refresh_clocks(
                    harness.scrub_declared_rows(normalized, self.before)["state"],
                    self.before, [(daemon.started_at_unix, captured)]))
                arms[side] = {"status": 200, "headers": {}, "json": {"db": scrubbed, "events": {"session_end_dream_triggers": triggers}}}
            c = harness.case("bank after idle close" if not self.sweep else "bank after empty sweep", "OBSERVE", "/background/session-state")
            c["_answers"] = (None, arms["rust"])
            rows.append(c)
            if self.restart:
                for daemon in procs.values():
                    graceful_stop(daemon)
                    daemon.start(240)
                harness.wait_settled([d.port for d in procs.values()])
                arms = {}
                for side, daemon in procs.items():
                    state = self.snapshot_db(daemon.env["PSEUDOLIFE_MCP_DATABASE_URL"])
                    self.validate_expected(state)
                    # Restart must preserve the original close times exactly.
                    validate_restart_clocks(state, self.closed_states[side])
                    now = time.time()
                    normalized = normalize_closes(state, self.before, self.starts[side], now)
                    validate_session_writes(normalized, self.before, self.sweep, self.auto_title,
                                            self.expected_triggers, boots=2, raw=state)
                    triggers = daemon.log.read_text(errors="replace").count("session-end dream trigger:")
                    if triggers:
                        raise RuntimeError("restart triggered a second session-end dream")
                    db = keyed_meta(normalize_refresh_clocks(
                        harness.scrub_declared_rows(normalized, self.before)["state"],
                        self.before, [(self.starts[side], now)]))
                    arms[side] = {"status": 200, "headers": {}, "json": {"db": db, "events": {"session_end_dream_triggers": triggers}}}
                c = harness.case("bank after owned clean stop and restart", "OBSERVE", "/background/session-state")
                c["_answers"] = (None, arms["rust"])
                rows.append(c)
            return rows

        def normalize_db(self, state, before, side):
            state = dbstate.normalize(normalize_closes(state, before, self.starts[side], time.time()),
                                      harness.DB_NONDETERMINISTIC, before)
            return normalize_refresh_clocks(state, before, self.clock_window(side))

        def validate_snapshot(self, state, before):
            now = time.time()
            normalized = normalize_closes(state, before, self.starts["rust"], now)
            self.validate_expected(state)
            validate_session_writes(normalized, before, self.sweep, self.auto_title,
                                    self.expected_triggers, boots=1 + self.restart, raw=state)

        def validate_expected(self, state):
            table = state["rows"]["public.episodes"]
            episodes = [dict(zip(table["columns"], row)) for row in table["rows"]]
            if not any(ep["session_key"] == "history" for ep in episodes):
                raise RuntimeError("reaper deleted previously nonempty history")
            if self.auto_title:
                # Children inherit the session key and may sort before the
                # root, but only the root receives an automatic title.
                work = next(ep for ep in episodes
                            if ep["session_key"] == "work" and ep["parent_id"] is None)
                if not work["title"].startswith("fixture - "):
                    raise RuntimeError("reaper did not persist a content-derived root title")
                table = state["rows"]["public.entries"]
                entries = [dict(zip(table["columns"], row)) for row in table["rows"]]
                stamps = [e["episode_title"] for e in entries if e["episode_id"] == work["id"]]
                if not stamps or any(title != work["title"] for title in stamps):
                    raise RuntimeError("reaper did not persist the root entry title stamps")
                if next(ep for ep in episodes if ep["title"] == "child")["parent_id"] != work["id"]:
                    raise RuntimeError("reaper changed child attribution")
            meta = {row[0]: row[1] for row in state["rows"]["public.meta"]["rows"]}
            if self.sweep:
                # The new tombstone must be this scenario's own empty session's.
                old = (prior_close_maps(state, self.before)["episode_tombstones"]
                       if hasattr(self, "before") else {})
                tombs = meta.get("episode_tombstones") or {}
                if not any(isinstance(tombs[k], dict) and tombs[k].get("session_key") == "empty"
                           for k in set(tombs) - set(old)):
                    raise RuntimeError("empty sweep did not persist a tombstone")

    class ResumeRefusal(SessionClose):
        name = "session-resume-refusal"
        env = dict(SessionClose.env, PSEUDOLIFE_SESSION_RESUME_SECONDS="bad")
        expected_triggers = 0
        resume_refusal = True
        auto_title = True

    class SessionRestart(SessionClose):
        name = "session-restart"
        restart = True
        auto_title = True

    class TombstoneRestart(SessionClose):
        name = "session-tombstone-restart"
        env = dict(SessionClose.env, PSEUDOLIFE_SESSION_RESUME_SECONDS="0")
        sweep = True
        restart = True

    return {s.name: s for s in (SessionRestart, TombstoneRestart, ResumeRefusal)}


def session_rows(snapshot, table):
    data = snapshot["rows"]["public." + table]
    return [dict(zip(data["columns"], row)) for row in data["rows"]]


# What a session's close, sweep and dream write. The rest of the bank is not
# this scenario's: a daemon that starts records other things there too, and
# which ones changes with the releases.
SESSION_TABLES = ("client_sessions", "episodes", "entries", "meta")
SESSION_META = ("cortex_dream_cursor", "deferred_empty_roots", "episode_tombstones", "session_digest_cursor",
                "writer_lease_epoch")


def session_part(rows):
    """``SESSION_TABLES`` of a dump's rows, meta cut down to ``SESSION_META``."""
    part = {name: copy.deepcopy(rows[name]) for name in (f"public.{table}" for table in SESSION_TABLES)}
    meta = part["public.meta"]
    meta["rows"] = [row for row in meta["rows"] if row[0] in SESSION_META]
    return part


def validate_session_writes(state, before, sweep, auto_title, expected_triggers, *,
                            boots=1, raw=None):
    """Compare every session, episode and entry, and the meta keys of
    ``SESSION_META``, with the fixture as its close must leave it."""
    expected, observed = session_part(before["rows"]), session_part(state["rows"])
    clients = session_rows(before, "client_sessions")
    roots = {row["session_key"]: row["episode_ids"][0] for row in clients
             if row["session_key"] in {"empty", "work"}}
    empty, work = roots["empty"], roots["work"]
    order = [[root for root in group if root in roots.values()] for group in state["root_close_order"]]
    if [group for group in order if group] not in ([[empty], [work]], [[empty, work]]):
        raise RuntimeError("the empty root must close before the work root")
    if raw is not None:
        clocks = {row["session_key"]: row["ended_at"] for row in session_rows(raw, "client_sessions")}
        if clocks["work"] - clocks["empty"] >= 0.2:
            raise RuntimeError("the two fixture roots closed in different reaper ticks")

    for row in clients:
        if row["session_key"] in roots:
            row.update(ended_at=f"<close:{roots[row['session_key']]}>", end_reason="idle")
    episodes = session_rows(before, "episodes")
    root = next(row for row in episodes if row["id"] == work)
    # The pinned entry has one source and one snippet. Chrono formats the
    # fixture start minute in the daemon's local zone, which we inherit.
    if auto_title:
        stamp = time.strftime("%Y-%m-%d %H:%M", time.localtime(root["started_at"]))
        root["title"] = f"fixture - {stamp}: The background lifecycle fixture retains a nested session…"
    for row in episodes:
        if row["id"] in (empty, work) or row["parent_id"] == work:
            row["ended_at"] = f"<close:{row['id']}>"
    entries = session_rows(before, "entries")
    fixture_timestamps = []
    for row in entries:
        if row["episode_id"] == work:
            row["episode_title"] = root["title"]
            if expected_triggers:
                row["dream_state"] = "acknowledged"
                fixture_timestamps.append(row["ts"])

    meta = dict(expected["public.meta"]["rows"])
    prior = dict(dbstate.prior_rows(before, "public.meta"))
    current = dict(observed["public.meta"]["rows"])
    meta["writer_lease_epoch"] += boots
    prior_cursor = prior["cortex_dream_cursor"]
    minimum = max([prior_cursor, *fixture_timestamps])
    cursor = current.get("cortex_dream_cursor")
    if type(cursor) not in (int, float) or cursor != minimum:
        raise RuntimeError("session-end dream left the wrong durable cursor")
    if "cortex_dream_cursor" in meta or cursor != prior_cursor:
        meta["cortex_dream_cursor"] = minimum
    deferred = dict(prior.get("deferred_empty_roots") or {})
    tombs = dict(prior.get("episode_tombstones") or {})
    close = f"<close:{empty}>"
    if sweep:
        episodes = [row for row in episodes if row["id"] != empty]
        tombs[empty] = {"session_key": "empty", "ended_at": close, "title": "empty fixture"}
    else:
        deferred[empty] = close
    if sweep:
        meta["episode_tombstones"] = tombs
    meta["deferred_empty_roots"] = deferred

    for name, rows in (("client_sessions", clients), ("episodes", episodes), ("entries", entries)):
        table = expected["public." + name]
        table["rows"] = [[row[column] for column in table["columns"]] for row in rows]

    expected["public.meta"]["rows"] = [[key, value] for key, value in sorted(meta.items())]
    if differences := dbstate.diff(expected, observed):
        raise RuntimeError(f"session bank differs from the fixture contract: {differences[:8]}")


def validate_restart_clocks(state, closed):
    for name, key in (("episodes", "id"), ("client_sessions", "session_key")):
        a, b = (snapshot["rows"]["public." + name] for snapshot in (state, closed))
        col = a["columns"].index("ended_at")
        id_col = a["columns"].index(key)
        prior = {row[id_col]: row[col] for row in b["rows"]}
        for row in a["rows"]:
            if row[id_col] in prior and row[col] != prior[row[id_col]]:
                raise RuntimeError("restart rewrote an existing close clock")
    a, b = ({row[0]: row[1] for row in snapshot["rows"]["public.meta"]["rows"]} for snapshot in (state, closed))
    for key in ("deferred_empty_roots", "episode_tombstones"):
        if a.get(key) != b.get(key):
            raise RuntimeError("restart rewrote close metadata")


# A session-end dream refreshes graph insight on each daemon. On a real
# bank's copy, which holds a graph, that rewrites the communities, their
# memberships, the derived entity sources and meta's graph_digest at each
# daemon's own now(): in the partial forced run (870fb28fc) the partition and
# the counts agreed, and only these clocks differed. A synthetic fixture
# holds no graph, so nothing is refreshed there.
REFRESH_CLOCKS = {
    ("communities", "computed_at"): "clock: graph insight refresh",
    ("entity_communities", "computed_at"): "clock: graph insight refresh",
    ("entity_sources", "updated_at"): "clock: derived entity source refresh",
}
REFRESH_META_CLOCKS = {"graph_digest": "computed_at"}


def keyed_meta(state):
    """An observed bank with meta as ``by_key`` ({key: value}) instead of
    rows: a meta difference then prints its row's key
    (.json.db.rows.public.meta.by_key.graph_digest...), never an index whose
    row only its value could identify, and row order no longer matters. Used
    only for the session observations; the final DB comparison keeps rows."""
    meta = state["rows"].get("public.meta")
    if not meta or "rows" not in meta:
        return state
    state = copy.deepcopy(state)
    key, value = meta["columns"].index("key"), meta["columns"].index("value")
    state["rows"]["public.meta"] = {
        "columns": meta["columns"],
        "by_key": {row[key]: row[value] for row in meta["rows"]},
        **{k: v for k, v in meta.items() if k not in ("columns", "rows")},
    }
    return state


def live_edges(dsn):
    """The arm's bank holds a live edge. Both daemons refresh graph insight
    at the end of every completed dream, the empty-backlog path included
    (service_dream.py ~1560 and ~2399, dream/run.rs ~1972 and ~2275), over
    the graph their load_graph reads, and skip it (empty_graph) when that
    graph has no edges."""
    import psycopg
    with psycopg.connect(dsn) as conn:
        return bool(conn.execute("SELECT EXISTS (SELECT 1 FROM edges "
                                 "WHERE superseded_at IS NULL)").fetchone()[0])


# After the digest, both dreams still write: the entity-source backfill and
# the link retype (service_dream.py ~2399, dream/run.rs ~2275), in a
# transaction of their own, and neither daemon logs the dream's end. On a
# bank with a graph the capture therefore also needs the dumped rows to stay
# the same this long. That narrows the race; a completion signal from both
# daemons would close it.
REFRESH_SETTLE_S = 3.0


class StableFor:
    """True once the same dumped rows have been seen for ``seconds``."""

    def __init__(self, seconds):
        self.seconds, self.sig, self.since = seconds, None, None

    def __call__(self, state, now):
        sig = json.dumps(state["rows"], sort_keys=True, default=str)
        if sig != self.sig:
            self.sig, self.since = sig, now
            return False
        return now - self.since >= self.seconds


def graph_refresh_pending(state, start):
    """True while the bank has no graph digest computed at or after this
    daemon's ``start``: its session-end dream's graph refresh is still to
    come. In the partial forced run (870fb28fc) the milestone held once both
    had acknowledged the dream's entries, but Rust had rewritten every base
    community row by then and Python none."""
    digest = {r[0]: r[1] for r in state["rows"]["public.meta"]["rows"]}.get("graph_digest")
    at = digest.get("computed_at") if isinstance(digest, dict) else None
    return not (isinstance(at, (int, float)) and not isinstance(at, bool) and at >= start)


def refresh_wait(state, start, live, settle, now):
    """What a capture still waits for after the session milestone, or None:
    on a bank with live edges (``live``), the graph refresh, then
    REFRESH_SETTLE_S of unchanged rows. A bank without live edges, a
    synthetic fixture included, is never refreshed and never waits."""
    if not live:
        return None
    if graph_refresh_pending(state, start):
        return "its graph insight refresh"
    if not settle(state, now):
        return "its bank to settle after the refresh"
    return None


def normalize_refresh_clocks(state, before, windows):
    """A refresh's clocks as dbstate's tokens: the columns above as
    ``dbstate.normalize`` treats a clock (a new row's), and graph_digest's
    computed_at inside the window. Every other clock, and every other value,
    stays raw."""
    state = dbstate.normalize(state, REFRESH_CLOCKS, before)
    spans = dbstate._clock_windows(windows)
    for row in state["rows"].get("public.meta", {}).get("rows", []):
        field = REFRESH_META_CLOCKS.get(row[0])
        value = row[1].get(field) if field and isinstance(row[1], dict) else None
        if isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value) \
                and any(lo <= value <= hi for lo, hi in spans):
            row[1][field] = f"<{field}>"
    return state


def normalize_closes(state, before, start, end):
    state = copy.deepcopy(state)
    def records(snapshot, table):
        t = snapshot["rows"]["public." + table]
        return [dict(zip(t["columns"], r)) for r in t["rows"]]
    t = before["rows"]["public.episodes"]
    prior = {e["id"]: e["ended_at"] for e in (dict(zip(t["columns"], r)) for r in dbstate.prior_rows(
        before, "public.episodes"))}
    close_times = {}
    meta = {r[0]: r[1] for r in state["rows"]["public.meta"]["rows"]}
    # Close clocks the bank held before this arm ran. On a copy of a real
    # bank they predate both daemons; an entry carrying one (unchanged, or a
    # sweep's tombstone of an old deferred root) is compared exactly, not
    # window-checked. Any other value is this arm's write.
    carried = {id: value for id, value in prior.items() if value is not None}
    maps = prior_close_maps(state, before)
    carried.update(maps["deferred_empty_roots"])
    carried.update((id, item.get("ended_at")) for id, item in maps["episode_tombstones"].items()
                   if isinstance(item, dict))
    for ep in records(state, "episodes"):
        if ep["ended_at"] is not None and prior.get(ep["id"]) is None:
            close_times[ep["id"]] = ep["ended_at"]
    for ep in records(state, "episodes"):
        if ep["id"] in close_times and ep["parent_id"] in close_times:
            if close_times[ep["id"]] != close_times[ep["parent_id"]]:
                raise RuntimeError("cascade-close clocks disagree")
    for key in ("deferred_empty_roots", "episode_tombstones"):
        for id, item in meta.get(key, {}).items():
            value = item if key == "deferred_empty_roots" else item["ended_at"]
            if id in close_times and close_times[id] != value:
                raise RuntimeError("episode and metadata disagree on close time")
            if id in carried and carried[id] == value and id not in close_times:
                continue
            close_times[id] = value
    for value in close_times.values():
        if isinstance(value, bool) or not isinstance(value, float) or not math.isfinite(value) or not start <= value <= end:
            raise RuntimeError("close clock outside the arm's captured window")
    roots = {ep["id"] for ep in records(state, "episodes") if ep["parent_id"] is None}
    roots.update(meta.get("deferred_empty_roots", {}))
    roots.update(meta.get("episode_tombstones", {}))
    # Preserve semantic root-close ordering, including ties, before replacing
    # per-row clocks. Consistent swaps across all associations must still diff.
    groups = {}
    for id in roots & close_times.keys():
        groups.setdefault(close_times[id], []).append(id)
    state["root_close_order"] = [sorted(groups[stamp]) for stamp in sorted(groups)]
    for table in ("episodes", "client_sessions"):
        t = state["rows"]["public." + table]
        idx = t["columns"].index("ended_at")
        for row in t["rows"]:
            if table == "episodes":
                id = row[t["columns"].index("id")]
            else:
                ids = row[t["columns"].index("episode_ids")]
                id = next((i for i in reversed(ids) if i in close_times), None)
            if id in close_times:
                if row[idx] != close_times[id]: raise RuntimeError("client/episode close clocks disagree")
                row[idx] = f"<close:{id}>"
    for key in ("deferred_empty_roots", "episode_tombstones"):
        for id, item in meta.get(key, {}).items():
            if id not in close_times: continue
            if key == "deferred_empty_roots": meta[key][id] = f"<close:{id}>"
            else: item["ended_at"] = f"<close:{id}>"
    return state


def prior_close_maps(state, before):
    """The close metadata maps the bank held before the arm ran."""
    rows = dbstate.prior_rows(before, "public.meta")
    meta = {r[0]: r[1] for r in rows}
    return {key: meta.get(key) if isinstance(meta.get(key), dict) else {}
            for key in ("deferred_empty_roots", "episode_tombstones")}


def graceful_stop(daemon):
    """Signal only the Popen-owned process/group, then observe its exit."""
    if daemon.proc is None or daemon.proc.poll() is not None:
        # Which side, and how it ended: a negative code is the signal (-9 is
        # the OOM killer's SIGKILL), so a crash and a kill read apart.
        kind = getattr(daemon, "kind", "owned")
        code = None if daemon.proc is None else daemon.proc.returncode
        how = "no process" if code is None else f"code {code}"
        if isinstance(code, int) and code < 0:
            try:
                name = signal.Signals(-code).name
            except ValueError:  # Windows defines no SIGKILL; the runner is Linux
                name = {6: "SIGABRT", 9: "SIGKILL", 11: "SIGSEGV", 15: "SIGTERM"}.get(-code)
            if name:
                how += f", {name}"
        raise RuntimeError(f"{kind} daemon already exited ({how}) before clean stop; log {daemon.log}")
    daemon.proc.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGTERM)
    code = daemon.proc.wait(timeout=120)
    if code != 0:
        raise RuntimeError(f"clean stop exited {code}; log {daemon.log}")
    daemon.stop()
