//! The correction of old stored names at a start (`old_names.rs`,
//! #2485), through the daemon's own start and tools: what is shown stays,
//! what is changed afterwards stays changed, and nothing else moves. Also
//! when it fails or is killed at any row it writes.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::stores::cortex::norm_key;

/// The stored name: today's; the Python daemon's, which is today's name of
/// another fact; one that is no fact's; and today's, of the same name typed in
/// capitals.
#[derive(Clone, Copy, PartialEq, Debug)]
enum As {
    Today,
    Python,
    Other,
    Capitals,
}
use As::*;

/// Stored name, kind and status, value, first said, last confirmed.
type Stored = (As, &'static str, &'static str, i64, i64);

struct Case {
    name: &'static str,
    table: &'static str,
    /// In the order they were written.
    rows: &'static [Stored],
    /// Shown before the correction, by the reading code of every version
    /// since 0.28.0, and after it.
    before: &'static [&'static str],
    after: &'static [&'static str],
}

const fn case(
    name: &'static str,
    table: &'static str,
    rows: &'static [Stored],
    before: &'static [&'static str],
    after: &'static [&'static str],
) -> Case {
    Case {
        name,
        table,
        rows,
        before,
        after,
    }
}

/// Random letters: PostgreSQL makes them no shorter.
const fn letters<const N: usize>() -> [u8; N] {
    let (mut out, mut x, mut i) = ([0; N], 1u32, 0);
    while i < N {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        out[i] = b'a' + ((x >> 16) % 26) as u8;
        i += 1;
    }
    out
}
const fn text(bytes: &'static [u8]) -> &'static str {
    match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => panic!(),
    }
}
/// Too long for an entry of a list, and one that fits with its names.
const TOO_LONG: &str = text(&letters::<3_500>());
const FITS: &str = text(&letters::<2_560>());

/// Every history an old name can have. `=` marks a single value, `+` an
/// entry of a list, `?` a value that waits for the user's decision.
#[rustfmt::skip]
const CASES: &[Case] = &[
    case("one value", "facts", &[(Python, "=", "a", 100, 100)], &["=a"], &["=a"]),
    case("another fold", "facts", &[(Other, "=", "a", 100, 100)], &["=a"], &["=a"]),
    // Saved again, or replaced, by a version that did not find the old row.
    case("old confirmed last", "facts",
        &[(Python, "=", "a", 100, 300), (Today, "=", "b", 200, 200)], &["=a"], &["=a"]),
    case("new confirmed last", "facts",
        &[(Python, "=", "a", 100, 100), (Today, "=", "b", 200, 200)], &["=b"], &["=b"]),
    case("old row written last", "facts",
        &[(Today, "=", "b", 200, 200), (Python, "=", "a", 100, 300)], &["=a"], &["=a"]),
    case("same second", "facts",
        &[(Python, "=", "a", 100, 200), (Today, "=", "b", 150, 200)], &["=b"], &["=b"]),
    case("same second turned", "facts",
        &[(Today, "=", "b", 150, 200), (Python, "=", "a", 100, 200)], &["=a"], &["=a"]),
    case("three names", "facts",
        &[(Python, "=", "a", 100, 100), (Other, "=", "c", 100, 300), (Today, "=", "b", 200, 200)],
        &["=c"], &["=c"]),
    case("in capitals", "facts",
        &[(Python, "=", "a", 100, 100), (Capitals, "=", "b", 200, 200)], &["=b"], &["=b"]),
    case("a question", "facts",
        &[(Python, "=", "a", 100, 100), (Today, "?", "b", 200, 200)], &["=a", "?b"], &["=a", "?b"]),
    case("two questions", "facts",
        &[(Python, "?", "a", 100, 300), (Today, "=", "c", 100, 100), (Today, "?", "b", 200, 200)],
        &["=c", "?a"], &["=c", "?a"]),
    // The index of questions asks no kind.
    case("two questions, one an entry", "facts",
        &[(Python, "+ contested", "a", 100, 300), (Today, "=", "c", 100, 100), (Today, "?", "b", 200, 200)],
        &["=c", "?a"], &["=c", "?a"]),
    case("history", "facts",
        &[(Python, "= superseded", "a", 100, 100), (Python, "= retired", "b", 200, 200)], &[], &[]),
    case("history beside a value", "facts",
        &[(Python, "= retired", "a", 100, 900), (Today, "=", "b", 200, 200)], &["=b"], &["=b"]),
    case("entries", "facts",
        &[(Python, "+", "a", 100, 100), (Today, "+", "b", 200, 200)], &["+a", "+b"], &["+a", "+b"]),
    case("equal entries", "facts",
        &[(Python, "+", "a", 100, 100), (Today, "+", "a", 200, 200)], &["+a", "+a"], &["+a"]),
    // A single value that became a list kept its old row.
    case("became a list", "facts",
        &[(Python, "=", "a", 100, 100), (Today, "+", "a", 100, 200), (Today, "+", "b", 200, 200)],
        &["+a", "+b", "=a"], &["+a", "+b"]),
    case("became a list of one", "facts",
        &[(Python, "=", "a", 100, 100), (Today, "+", "a", 100, 200)], &["+a", "=a"], &["+a"]),
    case("became a list without it", "facts",
        &[(Python, "=", "a", 100, 100), (Today, "+", "b", 200, 200)], &["+b", "=a"], &["+a", "+b"]),
    // A total is never turned into an entry. Forgotten, it came back beside
    // the list.
    case("a total", "facts",
        &[(Python, "=", "27 species", 100, 100), (Today, "+", "b", 200, 200)],
        &["+b", "=27 species"], &["+b", "=27 species"]),
    case("a total and its equal", "facts",
        &[(Python, "=", "27 species", 100, 100), (Today, "+", "27 species", 200, 200)],
        &["+27 species", "=27 species"], &["+27 species", "=27 species"]),
    // A value too long for an entry stays single too. Forgotten, or replaced
    // by a value that became a list, it came back beside the list.
    case("too long, forgotten", "facts",
        &[(Python, "=", TOO_LONG, 100, 100), (Today, "+", "b", 200, 200)],
        &["+b", "=TOO LONG"], &["+b", "=TOO LONG"]),
    case("too long, replaced", "facts",
        &[(Python, "=", TOO_LONG, 100, 100), (Today, "= superseded", "c", 200, 200),
          (Today, "+", "c", 200, 200), (Today, "+", "d", 300, 300)],
        &["+c", "+d", "=TOO LONG"], &["+c", "+d", "=TOO LONG"]),
    // An equal entry shows that it fits.
    case("long, became a list", "facts",
        &[(Python, "=", FITS, 100, 100), (Today, "+", FITS, 100, 200), (Today, "+", "b", 200, 200)],
        &["+FITS", "+b", "=FITS"], &["+FITS", "+b"]),
    // A value set after the list was forgotten or left behind. The next entry
    // added joins it with its equal (#2783).
    case("was a list", "facts",
        &[(Python, "+", "a", 100, 100), (Today, "=", "a", 200, 200)], &["+a", "=a"], &["+a", "=a"]),
    case("was a list, typed otherwise", "facts",
        &[(Python, "+", "A", 100, 100), (Today, "=", "a", 200, 200)], &["+A", "=a"], &["+A", "=a"]),
    case("was a longer list", "facts",
        &[(Python, "+", "a", 100, 100), (Today, "=", "b", 200, 200)], &["+a", "=b"], &["+a", "=b"]),
    // Two lines: a world fact shows the row read last until the first save.
    case("world value", "world_facts", &[(Python, "=", "a", 100, 100)], &["=a"], &["=a"]),
    case("world values", "world_facts",
        &[(Python, "=", "a", 100, 100), (Today, "=", "b", 200, 200)], &["=a", "=b"], &["=b"]),
    case("world value confirmed last", "world_facts",
        &[(Python, "=", "a", 100, 300), (Today, "=", "b", 200, 200)], &["=a", "=b"], &["=a"]),
    case("lesson", "lessons", &[(Python, "=", "a", 100, 100)], &["=a"], &["=a"]),
    case("lessons", "lessons",
        &[(Python, "=", "a", 100, 300), (Today, "=", "b", 200, 200)], &["=a", "=b"], &["=a"]),
    // Its note was forgotten, then the user restored it.
    case("restored lesson", "lessons",
        &[(Today, "= retired", "a", 100, 100), (Python, "=", "a", 100, 100)], &["=a"], &["=a"]),
    case("restored lesson turned", "lessons",
        &[(Python, "= retired", "a", 100, 100), (Today, "=", "a", 100, 100)], &["=a"], &["=a"]),
    case("control", "facts", &[(Today, "=", "a", 100, 100)], &["=a"], &["=a"]),
];

const TABLES: [&str; 3] = ["facts", "world_facts", "lessons"];
/// Every table whose rows the correction writes. Its last write is the
/// writer's number, in `meta`.
const WRITTEN: [&str; 6] = [
    "facts",
    "world_facts",
    "lessons",
    "memory_traces",
    "memory_trace_invalidations",
    "store_decisions",
];

/// The names carry U+00B5 MICRO SIGN. The Python daemon stored it as U+03BC
/// GREEK SMALL LETTER MU, which a person can also type: another fact.
fn micro(text: &str) -> String {
    format!("{text} \u{b5}s")
}
fn greek(text: &str) -> String {
    format!("{text} \u{3bc}s")
}

/// One bank over the fixture service; each start is the daemon's own.
struct Bank {
    dsn: String,
    model: PathBuf,
    shadow: Shadow,
}

impl Bank {
    async fn empty() -> Bank {
        crate::txn::set_commit_outcome_unknown_for_test(false);
        let (dsn, model) = (test_dsn(), fixture_model());
        let shadow = Shadow::open_writer(&dsn, &model).await;
        let bank = Bank { dsn, model, shadow };
        bank.clear().await;
        bank
    }

    async fn clear(&self) {
        self.shadow
            .exec(&format!(
                "DROP FUNCTION IF EXISTS old_names_burn CASCADE; \
                 DROP TABLE IF EXISTS old_names_fuse; \
                 DROP SEQUENCE IF EXISTS old_names_rows, old_names_raises; \
                 DELETE FROM memory_traces; DELETE FROM memory_trace_invalidations; \
                 DELETE FROM store_decisions; {CLEAR}"
            ))
            .await;
    }

    async fn restart(self) -> Bank {
        let Bank { dsn, model, shadow } = self;
        let shadow = shadow.reopen(&dsn, &model).await;
        shadow.service.ensure_init().await.unwrap();
        Bank { dsn, model, shadow }
    }

    async fn close(self) {
        self.clear().await;
        self.shadow.close().await;
    }

    /// Write one row as 0.28.0 or later left it. Its notes are entry ids.
    async fn row(
        &self,
        table: &str,
        text: &str,
        (stored, state, value, at, confirmed): Stored,
        notes: &[i64],
    ) {
        let (kind, status) = match state.split_once(' ') {
            Some((_, status)) => (&state[..1], status),
            None if state == "?" => ("=", "contested"),
            None => (state, "current"),
        };
        let mut entity = micro(text);
        let name = match stored {
            Python => norm_key(&greek(text)),
            Other => format!("{}-otherwise", norm_key(&entity)),
            Today | Capitals => norm_key(&entity),
        };
        let attribute_norm = match stored {
            Python => norm_key(&greek("attribute")),
            _ => norm_key(&micro("attribute")),
        };
        if stored == Capitals {
            entity = entity.to_uppercase().replace("\u{39c}S", "\u{b5}S");
        }
        let by = (table == "lessons" && status == "retired").then_some("source_forgotten");
        let (extra, values) = match table {
            "facts" if kind == "+" => (
                ", kind, value_norm",
                format!(", 'member', lower('{value}')"),
            ),
            _ => ("", String::new()),
        };
        let provenance: Vec<String> = notes.iter().map(|id| format!("entry:{id}")).collect();
        self.shadow
            .side
            .execute(
                &format!(
                    "INSERT INTO {table} (entity, attribute, entity_norm, attribute_norm, value, \
                     status, confidence, origin, support, asserted_at, last_confirmed, provenance, \
                     superseded_by_value, tx_time, valid_time, writer_id{extra}) VALUES ($1, $2, $3, $4, $5, $6, 0.8, \
                     'agent', '[\"agent\"]', $7, $8, $9, $10, $7, $7, 'legacy'{values})"
                ),
                &[
                    &entity,
                    &micro("attribute"),
                    &name,
                    &attribute_norm,
                    &value,
                    &status,
                    &(at as f64),
                    &(confirmed as f64),
                    &json!(provenance),
                    &by,
                ],
            )
            .await
            .unwrap();
    }

    /// The case under a name of its own, with the fact that today bears the
    /// old name beside it.
    async fn write(&self, c: &Case, text: &str) {
        for row in c.rows {
            self.row(c.table, text, *row, &[]).await;
        }
        let (kind, status) = match c.table {
            "facts" => (", kind, value_norm", "'current', 'member', 'neighbour'"),
            _ => ("", "'superseded'"),
        };
        let (entity, attribute) = (greek(text), greek("attribute"));
        let (e, a) = (norm_key(&entity), norm_key(&attribute));
        self.shadow
            .exec(&format!(
                "INSERT INTO {} (entity, attribute, entity_norm, attribute_norm, value, confidence, \
                 asserted_at, last_confirmed, tx_time, valid_time, writer_id, status{kind}) VALUES ('{entity}', \
                 '{attribute}', '{e}', '{a}', 'neighbour', 0.8, 50, 50, 50, 50, 'legacy', {status})",
                c.table
            ))
            .await;
    }

    /// What each name of a table shows, as a start reads it.
    async fn shown(&self, table: &str) -> BTreeMap<String, Vec<String>> {
        let c = &self.shadow.side;
        let rows: Vec<(String, String, String, bool)> = match table {
            "facts" => {
                let s = crate::stores::cortex::hydrate(c, crate::bank::DIM).await;
                let one = |r: &crate::stores::cortex::CortexRecord| {
                    let entry = r.kind == "member";
                    (r.entity.clone(), r.status.clone(), r.value.clone(), entry)
                };
                s.unwrap().records.iter().map(one).collect()
            }
            "world_facts" => {
                let s = crate::stores::world::hydrate(c).await.unwrap();
                let one = |r: &crate::stores::world::WorldRecord| {
                    (r.entity.clone(), r.status.clone(), r.value.clone(), false)
                };
                s.records.iter().map(one).collect()
            }
            _ => {
                let s = crate::stores::lessons::hydrate(c).await.unwrap();
                let one = |r: &crate::stores::lessons::LessonRecord| {
                    (r.entity.clone(), r.status.clone(), r.value.clone(), false)
                };
                s.records.iter().map(one).collect()
            }
        };
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (entity, status, value, entry) in rows {
            let shown = out.entry(norm_key(&entity)).or_default();
            let value = match value.as_str() {
                TOO_LONG => "TOO LONG",
                FITS => "FITS",
                other => other,
            };
            match status.as_str() {
                "current" if entry => shown.push(format!("+{value}")),
                "current" => shown.push(format!("={value}")),
                "contested" => shown.push(format!("?{value}")),
                _ => {}
            }
            shown.sort();
        }
        out
    }

    async fn shows(&self, table: &str, text: &str) -> Vec<String> {
        let shown = self.shown(table).await;
        shown
            .get(&norm_key(&micro(text)))
            .cloned()
            .unwrap_or_default()
    }

    /// The rows as they lie in the bank: untouched while this is the same.
    async fn untouched(&self) -> Vec<String> {
        untouched(&self.shadow.side).await
    }

    /// Every row by its table and id, without the columns the correction may
    /// write.
    async fn kept(&self) -> BTreeMap<(String, i64), Value> {
        let mut out = BTreeMap::new();
        for table in TABLES {
            let sql = format!(
                "SELECT id, to_jsonb(t) - '{{entity_norm,attribute_norm,status,superseded_at,\
                 superseded_by_value,kind,value_norm}}'::text[] FROM {table} t"
            );
            for r in self.shadow.side.query(&sql, &[]).await.unwrap() {
                out.insert((table.to_string(), r.get(0)), r.get(1));
            }
        }
        out
    }

    /// Every row of the facts that bear an old name today.
    async fn neighbours(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for table in TABLES {
            let sql = format!(
                "SELECT to_jsonb(t) - 'id' FROM {table} t WHERE value = 'neighbour' ORDER BY entity"
            );
            let rows = self.shadow.side.query(&sql, &[]).await.unwrap();
            out.extend(rows.iter().map(|r| r.get::<_, Value>(0)));
        }
        out
    }

    /// One call of an MCP tool, as the daemon serves it.
    async fn call(&self, tool: &str, args: Value) -> Value {
        let svc = &self.shadow.service;
        let principals = Arc::new(crate::auth::PrincipalStore::new());
        let board = Arc::new(crate::board::Board::new(
            svc.config.coordination.clone(),
            self.dsn.clone(),
            svc.clone(),
            principals.clone(),
        ));
        svc.install(&board);
        let tokens = crate::auth::EnvTokens::from_lookup(&|_| None);
        let app = crate::http::App::new(svc.clone(), tokens, principals, None, board);
        if tool == "session start" {
            let q = crate::session_hook::SessionStartQuery {
                principal: Some("default"),
                session_id: Some("session-a"),
                source: Some("startup"),
                plugin_version: None,
                plugin_hooks_digest: None,
                launcher: None,
                project: None,
                token_rejected: false,
            };
            return json!(crate::session_hook::hook_session_start(&app, q).await);
        }
        let ident = crate::mcp::dispatch::CallIdentity {
            principal: "default".into(),
            writer: "fixture".into(),
            header_session: None,
            transport_session: None,
            headers: Default::default(),
        };
        let call = crate::mcp::dispatch::ToolCall {
            args: args.as_object().unwrap(),
            ident: &ident,
        };
        match crate::mcp::dispatch::registry()[tool](&app, call).await {
            Ok(out) => out,
            Err(e) => json!({"error": format!("{e:?}")}),
        }
    }

    /// See [`FUSE`]: it burns at the first row until told otherwise.
    async fn lay_fuse(&self) {
        self.shadow.exec(FUSE).await;
        for table in WRITTEN {
            self.shadow
                .exec(&format!(
                    "CREATE TRIGGER old_names_burn BEFORE INSERT OR UPDATE OR DELETE ON {table} \
                     FOR EACH ROW EXECUTE FUNCTION old_names_burn()"
                ))
                .await;
        }
        self.shadow
            .exec(
                "CREATE TRIGGER old_names_burn BEFORE UPDATE ON meta FOR EACH ROW \
                 WHEN (NEW.key = 'writer_lease_epoch') EXECUTE FUNCTION old_names_burn()",
            )
            .await;
    }

    /// The facts a note names.
    async fn facts_of(&self, note: i64) -> BTreeSet<String> {
        let out = self.call("memory_get", json!({"entry_id": note})).await;
        let facts = out["consolidated_into"].as_array().unwrap();
        let entity = |f: &Value| f["entity"].as_str().unwrap().to_string();
        facts.iter().map(entity).collect()
    }

    /// A note, and the answer to forgetting it.
    async fn note(&self, text: &str, k: usize) -> i64 {
        self.shadow.insert(text, k).await
    }
    async fn forget_note(&self, text: &str) {
        let out = self
            .call("memory_forget", json!({"scope": "memory", "text": text}))
            .await;
        assert!(out.get("error").is_none(), "{out}");
    }
}

async fn untouched(c: &tokio_postgres::Client) -> Vec<String> {
    let mut out = Vec::new();
    for table in WRITTEN {
        let sql =
            format!("SELECT ctid::text || ' ' || xmin::text || ' ' || t::text FROM {table} t");
        let rows = c.query(&sql, &[]).await.unwrap();
        out.extend(
            rows.iter()
                .map(|r| format!("{table} {}", r.get::<_, String>(0))),
        );
    }
    out.sort();
    out
}

/// The changes made to each case, each on a copy of its own.
const CHANGES: [&str; 6] = ["read", "set", "confirm", "add", "remove", "forget"];

/// After a start every name shows what it showed before (of two single values
/// the one confirmed last), every row is still there, the fact beside it is
/// untouched, and the next start writes nothing.
/// Then every change that is made stays after a further start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_what_is_shown_stays_and_what_is_changed_stays_changed() {
    let _guard = DB.lock().await;
    let bank = Bank::empty().await;
    for c in CASES {
        for change in CHANGES {
            bank.write(c, &format!("{} {change}", c.name)).await;
        }
    }
    for c in CASES {
        let shown = bank.shows(c.table, &format!("{} read", c.name)).await;
        assert_eq!(shown, c.before, "{}: before", c.name);
    }
    let (kept, neighbours) = (bank.kept().await, bank.neighbours().await);

    let bank = bank.restart().await;
    assert_eq!(
        bank.shadow
            .service
            .ensure_init()
            .await
            .unwrap()
            .storage
            .old_names,
        None
    );
    for c in CASES {
        for change in CHANGES {
            let text = format!("{} {change}", c.name);
            assert_eq!(bank.shows(c.table, &text).await, c.after, "{text}: after");
        }
    }
    // What gave way is history: replaced by the value that stayed, then.
    let sql = "SELECT status, superseded_by_value, superseded_at FROM facts WHERE entity = $1 \
               AND value = 'b'";
    let lost = micro("old confirmed last read");
    let lost = bank.shadow.side.query_one(sql, &[&lost]).await.unwrap();
    assert_eq!(
        (lost.get(0), lost.get(1), lost.get(2)),
        ("superseded".to_string(), "a".to_string(), 300.0)
    );
    // Only the restored lessons lose a row: the one that says "retired".
    let mut now = bank.kept().await;
    let gone: Vec<_> = kept.iter().filter(|(k, _)| !now.contains_key(*k)).collect();
    assert_eq!(gone.len(), 2 * CHANGES.len(), "{gone:?}");
    assert!(gone.iter().all(|((table, _), row)| {
        table == "lessons"
            && row["entity"]
                .as_str()
                .unwrap()
                .starts_with("restored lesson")
    }));
    now.retain(|k, row| kept[k] != *row);
    assert!(now.is_empty(), "changed otherwise: {now:?}");
    assert_eq!(bank.neighbours().await, neighbours);
    for table in TABLES {
        let sql = format!("SELECT entity, attribute, entity_norm, attribute_norm FROM {table}");
        for r in bank.shadow.side.query(&sql, &[]).await.unwrap() {
            let today = crate::stores::cortex::slot_key(r.get(0), r.get(1));
            assert_eq!((r.get(2), r.get(3)), today, "{table}");
        }
    }

    let lie = bank.untouched().await;
    let bank = bank.restart().await;
    assert_eq!(bank.untouched().await, lie, "a second start wrote");

    let mut expected = BTreeMap::new();
    for c in CASES {
        for change in CHANGES {
            let text = format!("{} {change}", c.name);
            let shown = change_one(&bank, c, change, &text).await;
            expected.insert(text, (c.table, shown));
        }
    }
    // Two equal entries would stop every save, not only their own.
    let other = json!({"entity": "unrelated", "attribute": "is", "value": "saved"});
    let out = bank.call("memory_fact_set", other).await;
    assert_eq!(out["action"], "inserted", "{out}");
    let after: Vec<Value> = bank.neighbours().await;
    let bank = bank.restart().await;
    assert_eq!(bank.shown("facts").await["unrelated"], ["=saved"]);
    for (text, (table, shown)) in expected {
        assert_eq!(
            bank.shows(table, &text).await,
            shown,
            "{text}: a start later"
        );
    }
    assert_eq!(after, neighbours, "a change reached the fact beside it");
    assert_eq!(bank.neighbours().await, neighbours);
    bank.close().await;
}

/// Makes one change and returns what the name must show from then on.
async fn change_one(bank: &Bank, c: &Case, change: &str, text: &str) -> Vec<String> {
    let (entity, attribute) = (micro(text), micro("attribute"));
    let shown: Vec<String> = c.after.iter().map(|s| s.to_string()).collect();
    let of = |sign: char| shown.iter().find_map(|s| s.strip_prefix(sign));
    // The daemon makes no entry of a value that is too long either.
    let refused = change == "add" && of('=') == Some("TOO LONG");
    let (single, entry) = (of('='), of('+'));
    let slot = |key: &str, value: &str| {
        let mut args = json!({"entity": entity, "attribute": attribute, "origin": "user",
                              "confidence": 0.9, "source_url": "https://example.com/a"});
        args[key] = json!(if value == "FITS" { FITS } else { value });
        args
    };
    let set = match c.table {
        "facts" => "memory_fact_set",
        "world_facts" => "memory_world_set",
        // The dream alone writes lessons: `db_a_lesson_goes_with_its_notes`.
        _ => "",
    };
    let (tool, args, expected) = match change {
        "set" if entry.is_none() && !set.is_empty() => {
            // A question stays open until the user answers it.
            let mut all = vec!["=new".to_string()];
            all.extend(shown.iter().filter(|s| s.starts_with('?')).cloned());
            (set, slot("value", "new"), all)
        }
        "confirm" if entry.is_none() && single.is_some() && !set.is_empty() => {
            (set, slot("value", single.unwrap()), shown.clone())
        }
        "add" if c.table == "facts" => {
            // A single value becomes an entry, or joins its equal. Beside a
            // total the new one waits for the user.
            let total = single.is_some_and(|v| v.contains("species"));
            let joins = single
                .zip(entry)
                .is_some_and(|(s, e)| s.eq_ignore_ascii_case(e));
            let mut all = shown.clone();
            if !total && !refused {
                all.retain(|s| !joins || s.starts_with('+'));
                all.iter_mut().for_each(|s| *s = s.replace('=', "+"));
            }
            if !refused {
                all.push(if total { "?new" } else { "+new" }.into());
            }
            all.sort();
            ("memory_set_add", slot("member", "new"), all)
        }
        "remove" if entry.is_some() => {
            let mut rest = shown.clone();
            rest.retain(|s| s[1..] != *entry.unwrap() || s.starts_with('='));
            ("memory_set_remove", slot("member", entry.unwrap()), rest)
        }
        "forget" => {
            let scope = match c.table {
                "facts" => "fact",
                "world_facts" => "world",
                _ => "lesson",
            };
            (
                "memory_forget",
                json!({"scope": scope, "entity": entity}),
                vec![],
            )
        }
        _ => return shown,
    };
    let out = bank.call(tool, args).await;
    assert_eq!(out.get("error").is_some(), refused, "{text}: {out}");
    // A set is refused beside entries, so the advice must not name it.
    let advice = out.to_string();
    assert_eq!(advice.contains("memory_forget"), refused, "{advice}");
    let table = bank.shows(c.table, text).await;
    assert_eq!(table, expected, "{text}: {out}");
    table
}

/// A single value and its list, a value confirmed by a note, and the links
/// of both: a note that is forgotten takes what only it supplied, and
/// nothing that somebody else also said.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_fact_keeps_its_notes() {
    let _guard = DB.lock().await;
    let bank = Bank::empty().await;
    let first = bank.note("the first note", 1).await;
    let second = bank.note("the second note", 2).await;
    // An older value without a known source beside the entry a note supplied.
    // It becomes an entry, which is never stale and has no labels.
    bank.row("facts", "joined", (Python, "=", "fast", 100, 200), &[])
        .await;
    bank.row("facts", "joined", (Today, "+", "fast", 100, 100), &[first])
        .await;
    bank.row("facts", "joined", (Today, "+", "slow", 300, 300), &[])
        .await;
    let sql = "UPDATE facts SET freshness_class = 'volatile', authority = 'directive', \
               distortion_tolerance = 'constraint' WHERE kind = 'scalar'";
    bank.shadow.exec(sql).await;
    bank.row("facts", "both", (Python, "+", "fast", 100, 200), &[first])
        .await;
    bank.row("facts", "both", (Today, "+", "fast", 100, 100), &[second])
        .await;
    // A single value beside its older entry: each goes with its own note.
    bank.row("facts", "single", (Python, "+", "fast", 100, 100), &[first])
        .await;
    bank.row("facts", "single", (Today, "=", "fast", 200, 200), &[second])
        .await;
    bank.row("facts", "traced", (Python, "=", "fast", 100, 100), &[first])
        .await;
    bank.row("facts", "shared", (Python, "=", "fast", 100, 100), &[first])
        .await;
    // Two equal entries become one with what is known of either. A tier given
    // directly outranks the same one a dream gave.
    bank.row("facts", "tiers", (Python, "+", "fast", 100, 100), &[])
        .await;
    bank.row("facts", "tiers", (Today, "+", "fast", 200, 200), &[])
        .await;
    let tiers = micro("tiers");
    bank.shadow
        .exec(&format!(
            "UPDATE facts SET support = '[\"agent\", \"user\"]', provenance = \
             '[\"dream:user\", \"episode-2\"]' WHERE entity = '{tiers}' AND asserted_at = 100; \
             UPDATE facts SET provenance = '[\"dream:agent\", \"episode-1\"]' \
             WHERE entity = '{tiers}' AND asserted_at = 200"
        ))
        .await;
    let neighbour = &CASES[0];
    bank.write(
        &Case {
            rows: &[],
            ..*neighbour
        },
        "shared",
    )
    .await;
    // Python wrote both ligatures as "st": two names of today, one of then.
    // Nor does a row say which note a dream took it from: only the link does.
    let ligatures = "ligature-st";
    for (text, value) in [("ligature \u{fb05}", "a"), ("ligature \u{fb06}", "b")] {
        bank.row("facts", text, (Python, "+", value, 100, 100), &[])
            .await;
        let sql = "UPDATE facts SET entity_norm = $1 WHERE entity = $2";
        bank.shadow
            .side
            .execute(sql, &[&ligatures, &micro(text)])
            .await
            .unwrap();
    }
    // Under their old name these two are history and an open question: a link
    // there names neither, nor gives it a project.
    for (text, kind) in [("past", "= superseded"), ("asked", "?")] {
        bank.row("facts", text, (Python, kind, "fast", 100, 100), &[])
            .await;
        bank.row("facts", text, (Today, "=", "slow", 200, 200), &[])
            .await;
    }
    let (past, asked) = (norm_key(&greek("past")), norm_key(&greek("asked")));
    let attribute = norm_key(&greek("attribute"));
    let (traced, shared) = (norm_key(&greek("traced")), norm_key(&greek("shared")));
    let old = [&traced, &shared, ligatures, &past, &asked];
    for (name, note) in old.iter().flat_map(|name| [(name, first), (name, second)]) {
        bank.shadow
            .exec(&format!(
                "INSERT INTO memory_traces VALUES ('{name}', '{attribute}', {note}, 7); \
                 INSERT INTO memory_trace_invalidations VALUES ('{name}', '{attribute}', {note}, \
                 8, 'superseded')"
            ))
            .await;
    }

    let named = [bank.facts_of(first).await, bank.facts_of(second).await];
    let all = [
        "traced \u{b5}s",
        "shared \u{b5}s",
        "shared \u{3bc}s",
        "ligature \u{fb05} \u{b5}s",
        "ligature \u{fb06} \u{b5}s",
    ];
    assert!(
        named
            .iter()
            .all(|n| *n == BTreeSet::from(all.map(String::from))),
        "{named:?}"
    );

    let bank = bank.restart().await;
    // A note names the facts it named before. Whose it was among those that
    // had one old name, the bank does not say.
    assert_eq!(
        [bank.facts_of(first).await, bank.facts_of(second).await],
        named
    );
    let notes = vec![first, second];
    for (text, old) in [
        ("traced", old[0]),
        ("shared", old[1]),
        ("ligature \u{fb05}", ligatures),
        ("ligature \u{fb06}", ligatures),
    ] {
        for (table, note) in [
            ("memory_traces", "entry_id"),
            ("memory_trace_invalidations", "source_entry_id"),
        ] {
            let today = norm_key(&micro(text));
            for name in [today.as_str(), old] {
                let sql = format!("SELECT {note} FROM {table} WHERE entity_norm = $1 ORDER BY 1");
                let rows = bank.shadow.side.query(&sql, &[&name]).await.unwrap();
                let found: Vec<i64> = rows.iter().map(|r| r.get(0)).collect();
                assert_eq!(found, notes, "{table}: {name}");
            }
        }
    }
    for table in ["memory_traces", "memory_trace_invalidations"] {
        let sql = format!("SELECT count(*) FROM {table} WHERE entity_norm = ANY($1)");
        let today = ["past", "asked"].map(|text| norm_key(&micro(text)));
        let today: Vec<&str> = today.iter().map(String::as_str).collect();
        let lines = bank.shadow.side.query_one(&sql, &[&today]).await.unwrap();
        assert_eq!(lines.get::<_, i64>(0), 0, "{table}");
    }
    assert_eq!(bank.shows("facts", "joined").await, ["+fast", "+slow"]);
    assert_eq!(bank.shows("facts", "single").await, ["+fast", "=fast"]);
    let labelled = "SELECT count(*) FROM facts WHERE status = 'current' AND kind = 'member' AND \
                    (freshness_class <> 'evergreen' OR authority IS NOT NULL OR \
                    distortion_tolerance IS NOT NULL)";
    let labelled = bank.shadow.side.query_one(labelled, &[]).await.unwrap();
    assert_eq!(
        labelled.get::<_, i64>(0),
        0,
        "an entry with a value's labels"
    );
    let sql = "SELECT support, provenance, origin FROM facts WHERE entity = $1 \
               AND status = 'current'";
    let one = bank.shadow.side.query_one(sql, &[&tiers]).await.unwrap();
    assert_eq!(one.get::<_, Value>(0), json!(["agent", "user"]));
    assert_eq!(
        one.get::<_, Value>(1),
        json!(["dream:user", "episode-1", "episode-2"])
    );
    assert_eq!(one.get::<_, String>(2), "user");
    bank.forget_note("the first note").await;
    let shown = [
        ("joined", vec!["+fast", "+slow"]),
        ("both", vec!["+fast"]),
        ("single", vec!["=fast"]),
        ("traced", vec![]),
        ("shared", vec![]),
        ("ligature \u{fb05}", vec!["+a"]),
        ("ligature \u{fb06}", vec!["+b"]),
        ("past", vec!["=slow"]),
        ("asked", vec!["=slow", "?fast"]),
    ];
    for (text, expected) in &shown {
        assert_eq!(bank.shows("facts", text).await, *expected, "{text}");
    }
    let bank = bank.restart().await;
    for (text, expected) in &shown {
        assert_eq!(
            bank.shows("facts", text).await,
            *expected,
            "{text}: a start later"
        );
    }
    bank.forget_note("the second note").await;
    for text in ["both", "single"] {
        assert!(bank.shows("facts", text).await.is_empty(), "{text}");
    }
    bank.close().await;
}

/// A lesson goes with its last note, not before; one the user restored stays
/// when another note is forgotten (#2508, #2519).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_lesson_goes_with_its_notes() {
    let _guard = DB.lock().await;
    let bank = Bank::empty().await;
    // Forgotten by name, and its row compacted away since.
    bank.row("lessons", "forgotten", (Today, "=", "b", 200, 200), &[])
        .await;
    let bank = bank.restart().await;
    let slot = json!({"scope": "lesson", "entity": micro("forgotten")});
    let out = bank.call("memory_forget", slot).await;
    assert!(out.get("error").is_none(), "{out}");
    bank.shadow.exec("DELETE FROM lessons").await;
    let mut notes = BTreeMap::new();
    for (k, text) in ["one", "two", "gone", "other"].into_iter().enumerate() {
        notes.insert(text, bank.note(&format!("the note {text}"), k + 1).await);
    }
    let lineage = async |text: &str, notes: &[i64]| {
        let (e, a) = (norm_key(&greek(text)), norm_key(&greek("attribute")));
        let record = json!({"lesson": "a", "asserted_at": 100.0, "source_entry_ids": notes});
        bank.shadow
            .exec(&format!(
                "INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, \
                 decided_by, reason, record, decided_at) VALUES ('lesson', '{e}', '{a}', \
                 'lineage', 'lesson_synthesis', 'verified_dependencies', '{record}', 100)"
            ))
            .await;
    };
    let old = (Python, "=", "a", 100, 100);
    bank.row("lessons", "of one", old, &[notes["one"]]).await;
    lineage("of one", &[notes["one"]]).await;
    // The second note confirmed it under a version that found no lineage.
    bank.row("lessons", "of two", old, &[notes["one"], notes["two"]])
        .await;
    lineage("of two", &[notes["one"]]).await;
    bank.row(
        "lessons",
        "restored",
        (Today, "= retired", "a", 100, 100),
        &[notes["gone"]],
    )
    .await;
    bank.row("lessons", "restored", old, &[notes["gone"]]).await;
    lineage("restored", &[notes["gone"]]).await;

    // An older text of the lesson forgotten above, still under the old name.
    bank.row(
        "lessons",
        "forgotten",
        (Python, "= superseded", "a", 100, 100),
        &[notes["gone"]],
    )
    .await;
    lineage("forgotten", &[notes["gone"]]).await;

    let bank = bank.restart().await;
    // Its forgetting is still the last word on it, so it can be taken back.
    let slot = json!({"action": "restore_slot", "store": "lesson", "src": micro("forgotten")});
    let out = bank.call("memory_graph_review", slot).await;
    assert!(out.get("error").is_none(), "{out}");
    assert_eq!(bank.shows("lessons", "forgotten").await, ["=b"]);
    let shows = async |bank: &Bank, left: &[&str], when: &str| {
        for text in ["of one", "of two", "restored"] {
            let shown = bank.shows("lessons", text).await;
            assert_eq!(
                shown == ["=a"],
                left.contains(&text),
                "{text}: {when}: {shown:?}"
            );
        }
    };
    shows(&bank, &["of one", "of two", "restored"], "after the start").await;
    bank.forget_note("the note other").await;
    shows(
        &bank,
        &["of one", "of two", "restored"],
        "another note forgotten",
    )
    .await;
    bank.forget_note("the note one").await;
    shows(&bank, &["of two", "restored"], "one forgotten").await;
    let bank = bank.restart().await;
    shows(
        &bank,
        &["of two", "restored"],
        "one forgotten, a start later",
    )
    .await;
    bank.forget_note("the note two").await;
    shows(&bank, &["restored"], "two forgotten").await;
    let bank = bank.restart().await;
    shows(&bank, &["restored"], "two forgotten, a start later").await;
    bank.close().await;
}

/// The correction fails, or the connection is killed, at its last write, the
/// raise of the writer's number, and at each row it writes. The bank is as it
/// was, the number too but for the raise of every start, the daemon opens it
/// unless it was killed, and the next start corrects it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_correction_that_stops_leaves_the_bank_as_it_was() {
    let _guard = DB.lock().await;
    for kill in [false, true] {
        let bank = Bank::empty().await;
        let note = bank.note("a note", 1).await;
        for c in CASES {
            bank.write(c, c.name).await;
        }
        let traced = (norm_key(&greek("one value")), norm_key(&greek("attribute")));
        let lesson = json!({"lesson": "a", "asserted_at": 100.0, "source_entry_ids": [note]});
        bank.shadow
            .exec(&format!(
                "INSERT INTO memory_traces VALUES ('{0}', '{1}', {note}, 7); \
                 UPDATE facts SET provenance = '[\"entry:{note}\"]' WHERE entity = '{2}'; \
                 INSERT INTO store_decisions (store, entity_norm, attribute_norm, action, \
                 decided_by, reason, record, decided_at) VALUES ('lesson', '{3}', '{1}', \
                 'lineage', 'lesson_synthesis', 'verified_dependencies', '{lesson}', 100)",
                traced.0,
                traced.1,
                micro("one value"),
                norm_key(&greek("lesson")),
            ))
            .await;
        bank.lay_fuse().await;
        let Bank { dsn, model, shadow } = bank;
        // Release the writer's place, keep the second connection.
        let (side, task) = crate::storage::connect(
            &crate::storage::parse_dsn(&dsn).unwrap(),
            std::time::Duration::from_secs(10),
        )
        .await
        .unwrap();
        shadow.close().await;
        let lie = untouched(&side).await;
        let number = async || -> i64 {
            let sql = "SELECT (value #>> '{}')::bigint FROM meta WHERE key = 'writer_lease_epoch'";
            side.query_one(sql, &[]).await.unwrap().get(0)
        };
        // Row 0 is the raise.
        let mut rows = -1;
        loop {
            rows += 1;
            let before = number().await;
            side.batch_execute(&format!(
                "SELECT setval('old_names_rows', 1, false), setval('old_names_raises', 1, false); \
                 UPDATE old_names_fuse SET at = {rows}, kill = {kill}"
            ))
            .await
            .unwrap();
            let opened = Storage::open(&dsn).await;
            let burnt: i64 = side
                .query_one("SELECT last_value FROM old_names_rows", &[])
                .await
                .unwrap()
                .get(0);
            if burnt < rows {
                let storage = opened.unwrap();
                assert_eq!(storage.old_names, None);
                storage.close().await;
                assert_eq!(
                    number().await,
                    before + 2,
                    "the correction's and the start's"
                );
                break;
            }
            let own = i64::from(opened.is_ok());
            match opened {
                Ok(storage) => {
                    assert!(!kill, "row {rows}: opened on a killed connection");
                    assert!(storage.old_names.is_some(), "row {rows}: failed silently");
                    storage.close().await;
                }
                Err(e) => assert!(kill, "row {rows}: kept closed: {e:?}"),
            }
            assert_eq!(untouched(&side).await, lie, "row {rows}: half corrected");
            assert_eq!(number().await, before + own, "row {rows}: the number");
        }
        assert!(rows > 40, "stopped at {rows} rows only");
        drop(side);
        let _ = task.await;
        let bank = Bank {
            shadow: Shadow::open_with(&dsn, &model, false, false).await,
            dsn,
            model,
        };
        for c in CASES {
            assert_eq!(bank.shows(c.table, c.name).await, c.after, "{}", c.name);
        }
        bank.close().await;
    }
}

/// Fails, or ends the connection, at the row whose number is in `at`, or, if
/// that is 0, at a start's first raise of the writer's number: the correction's
/// comes before the start's own. The sequences keep counting when the
/// transaction is undone.
const FUSE: &str = "CREATE SEQUENCE old_names_rows; CREATE SEQUENCE old_names_raises; \
    CREATE TABLE old_names_fuse (at BIGINT, kill BOOL); \
    INSERT INTO old_names_fuse VALUES (1, false); \
    CREATE FUNCTION old_names_burn() RETURNS trigger LANGUAGE plpgsql AS $$ \
    DECLARE f old_names_fuse; burns BOOL; BEGIN SELECT * INTO f FROM old_names_fuse; \
    IF TG_TABLE_NAME = 'meta' THEN burns := nextval('old_names_raises') = 1 AND f.at = 0; \
    ELSE burns := nextval('old_names_rows') = f.at; END IF; IF burns THEN \
    IF f.kill THEN PERFORM pg_terminate_backend(pg_backend_pid()); PERFORM pg_sleep(5); \
    ELSE RAISE EXCEPTION 'refused by the test' USING DETAIL = 'the value of the row'; END IF; \
    END IF; IF TG_OP = 'DELETE' THEN RETURN OLD; END IF; RETURN NEW; END $$";

/// While the correction fails the daemon serves the bank as the version before
/// did, and says so where a user reads it, without naming a fact. A later
/// start that succeeds says nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_the_user_is_told_while_the_correction_fails() {
    let _guard = DB.lock().await;
    let bank = Bank::empty().await;
    for c in CASES {
        bank.write(c, c.name).await;
    }
    let told = async |bank: &Bank| {
        let principals = crate::auth::PrincipalStore::new();
        let health = crate::health::payload(&bank.shadow.service, &principals, false).await;
        let start = bank.call("session start", json!({})).await;
        assert_eq!(health["status"], "ok");
        (
            health.get("old_names_warning").cloned(),
            start.as_str().unwrap().to_string(),
        )
    };
    bank.lay_fuse().await;
    bank.shadow.exec("DROP INDEX lessons_slot_idx").await;
    // The bank opens, and the model cannot be loaded.
    let Bank { dsn, model, shadow } = bank;
    let shadow = shadow.reopen(&dsn, &model).await;
    let embedder = shadow.service.inner.lock().await.embedder.take();
    let bank = Bank { dsn, model, shadow };
    assert!(bank.shadow.service.ensure_init().await.is_err());
    let early = told(&bank).await;
    let service = &bank.shadow.service;
    service.use_embedder(embedder.unwrap()).await;
    service.ensure_init().await.unwrap();
    let index = "SELECT to_regclass('lessons_slot_idx') IS NOT NULL";
    let index = bank.shadow.side.query_one(index, &[]).await.unwrap();
    assert!(
        index.get::<_, bool>(0),
        "the rest of the start was undone too"
    );
    let (health, start) = told(&bank).await;
    let notice = health.expect("/health says nothing");
    let notice = notice.as_str().unwrap();
    assert!(start.contains(notice), "{start}");
    assert_eq!(early.0, Some(json!(notice)), "/health without the model");
    assert!(early.1.contains(notice), "{}", early.1);
    assert!(notice.contains("Restart the daemon"), "{notice}");
    for c in CASES {
        assert_eq!(bank.shows(c.table, c.name).await, c.before, "{}", c.name);
        assert!(!notice.contains(&micro(c.name)));
    }
    // The fuse is burnt. A list the load reads as empty does not stop the
    // correction either.
    for table in ["facts", "world_facts", "lessons"] {
        let sql = format!("UPDATE {table} SET support = '[1]', provenance = '[1]'");
        bank.shadow.exec(&sql).await;
    }
    let bank = bank.restart().await;
    let (health, start) = told(&bank).await;
    assert_eq!(health, None);
    assert!(!start.contains("older version gave them"), "{start}");
    bank.close().await;
}

/// Unicode 16 and 17 added 55 capital letters, which the Python daemon did not
/// fold: U+1C89, of U+1C8A, is one. So today's name of one fact can be the old
/// name of another that is corrected too, and an entry's `value_norm` that of
/// another entry. Neither stops the correction, nor does a failure half way
/// leave a name on its way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_names_can_change_places() {
    let _guard = DB.lock().await;
    let bank = Bank::empty().await;
    // Entity, the name and `value_norm` Python stored, state, value. The first
    // of each two takes a name, or an entry's `value_norm`, that the second has.
    let two = |table, state| {
        [
            (
                table,
                "swap \u{1c89} \u{3bc}",
                "swap-\u{1c89}-\u{3bc}",
                state,
                "a",
                "",
            ),
            (
                table,
                "swap \u{1c8a} \u{b5}",
                "swap-\u{1c8a}-\u{3bc}",
                state,
                "b",
                "",
            ),
        ]
    };
    let mut rows = Vec::new();
    for table in TABLES {
        rows.extend(two(table, "current scalar"));
    }
    rows.extend(two("facts", "contested scalar"));
    rows.extend([
        // One list today, with two entries that were equal in Python.
        (
            "facts",
            "list \u{1c89}",
            "list-\u{1c89}",
            "current member",
            "5 \u{3bc}s",
            "5 \u{3bc}s",
        ),
        (
            "facts",
            "list \u{1c8a}",
            "list-\u{1c8a}",
            "current member",
            "5 \u{b5}s",
            "5 \u{3bc}s",
        ),
        (
            "facts",
            "tools \u{b5}",
            "tools-\u{3bc}",
            "current member",
            "\u{3bc}\u{1c89}",
            "\u{3bc}\u{1c89}",
        ),
        (
            "facts",
            "tools \u{b5}",
            "tools-\u{3bc}",
            "current member",
            "\u{b5}\u{1c8a}",
            "\u{3bc}\u{1c8a}",
        ),
    ]);
    for (table, entity, name, state, value, value_norm) in rows {
        let (status, kind) = state.split_once(' ').unwrap();
        let (column, of) = match table {
            "facts" => (
                ", kind, value_norm",
                format!(", '{kind}', NULLIF('{value_norm}', '')"),
            ),
            _ => ("", String::new()),
        };
        bank.shadow
            .exec(&format!(
                "INSERT INTO {table} (entity, attribute, entity_norm, attribute_norm, value, \
                 confidence, asserted_at, last_confirmed, tx_time, valid_time, writer_id, \
                 status{column}) VALUES ('{entity}', 'is', '{name}', 'is', '{value}', 0.8, 50, \
                 50, 50, 50, 'legacy', '{status}'{of})"
            ))
            .await;
    }
    let shown = async |bank: &Bank| {
        let mut out = Vec::new();
        for table in TABLES {
            out.push(bank.shown(table).await);
        }
        out
    };
    let before = shown(&bank).await;
    // Ordered as text: U+00B5 before U+03BC.
    assert_eq!(before[0]["list-\u{1c8a}"], ["+5 \u{b5}s", "+5 \u{3bc}s"]);
    assert_eq!(
        before[0]["tools-\u{b5}"],
        ["+\u{b5}\u{1c8a}", "+\u{3bc}\u{1c89}"]
    );
    assert_eq!(before[0]["swap-\u{1c8a}-\u{3bc}"], ["=a", "?a"]);
    assert_eq!(before[0]["swap-\u{1c8a}-\u{b5}"], ["=b", "?b"]);

    // Refuse the first row that leaves its name on the way for today's.
    bank.shadow
        .exec(
            "CREATE FUNCTION old_names_burn() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             RAISE EXCEPTION 'refused half way'; END $$; \
             CREATE TRIGGER old_names_burn BEFORE UPDATE ON facts FOR EACH ROW \
             WHEN (OLD.entity_norm LIKE '/%') EXECUTE FUNCTION old_names_burn()",
        )
        .await;
    let lie = bank.untouched().await;
    let bank = bank.restart().await;
    let notice = bank.shadow.service.snapshot().storage.unwrap().old_names;
    let start = bank.call("session start", json!({})).await;
    assert!(
        start
            .as_str()
            .unwrap()
            .contains(notice.expect("failed silently")),
        "{start}"
    );
    assert_eq!(bank.untouched().await, lie, "half corrected");
    assert_eq!(shown(&bank).await, before);

    bank.shadow
        .exec("DROP FUNCTION old_names_burn CASCADE")
        .await;
    let bank = bank.restart().await;
    assert_eq!(
        bank.shadow.service.snapshot().storage.unwrap().old_names,
        None
    );
    assert_eq!(shown(&bank).await, before);
    for table in TABLES {
        let sql = format!("SELECT entity, attribute, entity_norm, attribute_norm FROM {table}");
        for r in bank.shadow.side.query(&sql, &[]).await.unwrap() {
            let today = crate::stores::cortex::slot_key(r.get(0), r.get(1));
            assert_eq!((r.get(2), r.get(3)), today, "{table}");
        }
    }
    // Both lists take a further entry, and other facts are saved.
    for entity in ["list \u{1c89}", "tools \u{b5}"] {
        let new = json!({"entity": entity, "attribute": "is", "member": "new"});
        let out = bank.call("memory_set_add", new).await;
        assert!(out.get("error").is_none(), "{entity}: {out}");
    }
    let other = json!({"entity": "unrelated", "attribute": "is", "value": "saved"});
    let out = bank.call("memory_fact_set", other).await;
    assert_eq!(out["action"], "inserted", "{out}");
    let after = shown(&bank).await;
    assert_eq!(after[0]["list-\u{1c8a}"].len(), 3);
    let bank = bank.restart().await;
    assert_eq!(shown(&bank).await, after);
    bank.close().await;
}

/// A start corrects the bank and dies before it raises the writer's number.
/// A daemon that had lost its connection, and still holds what it read before,
/// reads the bank again before it saves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_writer_that_was_cut_off_reads_the_corrected_bank() {
    let _guard = DB.lock().await;
    let bank = Bank::empty().await;
    let name = "became a list without it";
    let c = CASES.iter().find(|c| c.name == name).unwrap();
    bank.write(c, name).await;
    // Its own start could not correct the bank.
    bank.lay_fuse().await;
    let bank = bank.restart().await;
    let storage = bank.shadow.service.snapshot().storage.unwrap();
    assert!(storage.old_names.is_some());
    assert_eq!(bank.shows("facts", name).await, c.before);

    let sql = "SELECT pg_backend_pid()";
    let pid: i32 = storage.client().query_one(sql, &[]).await.unwrap().get(0);
    let sql = "SELECT pg_terminate_backend($1, 5000)";
    let ended = bank.shadow.side.query_one(sql, &[&pid]).await.unwrap();
    assert!(ended.get::<_, bool>(0));
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !storage.client().is_closed() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the daemon never saw its connection end");

    // The first thing a start writes after the correction's COMMIT.
    bank.shadow
        .exec(
            "CREATE FUNCTION old_names_die() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
             PERFORM pg_terminate_backend(pg_backend_pid()); PERFORM pg_sleep(5); RETURN NEW; \
             END $$; CREATE TRIGGER old_names_die BEFORE INSERT ON relations FOR EACH ROW \
             EXECUTE FUNCTION old_names_die()",
        )
        .await;
    assert!(Storage::open(&bank.dsn).await.is_err());
    bank.shadow
        .exec("DROP FUNCTION old_names_die CASCADE")
        .await;
    assert_eq!(bank.shows("facts", name).await, c.after, "not corrected");

    let gone = json!({"entity": micro(name), "attribute": micro("attribute"), "member": "b"});
    let out = bank.call("memory_set_remove", gone).await;
    assert!(out.get("error").is_none(), "{out}");
    assert_eq!(bank.shows("facts", name).await, ["+a"], "{out}");
    let bank = bank.restart().await;
    assert_eq!(bank.shows("facts", name).await, ["+a"]);
    bank.close().await;
}

/// A bank without old names is not written to at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by startup_ci.py with a disposable PostgreSQL bank and the offline embedder"]
async fn db_a_bank_without_old_names_is_not_written_to() {
    let _guard = DB.lock().await;
    let bank = Bank::empty().await;
    let mut names = BTreeSet::new();
    for c in CASES {
        // The first row of each kind under today's name: no two compete.
        let (_, kind, value, at, confirmed) = c.rows[0];
        bank.row(c.table, c.name, (Today, kind, value, at, confirmed), &[])
            .await;
        bank.write(&Case { rows: &[], ..*c }, c.name).await;
        names.insert(c.name);
    }
    assert_eq!(names.len(), CASES.len());
    let lie = bank.untouched().await;
    let bank = bank.restart().await;
    assert_eq!(bank.untouched().await, lie);
    bank.close().await;
}
