"""Generate the synthetic bank behind profile_seeded.py. See profile-bank.md.

Everything here is invented. The only figures taken from a real bank are the
rounded row counts already committed in profile-bank.json. One seed and one
reference time always give the same rows. Text shape, connectivity and slot
sharing are choices made here, not measurements of any real bank.
"""
import hashlib
from itertools import accumulate
import json
from pathlib import Path
import random

HERE = Path(__file__).parent
SEED = 1533
DAY = 86400.0

# The first eight are the driver's repeated queries, so each has matching text.
TOPICS = (
    "database migration", "release checks", "session recovery", "test suite",
    "configuration", "memory retrieval", "client startup", "background work",
    "backup rotation", "token renewal", "index rebuild", "queue draining",
    "disk pressure", "error reporting", "schema review", "log shipping",
    "access control", "cache warming", "network timeout", "build caching",
    "document import", "image signing", "clock drift", "load shedding",
    "feature rollout", "capacity planning", "incident review", "alert routing",
    "dependency update", "package signing", "service discovery", "traffic replay",
    "cost tracking", "data export", "report rendering", "form validation",
    "search ranking", "batch scheduling", "key rotation", "health probing")
FIRST = (
    "amber", "ashen", "azure", "basalt", "birch", "brass", "cedar", "chalk", "cobalt", "copper",
    "coral", "cream", "crimson", "ebony", "elm", "fern", "flint", "frost", "garnet", "ginger",
    "granite", "hazel", "indigo", "ivory", "jade", "juniper", "lilac", "linen", "maple", "marble",
    "mint", "ochre", "olive", "onyx", "opal", "pearl", "pine", "quartz", "russet", "saffron")
SECOND = (
    "anchor", "badger", "beacon", "bridge", "canyon", "comet", "condor", "delta", "ember", "falcon",
    "fjord", "gannet", "glacier", "harbor", "heron", "island", "kestrel", "lagoon", "lantern", "lynx",
    "meadow", "meteor", "monsoon", "narwhal", "orchard", "osprey", "otter", "pelican", "prairie", "raven",
    "reef", "sparrow", "summit", "thicket", "tundra", "valley", "walrus", "willow", "yarrow", "zephyr")
KIND = ("service", "worker", "dashboard", "pipeline", "gateway", "registry",
        "runner", "ledger", "monitor", "parser", "agent", "store")
ATTRIBUTES = (
    "owner", "version", "status", "port", "region", "runtime", "schedule", "timeout", "log level",
    "retention", "replicas", "endpoint", "storage", "language", "license", "review date", "maintainer",
    "purpose", "test command", "deploy method", "queue depth", "batch size", "retry limit", "alert channel")
SENTENCES = (
    "The {topic} run on {name} finished in {n} seconds and left no warnings.",
    "We moved {topic} for {name} behind a flag until {other} has the same fix.",
    "{name} failed during {topic} because {other} still held the old settings.",
    "After {n} attempts the {topic} step passed once the limit was raised.",
    "The owner of {name} asked for {topic} to be reviewed before the next release.",
    "Notes on {topic}: check the exit code first, then compare the counts with {other}.",
    "Setting the batch to {n} made {topic} steady, with memory use unchanged.",
    "A second look at {topic} showed that the slow part was waiting, not computing.",
    "{other} reads the output of {name}, so {topic} has to finish before it starts.",
    "The rollback plan for {topic} is to restore the copy made at step {n}.",
    "Nobody had changed {topic} since the last review, and the old notes were wrong.",
    "The team agreed to keep {topic} simple and to measure it again after {n} days.")
SOURCES = ("agent", "assistant", "notes", "tool_result", "project-a", "project-b", "project-c", "status")
RELATIONS = ("uses", "depends-on", "part-of", "runs-on", "related-to")
BOARD = ("coordination_events", "coordination_messages", "coordination_wakes",
         "coordination_leases", "coordination_lease_waiters", "coordination_agents")
# The artifact says only "under 100" for these. A search scans reference chunks
# and dream slots need their runs, so each gets a middle value.
SMALL = {"reference_chunks": 50, "coordination_leases": 50, "dream_runs": 50}


class Vector:
    """An embedding column: the short texts whose real vectors are averaged for this row."""

    def __init__(self, parts):
        self.parts = tuple(parts)


def targets(scale=1.0):
    """The committed rounded counts, for every table given as a number."""
    rows = json.loads((HERE / "profile-bank.json").read_text())["size"]["bank"]["rows"]
    return {table: max(8, round(count * scale)) if scale != 1 else count
            for table, count in rows.items() if type(count) is int and count}


def unseeded():
    """Tables left as the daemon's first start creates them."""
    rows = json.loads((HERE / "profile-bank.json").read_text())["size"]["bank"]["rows"]
    return sorted(set(rows) - set(targets()) - set(SMALL))


def sentence_part(template, topic):
    return template.format(topic=topic, name="the service", other="the gateway", n=5)


def vector_parts():
    """Everything the embedder has to encode, whatever the seed or the scale."""
    return [*(sentence_part(template, topic) for template in SENTENCES for topic in TOPICS), *TOPICS,
            *FIRST, *SECOND, *KIND, *ATTRIBUTES, "public library"]


def norm(name):
    return name.replace(" ", "-")


def new_queries(count, group):
    """Distinct questions no earlier call has embedded. Half name an entity."""
    rng = random.Random(f"{SEED}:{group}")
    # The names of the full bank with the default seed. A quick bank holds only the first few of them,
    # so it lacks most entities its questions name. A quick run measures nothing.
    names = entity_names(random.Random(SEED), 17000)
    found = []
    seen = set()
    while len(found) < count:
        topic = rng.choice(TOPICS)
        text = f"what changed in {topic} at step {rng.randrange(1000)}"
        if len(found) % 2:
            text += f" for the {rng.choice(names)}"
        if text not in seen:
            seen.add(text)
            found.append(text)
    return found


def entity_names(rng, count):
    names = [f"{a} {b} {c}" for a in FIRST for b in SECOND for c in KIND]
    rng.shuffle(names)
    if count > len(names):
        raise ValueError("not enough entity names")
    return names[:count]


class Bank:
    """Tables in insertion order: name, columns and rows as Python values."""

    def __init__(self, seed=SEED, now=0.0, scale=1.0):
        self.rng = random.Random(seed)
        self.now = float(now)
        self.want = {**targets(scale), **SMALL}
        self.tables = {}
        self.names = entity_names(self.rng, self.want["entities"])
        # A few names carry most mentions, facts and edges.
        self.weights = list(accumulate((i + 1) ** -0.7 for i in range(len(self.names))))
        self.graph()
        self.memory()
        self.knowledge()
        self.telemetry()
        self.board()

    def add(self, table, columns, rows):
        rows = list(rows)
        if len(rows) != self.want[table]:
            raise ValueError(f"{table}: generated {len(rows)}, wanted {self.want[table]}")
        self.tables[table] = (columns.split(), rows)

    def ago(self, days):
        """A time at most `days` before the reference time, never in the last hour."""
        return self.now - 3600 - self.rng.random() * (days * DAY - 3600)

    def entity(self):
        return self.rng.choices(range(len(self.names)), cum_weights=self.weights)[0]

    def prose(self, topic, sentences):
        """Sentences on one topic and two entities, and the parts of their vector."""
        name, other = self.names[self.entity()], self.names[self.entity()]
        templates = self.rng.sample(SENTENCES, min(sentences, len(SENTENCES)))
        text = " ".join(template.format(topic=topic, name=name, other=other, n=self.rng.randrange(2, 900))
                        for template in templates)
        return text, [*(sentence_part(template, topic) for template in templates), *name.split()]

    def text(self, topic, sentences):
        return self.prose(topic, sentences)[0]

    def pairs(self, count, pick):
        seen = set()
        while len(seen) < count:
            pair = pick()
            if pair is not None:
                seen.add(pair)
        return sorted(seen)

    def graph(self):
        r, want = self.rng, self.want
        ids = range(1, want["entities"] + 1)
        self.add("entities", "id canonical display etype created_at",
                 ((i, norm(n), n, r.choice(("project", "service", None)), self.ago(180))
                  for i, n in zip(ids, self.names)))
        self.add("entity_aliases", "alias entity_id",
                 ((f"alias-{i}-{norm(self.names[i])}", i + 1)
                  for i in r.sample(range(len(ids)), want["entity_aliases"])))

        def edge():
            a, b = self.entity() + 1, r.choice(ids)
            if a == b:
                return None
            return (a, r.choice(RELATIONS), b) if r.random() < .5 else (b, r.choice(RELATIONS), a)
        edges = self.pairs(want["edges"], edge)
        self.add("edges", "id src_id relation dst_id confidence origin asserted_at tx_time valid_time writer_id",
                 ((i, *e, round(r.uniform(.5, 1), 2), "agent", t, t, t, "synthetic")
                  for i, e in enumerate(edges, 1) for t in (self.ago(180),)))
        self.add("edge_proposals", "id src_id relation dst_id confidence similarity rationale created_at status",
                 ((i, *e, .6, .7, "Synthetic proposal", self.ago(60), r.choice(("pending", "rejected", "rejected")))
                  for i, e in enumerate(self.pairs(want["edge_proposals"], edge), 1)))

        def merge():
            a, b = r.sample(ids, 2)
            return min(a, b), max(a, b)
        self.add("entity_proposals", "id kind entity_id into_id score reason status created_at",
                 ((i, "merge", a, b, .8, "Synthetic proposal", r.choice(("pending",) + ("rejected",) * 9),
                   self.ago(60)) for i, (a, b) in enumerate(self.pairs(want["entity_proposals"], merge), 1)))
        self.add("dismissed_pairs", "a_norm b_norm dismissed_at",
                 ((norm(self.names[a - 1]), norm(self.names[b - 1]), self.ago(60))
                  for a, b in self.pairs(want["dismissed_pairs"], merge)))
        self.add("entity_kinds", "entity_norm kind origin confidence decided_at",
                 ((norm(self.names[i]), "tool", "agent", .8, self.ago(60))
                  for i in r.sample(range(len(ids)), want["entity_kinds"])))
        self.add("communities", "id label size cohesion computed_at",
                 ((i, f"group {i}", 4, .5, self.now - DAY) for i in range(want["communities"])))
        self.add("entity_communities", "entity_id community_id computed_at",
                 ((i, r.randrange(want["communities"]), self.now - DAY)
                  for i in r.sample(ids, want["entity_communities"])))
        self.add("entity_sources", "entity_id source count updated_at",
                 ((*p, r.randrange(1, 9), self.ago(180)) for p in self.pairs(
                     want["entity_sources"], lambda: (r.choice(ids), r.choice(SOURCES)))))

    def memory(self):
        r, want = self.rng, self.want
        # Every session is over, so the reaper has nothing to close.
        self.episodes = [hashlib.md5(f"episode {i}".encode()).hexdigest() for i in range(want["episodes"])]
        rows = []
        for i, key in enumerate(self.episodes):
            start = self.ago(180)
            child = i >= 10 and i % 10 == 0
            rows.append((key, f"Synthetic session {i} on {r.choice(TOPICS)}", start,
                         min(start + r.uniform(600, 7200), self.now - 60), False,
                         f"seeded-{i}", self.episodes[i - 1] if child else None))
        self.add("episodes", "id title started_at ended_at closed_by_new_start session_key parent_id", rows)
        titles = {row[0]: row[1] for row in rows}
        starts = {row[0]: row[2] for row in rows}
        entries = []
        for i in range(1, want["entries"] + 1):
            episode = r.choice(self.episodes)
            topic = r.choice(TOPICS)
            text, parts = self.prose(topic, r.randrange(1, 13))
            text += f" Record {i}."
            old = r.random() < .2
            digest = not old and i % 20 == 0
            if digest:
                text = f"Session digest: {titles[episode]}\n{text}"
            entries.append((i, "flat", text, Vector(parts), round(r.uniform(.05, .6), 3), starts[episode] + 60,
                            r.randrange(6), "digest" if digest else r.choice(SOURCES),
                            self.ago(30) if old else None, "Synthetic replacement." if old else None,
                            episode, titles[episode], [topic.split()[0]], [], "acknowledged"))
        # Nothing is pending, so a session dream would have no seeded work.
        self.add("entries", "id band text embedding surprise ts access_count source superseded_at "
                 "superseded_by_text episode_id episode_title tags slots dream_state", entries)
        self.add("reference_chunks", "id source chunk_index text embedding metadata ingested_at created_at",
                 ((f"chunk-{i}", f"guide-{i // 10}", i % 10, t, Vector(p), {}, s, s)
                  for i in range(want["reference_chunks"])
                  for (t, p), s in ((self.prose(r.choice(TOPICS), 8), self.ago(90)),)))
        self.add("edge_evidence", "edge_id entry_id", self.pairs(
            want["edge_evidence"], lambda: (r.randint(1, want["edges"]), r.randint(1, want["entries"]))))
        phrases = [self.text(r.choice(TOPICS), 1) for _ in range(want["chronicle_events"])]
        self.add("chronicle_events", "id recorded_at actor actor_norm description description_norm "
                 "episode src_entry_id writer_id",
                 ((i, self.ago(180), "team", "team", p, p.lower(), r.choice(self.episodes),
                   r.randint(1, want["entries"]), "synthetic") for i, p in enumerate(phrases, 1)))
        self.add("client_sessions", "session_key registered_via principal started_at ended_at end_reason "
                 "policy_variant episode_ids start_times project",
                 ((f"seeded-{i}", "hook", "default", s, s + 600, "idle", "compact",
                   [self.episodes[i % len(self.episodes)]], [s], r.choice(("fixture-project", "other-project", None)))
                  for i in range(want["client_sessions"]) for s in (self.ago(180),)))

    def slots(self, count, current, make):
        """Slots with up to three replaced values, all newer than the 30-day purge."""
        rows, seen = [], set()
        while len(rows) < count:
            slot = make()
            if slot in seen:
                continue
            seen.add(slot)
            old = min(self.rng.choices((0, 1, 2, 3), (current, 6, 3, 1))[0], count - len(rows) - 1)
            rows += [(slot, False)] * old + [(slot, True)]
        return rows

    def knowledge(self):
        r, want = self.rng, self.want

        def value(attribute):
            topic = r.choice(TOPICS)
            return f"{topic} {r.randrange(10000)} for {attribute}", [topic, attribute.rstrip(" 0123456789")]

        def fact_slot():
            return self.entity(), r.choice(ATTRIBUTES) + r.choice(("", f" {r.randrange(40)}"))
        facts, slots = [], []
        for i, ((e, attribute), live) in enumerate(self.slots(want["facts"], 25, fact_slot), 1):
            name, at = self.names[e], self.ago(29)
            v, parts = value(attribute)
            facts.append((i, name, attribute, norm(name), norm(attribute), v,
                          "current" if live else "superseded", round(r.uniform(.6, 1), 2), "agent", ["agent"],
                          at, at, None if live else self.now - 60, None if live else "a later value",
                          Vector([*name.split(), *parts]), e + 1, at, at, "synthetic"))
            if live:
                slots.append((norm(name), norm(attribute)))
        common = ("id entity attribute entity_norm attribute_norm value status confidence origin support "
                  "asserted_at last_confirmed superseded_at superseded_by_value embedding ")
        self.add("facts", common + "entity_id tx_time valid_time writer_id", facts)

        def trace():
            return (*r.choice(slots), r.randint(1, want["entries"]))
        self.add("memory_traces", "entity_norm attribute_norm entry_id created_at",
                 ((*t, self.ago(180)) for t in self.pairs(want["memory_traces"], trace)))
        self.add("memory_trace_invalidations", "entity_norm attribute_norm source_entry_id invalidated_at cause",
                 ((*t, self.ago(60), "source_superseded")
                  for t in self.pairs(want["memory_trace_invalidations"], trace)))
        self.add("slot_reads", "entity_norm attribute_norm read_count last_read_at",
                 ((*s, r.randrange(1, 30), self.ago(60)) for s in r.sample(slots, min(want["slot_reads"], len(slots)))))
        self.add("store_decisions", "store entity_norm attribute_norm action decided_by reason record decided_at",
                 (("facts", *r.choice(slots), "keep", "agent", "Synthetic decision", {}, self.ago(90))
                  for _ in range(want["store_decisions"])))

        def lesson_slot():
            return f"{r.choice(TOPICS)} on the {r.choice(KIND)} {r.randrange(200)}", r.choice(
                ("approach", "tool-choice", "ordering", "verification"))
        lessons = []
        for i, ((task, aspect), live) in enumerate(self.slots(want["lessons"], 25, lesson_slot), 1):
            (v, parts), at = self.prose(r.choice(TOPICS), r.randrange(1, 4)), self.ago(29)
            lessons.append((i, task, aspect, norm(task), norm(aspect), v, "current" if live else "superseded",
                            round(r.uniform(.5, .9), 2), "agent", ["agent"], at, at,
                            None if live else self.now - 60, None if live else "a later lesson",
                            Vector([task.split(" on the ")[0], *parts]), self.names[self.entity()],
                            r.choice("+-"), r.choice(("success", "failure", "correction")),
                            [f"episode:{r.choice(self.episodes)}"], at, at, "synthetic"))
        self.add("lessons", common + "about polarity outcome provenance tx_time valid_time writer_id", lessons)

        def world_slot():
            return f"public library {r.randrange(400)}", r.choice(ATTRIBUTES)
        world = []
        for i, ((name, attribute), live) in enumerate(self.slots(want["world_facts"], 25, world_slot), 1):
            (v, parts), at = value(attribute), self.ago(29)
            world.append((i, name, attribute, norm(name), norm(attribute), v, "current" if live else "superseded",
                          .8, "source", ["source"], at, at, None if live else self.now - 60,
                          None if live else "a later value", Vector(["public library", *parts]),
                          f"https://example.com/{i}", "Synthetic quotation", at, at, at, "synthetic"))
        self.add("world_facts", common + "source_url source_quote retrieved_at tx_time valid_time writer_id", world)

    def telemetry(self):
        r, want = self.rng, self.want
        # The first start writes its own keys and one event. Rounding hides them.
        self.add("meta", "key value", ((f"synthetic:{i}", {"value": i}) for i in range(want["meta"])))
        self.add("outcome_signals", "task outcome about detail polarity origin episode_id created_at consumed_at",
                 ((f"{r.choice(TOPICS)} work", r.choice(("success", "failure", "correction")), "synthetic",
                   self.text(r.choice(TOPICS), 1), "+", "agent", r.choice(self.episodes), t, t + 1)
                  for _ in range(want["outcome_signals"]) for t in (self.ago(180),)))
        self.add("lesson_search_events", "query_text session_id episode_id served created_at",
                 ((r.choice(TOPICS), f"seeded-{i}", r.choice(self.episodes),
                   [{"lesson_id": r.randint(1, want["lessons"]), "rank": k} for k in range(5)], self.ago(180))
                  for i in range(want["lesson_search_events"])))
        self.add("retrieval_events", "id query_text session_id episode_id served created_at params",
                 ((i, r.choice(TOPICS), f"seeded-{i}", r.choice(self.episodes),
                   [{"entry_id": r.randint(1, want["entries"]), "score": .5, "rank": k} for k in range(8)],
                   self.ago(180), {"top_k": 8}) for i in range(1, want["retrieval_events"] + 1)))
        self.add("retrieval_uses", "event_id entry_id used_via created_at",
                 ((*p, "outcome", self.ago(180)) for p in self.pairs(want["retrieval_uses"], lambda: (
                     r.randint(1, want["retrieval_events"]), r.randint(1, want["entries"])))))
        self.add("merge_decisions", "proposal_id entity_display into_display status score reason decided_by decided_at",
                 ((i, r.choice(self.names), r.choice(self.names), "rejected", .7, "Synthetic decision",
                   "agent", self.ago(90)) for i in range(want["merge_decisions"])))
        self.add("curation_judgments", "store a_key b_key verdict confidence judged_at",
                 (("facts", f"a-{i}", f"b-{i}", "distinct", .8, self.ago(90))
                  for i in range(want["curation_judgments"])))
        self.add("dream_runs", "id started_at finished_at cursor_before cursor_after pulled claims status writer_id",
                 ((i, t, t + 30, 0.0, 0.0, 10, 5, "completed", "synthetic")
                  for i in range(1, want["dream_runs"] + 1) for t in (self.ago(60),)))
        self.add("dream_run_slots", "run_id seq entity attribute entity_norm attribute_norm kind action new_value at",
                 ((1 + i % want["dream_runs"], i, n, "status", norm(n), "status", "scalar", "inserted", "ready",
                   self.ago(60)) for i in range(want["dream_run_slots"]) for n in (r.choice(self.names),)))

    def board(self):
        r, want = self.rng, self.want
        agents = [hashlib.md5(f"agent {i}".encode()).hexdigest() for i in range(want["coordination_agents"])]
        # Inside the seven-day window, or the daemon's own pruning removes them.
        self.add("coordination_agents", "agent_id principal label project task status episode capabilities "
                 "created_at last_activity lifecycle next_sequence",
                 ((a, "default", "agent", "fixture-project", f"{r.choice(TOPICS)} task", self.text(r.choice(TOPICS), 1),
                   f"seeded-{i}", {"pull": True, "resumable": True}, self.now - 6 * DAY, self.ago(5),
                   "detached", want["coordination_messages"]) for i, a in enumerate(agents)))

        def body():
            return self.text(r.choice(TOPICS), r.randrange(2, 8))
        mail = []
        for i in range(want["coordination_messages"]):
            at = self.ago(5)
            mail.append((hashlib.md5(f"mail {i}".encode()).hexdigest(), agents[i % len(agents)],
                         agents[(i + 1) % len(agents)], "default", "fixture-project", body(), f"request-{i}",
                         hashlib.sha256(str(i).encode()).hexdigest(), i + 1, at, self.now + DAY, at + 30))
        self.add("coordination_messages", "message_id sender_agent_id recipient_agent_id sender_principal project "
                 "text request_id fingerprint recipient_sequence created_at expires_at acknowledged_at", mail)
        self.add("coordination_wakes", "recipient_agent_id sender_agent_id message_id decision ring_at created_at served_at",
                 ((m[2], m[1], m[0], "rung", m[9], m[9], m[9] + 1)
                  for i in range(want["coordination_wakes"]) for m in (mail[i % len(mail)],)))
        self.add("coordination_leases", "name fence freed_at",
                 ((f"claim:synthetic-{i}", i + 1, self.now - DAY) for i in range(want["coordination_leases"])))
        # Placeholder hashes: the chain is extended from its tail, never checked, by the workload.
        count = want["coordination_events"]
        step = (80 * DAY - 7200) / count
        rows, previous = [], "0" * 64
        for i in range(count):
            digest = hashlib.sha256(f"event {i}".encode()).hexdigest()
            kind = r.choices(("update", "send", "ack", "attach", "lease_grant", "lease_update"), (50, 12, 12, 16, 5, 5))[0]
            message = mail[i % len(mail)]
            payload = json.dumps({"status": f"{TOPICS[i % len(TOPICS)]} step {i}", "synthetic": True,
                                  "task": f"{TOPICS[(i * 7) % len(TOPICS)]} task", "lease": f"claim:synthetic-{i % 50}"})
            sent = kind in ("send", "ack")
            rows.append((i + 1000, kind, "agent", "default", message[1], message[2] if sent else None,
                         "fixture-project", message[0] if sent else None, payload,
                         self.now - 80 * DAY + i * step, previous, digest))
            previous = digest
        self.add("coordination_events", "seq event actor principal agent_id recipient_agent_id project message_id "
                 "payload created_at prev_hash hash", rows)

    def digest(self):
        """Identifies the bank. Depends on the seed, scale and reference time."""
        h = hashlib.sha256()
        for table, (columns, rows) in self.tables.items():
            h.update(f"{table} {columns}\n".encode())
            for row in rows:
                h.update(copy_line(row, lambda parts: "vector:" + "|".join(parts)).encode())
        return h.hexdigest()


def field(value, vector):
    if value is None:
        return r"\N"
    if type(value) is bool:
        return "t" if value else "f"
    if type(value) in (int, float):
        return repr(value)
    if type(value) is Vector:
        value = vector(value.parts)
    elif type(value) in (dict, list):
        value = json.dumps(value)
    return value.replace("\\", "\\\\").replace("\t", "\\t").replace("\n", "\\n").replace("\r", "\\r")


def copy_line(row, vector):
    return "\t".join(field(value, vector) for value in row) + "\n"


def load_sql(bank, vector):
    """Yield one psql script. A failed statement stops it with nothing committed."""
    # The warm-up search of the daemon's first start logged one row.
    yield "BEGIN;\nDELETE FROM retrieval_events;\n"
    # The daemon's first start creates most of these itself.
    for name in RELATIONS:
        yield (f"INSERT INTO relations (name, description, created_at) VALUES ('{name}', "
               f"'Synthetic link', 0) ON CONFLICT DO NOTHING;\n")
    for table, (columns, rows) in bank.tables.items():
        yield f"COPY {table} ({','.join(columns)}) FROM stdin;\n"
        for row in rows:
            yield copy_line(row, vector)
        yield "\\.\n"
    # Later inserts by the daemon must not collide with the seeded ids.
    for table, (columns, _) in bank.tables.items():
        if columns[0] == "id" and table not in ("episodes", "communities", "reference_chunks"):
            yield (f"SELECT setval(pg_get_serial_sequence('{table}', 'id'), "
                   f"(SELECT max(id) FROM {table}));\n")
    yield "COMMIT;\nVACUUM ANALYZE;\nCHECKPOINT;\n"
