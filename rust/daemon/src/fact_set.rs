//! `memory_fact_set` over MCP (spec "memory_fact_set over MCP", FS1-FS12).
//! Python: `mcp_server.py:1692-1747`; `service.py` `cortex_write`
//! (3916-4040), `_entity_kind_map` (3903), `_ensure_subject_entity` (1859),
//! `_save_cortex` (3746), `_emit_correction_signal` (4961); the engine is
//! `stores/cortex_write.rs`, the persistence `stores/cortex_sync.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio_postgres::Client;

use crate::dream::run::journal::{Journal, Pending};
use crate::episodes::{self, Caller};
use crate::mcp::dispatch::{ToolCall, ToolError, ToolFn, ToolFuture};
use crate::read::cortex_search::record_to_dict;
use crate::service::{Ready, Service};
use crate::store::py_strip;
use crate::stores::cortex::norm_key;
use crate::stores::cortex_write::{FactWrite, norm_support};

/// The tool-boundary refusal for a set-valued slot (`service.py:4014`).
pub const SET_SLOT_REFUSAL: &str = "slot holds a set; use memory_set_add / memory_set_remove";
pub fn mcp_tools() -> Vec<(&'static str, ToolFn)> {
    vec![("memory_fact_set", mcp_memory_fact_set)]
}

pub(crate) fn internal(e: impl std::fmt::Display) -> ToolError {
    ToolError::Internal(anyhow::anyhow!(e.to_string()))
}

/// Preserve a source error needed by partial journal replay.
pub(crate) fn internal_cause(e: impl Into<anyhow::Error>) -> ToolError {
    ToolError::Internal(e.into())
}

/// Python's save wrapper, retained as a type for partial rollback outcomes.
/// Its display text remains the tool-boundary diagnostic.
#[derive(Debug)]
pub(crate) struct PersistenceError(pub(crate) String);

impl std::fmt::Display for PersistenceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cortex save failed: {}", self.0)
    }
}

impl std::error::Error for PersistenceError {}

/// A label argument of `service.cortex_write` (`authority`,
/// `distortion_tolerance`): Python's `INHERIT` sentinel, or a requested
/// value for `resolve_authority` / `resolve_distortion` (`"auto"` infers
/// from the value, a string is validated, None clears).
pub(crate) enum LabelArg {
    /// Passed by the dream's claim writes for an unlabelled source.
    #[allow(dead_code)]
    Inherit,
    Requested(Option<String>),
}

impl LabelArg {
    fn auto() -> LabelArg {
        LabelArg::Requested(Some("auto".into()))
    }

    /// `resolve_authority(requested, value)` / `resolve_distortion(..)`.
    fn resolve(
        &self,
        value: &str,
        f: fn(Option<&str>, &str) -> Result<crate::labels::Resolved, String>,
    ) -> Result<crate::labels::Resolved, String> {
        match self {
            LabelArg::Inherit => Ok(crate::labels::Resolved::Inherit),
            LabelArg::Requested(r) => f(r.as_deref(), value),
        }
    }
}

/// The arguments of `service.cortex_write` (`service.py:3916-3933`) but
/// `now`, which no caller passes: `memory_fact_set` binds its MCP
/// arguments (`Self::bind`); the dream's claim writes pass `support`,
/// `stance`, both labels, `dream=True`, their pre-image capture
/// (`journal`) and, to park, `provenance` and `force_contend`
/// (`service_dream.py:2106-2208`).
pub(crate) struct CortexWriteArgs {
    pub entity: String,
    pub attribute: String,
    pub value: String,
    pub raw: Map<String, Value>,
    pub confidence: f64,
    pub provenance: Vec<String>,
    /// Who the write speaks for (#2377): `Hand` only from the MCP, REST
    /// and Console bindings, the claim's entry from the dream, a carried
    /// record from a rollback, none otherwise. Never inferred from `dream`.
    pub source: crate::stores::sources::Source,
    /// As passed; `_norm_support` runs in the store.
    pub support: Option<String>,
    pub episode: Option<String>,
    pub freshness_class: String,
    pub force_contend: bool,
    pub stance: Option<String>,
    pub authority: LabelArg,
    pub distortion_tolerance: LabelArg,
    pub dream: bool,
    /// `FactWrite::said_at`: the dream's note's time.
    pub said_at: Option<f64>,
    /// `FactWrite::deliberate`: true only from the MCP and REST bindings.
    pub deliberate: bool,
    pub journal: Option<Journal>,
}

impl CortexWriteArgs {
    /// The Python defaults: confidence 0.7, no provenance or support,
    /// `freshness_class="auto"`, both labels `"auto"`, no stance, neither
    /// `force_contend` nor `dream`.
    pub(crate) fn new(entity: &str, attribute: &str, value: &str) -> CortexWriteArgs {
        CortexWriteArgs {
            entity: entity.into(),
            attribute: attribute.into(),
            value: value.into(),
            raw: Map::new(),
            confidence: 0.7,
            provenance: Vec::new(),
            source: Default::default(),
            support: None,
            episode: None,
            freshness_class: "auto".into(),
            force_contend: false,
            stance: None,
            authority: LabelArg::auto(),
            distortion_tolerance: LabelArg::auto(),
            dream: false,
            said_at: None,
            deliberate: false,
            journal: None,
        }
    }

    /// The arguments `mcp_server.memory_fact_set` passes: `origin or
    /// "agent"`, confidence 0.8 by default, the episode, the class and both
    /// labels as strings; the rest stay neutral.
    fn bind(a: &Map<String, Value>) -> CortexWriteArgs {
        let text = |k: &str, d: &str| a.get(k).and_then(Value::as_str).unwrap_or(d).to_string();
        let mut w = CortexWriteArgs::new(
            &text("entity", ""),
            &text("attribute", ""),
            &text("value", ""),
        );
        w.support = Some(text("origin", "agent"));
        w.confidence = a
            .get("confidence")
            .and_then(crate::mcp::binding::float_arg)
            .unwrap_or(0.8);
        w.episode = a.get("episode").and_then(Value::as_str).map(str::to_string);
        w.freshness_class = text("freshness_class", "auto");
        w.authority = LabelArg::Requested(Some(text("authority", "auto")));
        w.distortion_tolerance = LabelArg::Requested(Some(text("distortion_tolerance", "auto")));
        w.source = crate::stores::sources::Source::Hand;
        w.deliberate = true;
        w
    }
}

fn mcp_memory_fact_set<'a>(app: &'a crate::http::App, call: ToolCall<'a>) -> ToolFuture<'a> {
    Box::pin(async move {
        let svc = app.service.clone();
        let ready = svc.ensure_init().await.map_err(internal)?;
        let caller = Caller {
            header_session: call.ident.header_session.clone(),
            transport_session: call.ident.transport_session.clone(),
        };
        let writer = call.ident.writer.clone();
        let args = CortexWriteArgs::bind(call.args);
        let sent = args.value.clone();
        // Python's body runs on a worker thread a disconnecting client cannot
        // stop; an admitted write runs to completion in its own task.
        let r2 = ready.clone();
        let mut answer = ready
            .writes
            .spawn(async move { cortex_write(&svc, &r2, &caller, writer, args).await })
            .await
            .map_err(internal_cause)??;
        trim_echo(&mut answer, &sent);
        Ok(answer)
    })
}

/// The most of a value `memory_fact_set` echoes back (#2392): long enough to
/// recognise the text, short next to the multi-kilobyte session handoffs
/// the plugin asks sessions to keep current.
const ECHO_MAX_BYTES: usize = 200;

/// `memory_fact_set`'s answer without echoing long values back in full
/// (#2392): the value the caller just sent, and the previous value it
/// replaced (`supersedes_value`, also on a `contested` answer's `current`),
/// are cut to [`ECHO_MAX_BYTES`] with `…` and their full length in bytes as
/// `<field>_bytes`; `memory_history` still returns them whole. A
/// `contested` answer keeps both competing values whole, since the caller
/// acts on their difference, and a value that is not what was sent (a
/// `confirmed` near-duplicate keeps the stored one) is kept whole too. REST
/// and the dream's writes call `cortex_write` and keep the full record.
fn trim_echo(answer: &mut Value, sent: &str) {
    let Some(map) = answer.as_object_mut() else {
        return;
    };
    let contested = map.get("action").and_then(Value::as_str) == Some("contested");
    if !contested && map.get("value").and_then(Value::as_str) == Some(sent) {
        shorten(map, "value");
    }
    for field in ["supersedes_value", "superseded_by_value"] {
        shorten(map, field);
    }
    if let Some(current) = map.get_mut("current").and_then(Value::as_object_mut) {
        for field in ["supersedes_value", "superseded_by_value"] {
            shorten(current, field);
        }
    }
}

/// `map[field]` cut to [`ECHO_MAX_BYTES`] on a character boundary, with its
/// full length beside it, when it is a longer string.
fn shorten(map: &mut Map<String, Value>, field: &str) {
    let Some(text) = map.get(field).and_then(Value::as_str) else {
        return;
    };
    if text.len() <= ECHO_MAX_BYTES {
        return;
    }
    let mut end = ECHO_MAX_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let (short, bytes) = (format!("{}…", &text[..end]), text.len());
    map.insert(field.into(), json!(short));
    map.insert(format!("{field}_bytes"), json!(bytes));
}

/// `_entity_kind_map().get(_norm_key(entity))`: `entity_kinds` is read once
/// and cached for the process (`service.py:3903-3914`).
pub(crate) async fn entity_kind(
    ws: &mut episodes::WriteState,
    db: &Client,
    entity: &str,
) -> Result<Option<String>, ToolError> {
    if ws.entity_kinds.is_none() {
        let rows = crate::txn::with_client(db, |db| {
            db.query("SELECT entity_norm, kind FROM entity_kinds", &[])
        })
        .await
        .map_err(internal_cause)?;
        let map: HashMap<String, String> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
        ws.entity_kinds = Some(map);
    }
    Ok(ws
        .entity_kinds
        .as_ref()
        .and_then(|m| m.get(&norm_key(entity)).cloned()))
}

/// Admits one write-side embedding at a time to the blocking pool. The
/// embedder runs one forward pass at a time anyway (its own mutex); without
/// this gate a burst of writes, which no longer queue on the write lock
/// before embedding, would each park a blocking-pool thread on that mutex,
/// and a search ranking under the write lock needs a free one.
static WRITE_EMBEDS: std::sync::LazyLock<tokio::sync::Semaphore> =
    std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(1));

/// A permit from [`WRITE_EMBEDS`], held across one write-side embedding.
pub(crate) async fn admit_write_embed() -> tokio::sync::SemaphorePermit<'static> {
    WRITE_EMBEDS
        .acquire()
        .await
        .expect("the write embedding gate is never closed")
}

/// A write-side embedding computed before the write lock, through the gate.
pub(crate) async fn embed(ready: &Ready, text: String) -> Result<Arc<[f32]>, ToolError> {
    let _admitted = admit_write_embed().await;
    embed_now(ready.embedder.clone(), text).await
}

/// A write-side embedding for a caller that already holds the write lock
/// (a curation snapshot restore, the dream's slot resolution when the slot
/// vanished since its first look). It skips the gate: the gate admits
/// waiting writers first come, first served, so a lock holder queued there
/// would keep the lock through every queued writer's forward pass. Only one
/// task holds the lock, so this parks at most one more blocking-pool thread
/// on the model.
pub(crate) async fn embed_held(ready: &Ready, text: String) -> Result<Arc<[f32]>, ToolError> {
    embed_now(ready.embedder.clone(), text).await
}

async fn embed_now(
    embedder: Arc<crate::embed::Embedder>,
    text: String,
) -> Result<Arc<[f32]>, ToolError> {
    let row = tokio::task::spawn_blocking(move || embedder.embed(&text))
        .await
        .map_err(internal_cause)?
        .map_err(internal_cause)?;
    Ok(Arc::from(row))
}

/// Settles a write's source (`stores::sources::settle`) against the
/// entries PostgreSQL holds now. The caller holds the write lock, which
/// every forget holds from its first read to its last write, so an entry
/// a forget removed is gone here and one it did not is not (#2377): a
/// token read before the lock is never stamped for an entry forgotten
/// since. Only a source naming entries (a dream claim, a rollback carry)
/// reads anything.
pub(crate) async fn settle_source(
    ready: &Ready,
    ws: &crate::episodes::WriteState,
    source: crate::stores::sources::Source,
) -> Result<crate::stores::sources::Settled, ToolError> {
    use crate::stores::sources::{entries_named, settle};
    let ids = entries_named(&source);
    let states = entry_states(ready, ws, ids).await?;
    Ok(settle(source, |id| state_of(&states, ws, id)))
}

/// One entry's state from [`entry_states`]: an entry a forget in this
/// process deleted, or retired as a digest (whose row stays, superseded),
/// is forgotten; otherwise absent from PostgreSQL is gone (the capacity
/// limit dropped it).
pub(crate) fn state_of(
    states: &HashMap<i64, crate::stores::sources::EntryState>,
    ws: &crate::episodes::WriteState,
    id: i64,
) -> crate::stores::sources::EntryState {
    use crate::stores::sources::EntryState;
    if ws.forgotten_entries.contains(&id) {
        return EntryState::Forgotten;
    }
    states.get(&id).copied().unwrap_or(EntryState::Gone)
}

/// What PostgreSQL holds now of each of `ids`, the caller holding the
/// write lock (`_ws`, its guard): live, superseded or retired by a forget.
/// An entry absent from
/// the map is no longer in the bank ([`state_of`]). No query for no ids.
pub(crate) async fn entry_states(
    ready: &Ready,
    _ws: &crate::episodes::WriteState,
    ids: Vec<i64>,
) -> Result<HashMap<i64, crate::stores::sources::EntryState>, ToolError> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    crate::txn::with_client(ready.storage.client(), |c| async move {
        read_entry_states(c, &ids).await
    })
    .await
    .map_err(internal)
}

/// Read on the caller's connection so a dream can check the inputs in
/// its write transaction. A forget leaves a digest row behind. Its
/// retirement survives a lost COMMIT answer and an empty in-memory set.
pub(crate) async fn read_entry_states(
    c: &tokio_postgres::Client,
    ids: &[i64],
) -> Result<HashMap<i64, crate::stores::sources::EntryState>, tokio_postgres::Error> {
    use crate::stores::sources::EntryState;
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = c.query(
        "SELECT id, superseded_at IS NOT NULL, \
                source = 'digest' AND COALESCE(superseded_by_text, '') ~ '^forgotten source entry [0-9]+$' \
         FROM entries WHERE id = ANY($1) FOR SHARE",
        &[&ids],
    ).await?;
    Ok(rows
        .iter()
        .map(|r| {
            let superseded: bool = r.get(1);
            let retired_digest: bool = r.get(2);
            let state = if superseded && retired_digest {
                EntryState::Forgotten
            } else if superseded {
                EntryState::Superseded
            } else {
                EntryState::Live
            };
            (r.get::<_, i64>(0), state)
        })
        .collect())
}

/// The answer of a dream write whose note a forget removed before the
/// write lock was taken: nothing was written (the pass counts it).
pub(crate) fn source_forgotten(
    entity: &str,
    attribute: &str,
    value: &str,
    entry: Option<i64>,
) -> Value {
    json!({
        "action": "source_forgotten",
        "entity": entity,
        "attribute": attribute,
        "value": value,
        "source_entry_id": entry,
    })
}

/// `service.cortex_write` (`service.py:3916-4040`): the label resolution and
/// both embeddings (which depend on the arguments alone) before the write
/// lock, then under it (the Python service lock) from the freshness lookup
/// to the answer: the class, the writer
/// and episode stamps, an HLC tick, the store write, the entity mint, the
/// per-slot save and, for a direct user supersede (never a dream write),
/// the correction signal. A set-valued slot answers `ToolError::Invalid`
/// with `SET_SLOT_REFUSAL`. `memory_fact_set` calls it with the neutral
/// inputs; the dream's claim writes call it with theirs.
pub(crate) async fn cortex_write(
    svc: &Service,
    ready: &Arc<Ready>,
    caller: &Caller,
    writer: String,
    mut a: CortexWriteArgs,
) -> Result<Value, ToolError> {
    let authority = a
        .authority
        .resolve(&a.value, crate::labels::resolve_authority)
        .map_err(ToolError::Invalid)?;
    let distortion = a
        .distortion_tolerance
        .resolve(&a.value, crate::labels::resolve_distortion)
        .map_err(ToolError::Invalid)?;
    let db = ready.storage.client();
    let stance = a.stance.as_deref().unwrap_or("");
    let others = [("value", a.value.as_str()), ("stance", stance)];
    crate::storable::slot(db, &a.entity, &a.attribute, &others).await?;
    a.confidence = crate::storable::confidence(a.confidence)?;
    // Both embeddings depend on the arguments alone, so they are computed
    // before the write lock: searches and other writes no longer wait out
    // two forward passes behind it.
    let display = |key: &str, fallback: &str| {
        a.raw
            .get(key)
            .map(crate::pyjson::py_str)
            .unwrap_or_else(|| fallback.to_string())
    };
    let entity_text = display("entity", &a.entity);
    let attribute_text = display("attribute", &a.attribute);
    let value_text = display("value", &a.value);
    let claim = py_strip(&format!("{entity_text} {attribute_text} {value_text}")).to_string();
    let embedding = embed(ready, claim).await?;
    let slot_text = py_strip(&format!("{entity_text} {attribute_text}")).to_string();
    let slot_embedding = embed(ready, slot_text).await?;
    let mut ws = ready.write.lock().await;
    ready.still_connected().map_err(internal)?;
    let source = match settle_source(ready, &ws, a.source.clone()).await? {
        crate::stores::sources::Settled::Write(s) => s,
        crate::stores::sources::Settled::Forgotten(id) => {
            return Ok(source_forgotten(&a.entity, &a.attribute, &a.value, id));
        }
    };
    let freshness_class = if a.freshness_class == "auto" {
        let kind = entity_kind(&mut ws, db, &a.entity).await?;
        crate::freshness::resolve_class(kind.as_deref(), &norm_key(&a.attribute)).to_string()
    } else {
        a.freshness_class.clone()
    };
    let mut session = ws.resolve_session(caller).map_err(ToolError::Invalid)?;
    let resolved = ws.resolve_handle(db, a.episode.as_deref()).await;
    let warning = (a.episode.as_deref().is_some_and(|e| !e.is_empty()) && resolved.is_none())
        .then(|| ws.handle_warning(a.episode.as_deref(), caller));
    if let Some((_, key)) = &resolved
        && caller.header_session.as_deref().is_none_or(str::is_empty)
    {
        session = key.clone();
    }
    // Ticked before the write, so a refused write still advances the clock.
    let hlc = ready.tick_hlc();
    let w = FactWrite {
        entity: &a.entity,
        attribute: &a.attribute,
        value: &a.value,
        raw: a.raw.clone(),
        embedding,
        slot_embedding: Some(slot_embedding),
        confidence: a.confidence,
        support: norm_support(a.support.as_deref()),
        now: episodes::now(),
        hlc,
        writer_id: Some(writer),
        session_id: session.clone(),
        freshness_class,
        authority,
        distortion_tolerance: distortion,
        provenance: a.provenance.clone(),
        source,
        stance: a.stance.clone(),
        force_contend: a.force_contend,
        dream: a.dream,
        said_at: a.said_at,
        deliberate: a.deliberate,
    };
    let (outcome, pending) = Pending::apply(ready, a.journal.as_ref(), |s| s.write_fact(&w))?;
    let outcome = outcome.map_err(|_| ToolError::Invalid(SET_SLOT_REFUSAL.into()))?;
    let index = Pending::resident_index(&pending, ready, outcome.record);
    if !crate::mutants::active("mcp-fact-set-no-entity-mint") {
        ensure_subject_entity(db, &a.entity)
            .await
            .map_err(internal_cause)?;
    }
    Pending::save(pending, svc, ready, outcome.action, w.now).await?;
    let snap = ready.cortex.snapshot();
    let record = &snap.records[index];
    // A handoff rewrite is the session's own progress, not a correction.
    if outcome.action == "superseded"
        && !a.dream
        && !record.is_session_handoff()
        && py_strip(a.support.as_deref().unwrap_or("")).to_lowercase() == "user"
        && !crate::mutants::active("mcp-fact-set-no-correction-signal")
    {
        let episode_id = match &resolved {
            Some((id, _)) => Some(id.clone()),
            None => ws
                .log
                .open_leaf_for(session.as_deref().filter(|s| !s.is_empty()))
                .map(|i| ws.log.episodes[i].id.clone()),
        };
        let old = record.supersedes_value.as_deref().unwrap_or("None");
        emit_correction_signal(svc, db, &a.entity, &a.attribute, old, &a.value, episode_id).await;
    }
    let policy = &svc.config.memory.search.stale_policy;
    let now = episodes::now();
    let mut out = Map::new();
    out.insert("action".into(), json!(outcome.action));
    out.extend(record_to_dict(record, policy, now));
    if outcome.action == "contested" {
        let current = snap
            .lookup(&a.entity, &a.attribute)
            .map_or(Value::Null, |c| {
                Value::Object(record_to_dict(c, policy, now))
            });
        out.insert("current".into(), current);
    }
    if let Some(note) = replaced_note(&a, outcome.action, record, w.now) {
        out.insert("note".into(), json!(note));
    }
    if let Some(warning) = warning {
        out.insert("episode_warning".into(), json!(warning));
    }
    Ok(Value::Object(out))
}

/// The note of a write that parked in the place of another parked value.
pub(crate) const PUSHED_OUT: &str = "Parked. A slot holds one parked value, so this one took the \
                                     place of another: supersedes_value, kept in memory_history.";

/// What a deliberate write replaced that its caller may not have meant to:
/// a longer value it shares most of its words with, or another parked value.
/// Both stay in the history, and `supersedes_value` names them.
fn replaced_note(
    a: &CortexWriteArgs,
    action: &str,
    record: &crate::stores::cortex::CortexRecord,
    now: f64,
) -> Option<&'static str> {
    let old = record
        .supersedes_value
        .as_deref()
        .filter(|_| a.deliberate)?;
    match action {
        "superseded"
            if !record.is_session_handoff()
                && crate::stores::cortex_write::is_compression_echo(&a.value, old) =>
        {
            Some(
                "This value replaced a longer one that shares most of its words. If you only \
                 meant to confirm the longer one, write it again: supersedes_value, whole in \
                 memory_history.",
            )
        }
        // A contender parked before and confirmed now keeps the link of the
        // write that parked it.
        "contested" if record.asserted_at == now => Some(PUSHED_OUT),
        _ => None,
    }
}

/// `_ensure_subject_entity` (`service.py:1859`): mint the subject's graph
/// node unless its name is junk-shaped or it already resolves. Return a
/// newly minted id so auto-promotion can propose write-time deduplication.
pub(crate) async fn ensure_subject_entity(
    db: &Client,
    entity: &str,
) -> anyhow::Result<Option<i64>> {
    // A session's handoff entity is a slot key, not a subject: no node, so
    // no graph view, review queue or deep dream ever sees it.
    if crate::junk_names::junk_name_reason(entity).is_some()
        || crate::session_handoff::is_handoff_entity(entity)
    {
        return Ok(None);
    }
    let n = crate::storage::graph::norm_name(entity);
    if n.is_empty() {
        return Ok(None);
    }
    if crate::storage::graph::find_entity(db, &n).await?.is_null() {
        return crate::storage::graph::ensure_entity(db, &n, Some(py_strip(entity)), None)
            .await
            .map(Some);
    }
    Ok(None)
}

/// Save the slot copy and its audit together, adding the undo row for a
/// dream in that transaction. Callers hold the write lock and have saved
/// earlier edits before this copy can publish their audit entries.
pub(crate) async fn save_copy(
    svc: &Service,
    ready: &Ready,
    copy: &mut crate::stores::cortex_rollback::SlotCopy,
    journal: Option<Journal>,
) -> Result<(), ToolError> {
    let db = ready.storage.client();
    let fail = |e| crate::fact_set::not_saved(svc, e);
    let slots = &copy.store.dirty_slots;
    let linked = crate::stores::cortex_sync::linked_rows(db, &copy.store, slots)
        .await
        .map_err(fail)?;
    let log = copy
        .store
        .meta_dirty
        .then(|| ready.cortex.snapshot().log_with(&copy.store));
    let ids = crate::txn::run(db, |c| {
        let linked = &linked;
        async move {
            let ids = crate::stores::cortex_sync::replace_slot_rows(c, slots, linked).await?;
            if let Some(log) = log {
                crate::stores::cortex_sync::save_log(c, &log).await?;
            }
            if let Some(journal) = journal {
                journal.insert(c).await?;
            }
            Ok::<_, anyhow::Error>(ids)
        }
    })
    .await
    .map_err(fail)?;
    drop(linked);
    for (i, id) in ids {
        copy.store.records[i].id = id;
    }
    Ok(())
}

/// The slot half of [`save_cortex`]: rewrite every dirty slot (or only
/// those of them in `only`), then clear the marks of the slots written and
/// record their new row ids. A failure keeps every mark, so the next save
/// retries.
pub(crate) async fn save_slots(
    ready: &Ready,
    only: Option<&std::collections::BTreeSet<crate::stores::cortex::SlotKey>>,
) -> anyhow::Result<()> {
    let snap = ready.cortex.snapshot();
    let slots: std::collections::BTreeSet<_> = match only {
        Some(only) => snap.dirty_slots.intersection(only).cloned().collect(),
        None => snap.dirty_slots.clone(),
    };
    if slots.is_empty() {
        return Ok(());
    }
    let rows = crate::stores::cortex_sync::sync_slots(ready.storage.client(), &snap, slots).await;
    drop(snap);
    let synced = rows?;
    ready.cortex.write(|s| {
        for key in &synced.slots {
            s.dirty_slots.remove(key);
        }
        for &(i, id) in &synced.ids {
            s.records[i].id = id;
        }
    });
    Ok(())
}

/// `_save_cortex` (`service.py:3746`): the per-slot sync. A failure counts
/// in `persist_errors` and surfaces as an internal error (Python's
/// `PersistenceError`); marks persisted before it are cleared, the rest kept.
pub(crate) async fn save_cortex(svc: &Service, ready: &Ready) -> Result<(), ToolError> {
    let db = ready.storage.client();
    let fail = |e| not_saved(svc, e);
    save_slots(ready, None).await.map_err(fail)?;
    let snap = ready.cortex.snapshot();
    let meta = crate::stores::cortex_sync::sync_meta(db, &snap).await;
    drop(snap);
    if meta.map_err(fail)? {
        ready.cortex.write(|s| s.meta_dirty = false);
    }
    Ok(())
}

/// A failed cortex save: counted, logged, and surfaced as Python's
/// `PersistenceError` with the database's own words.
pub(crate) fn not_saved(svc: &Service, e: anyhow::Error) -> ToolError {
    svc.persist_errors
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    eprintln!("Cortex save failed (NOT durably persisted): {e:#}");
    let message = e
        .chain()
        .find_map(|cause| {
            cause
                .downcast_ref::<tokio_postgres::Error>()
                .and_then(tokio_postgres::Error::as_db_error)
                .map(|db| {
                    let mut text = db.message().to_string();
                    if let Some(detail) = db.detail() {
                        text.push_str(&format!("\nDETAIL:  {detail}"));
                    }
                    if let Some(context) = db.where_() {
                        text.push_str(&format!("\nCONTEXT:  {context}"));
                    }
                    text
                })
        })
        .unwrap_or_else(|| format!("{e:#}"));
    internal_cause(PersistenceError(message))
}

/// `_emit_correction_signal` (`service.py:4961`): with lessons enabled, one
/// `outcome_signals` row in its own transaction; a failure is logged and
/// swallowed.
async fn emit_correction_signal(
    svc: &Service,
    db: &Client,
    entity: &str,
    attribute: &str,
    old: &str,
    new: &str,
    episode_id: Option<String>,
) {
    if !svc.config.memory.lessons_enabled {
        return;
    }
    let detail = format!("{attribute}: {old} \u{2192} {new}");
    let (detail, episode_id) = (&detail, &episode_id);
    let res = crate::txn::run(db, |c| async move {
        c.execute(
            "INSERT INTO outcome_signals (task, outcome, about, detail, polarity, origin, \
             episode_id, created_at) VALUES ($1, 'correction', $1, $2, NULL, 'action', $3, $4)",
            &[&entity, detail, episode_id, &episodes::now()],
        )
        .await
    })
    .await;
    if let Err(e) = res {
        eprintln!("correction signal emit failed: {e}");
    }
}

#[cfg(test)]
#[path = "fact_set_echo_tests.rs"]
mod echo_tests;

#[cfg(test)]
#[path = "fact_set_deliberate_tests.rs"]
mod deliberate_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mcp_binding_passes_the_neutral_dream_inputs() {
        let a = CortexWriteArgs::bind(
            json!({"entity": "db", "attribute": "host", "value": "a", "confidence": 0.6})
                .as_object()
                .unwrap(),
        );
        assert_eq!(a.support.as_deref(), Some("agent"));
        assert_eq!(a.confidence, 0.6);
        assert!(a.provenance.is_empty() && a.stance.is_none());
        assert!(!a.force_contend && !a.dream);
        assert!(a.deliberate);
        assert_eq!(a.freshness_class, "auto");
        for label in [&a.authority, &a.distortion_tolerance] {
            assert!(matches!(label, LabelArg::Requested(Some(v)) if v == "auto"));
        }
        let d = CortexWriteArgs::new("db", "host", "a");
        assert_eq!((d.confidence, d.support), (0.7, None));
        // A deliberate write (#2377): the hand mark, which no other caller
        // of `CortexWriteArgs::new` (the dream, a rollback replay) gets.
        assert_eq!(a.source, crate::stores::sources::Source::Hand);
        assert_eq!(d.source, crate::stores::sources::Source::None);
    }

    /// A forget's deleted entries and retired digests are forgotten
    /// whatever PostgreSQL still holds of them (a retired digest's row
    /// stays, superseded); any other absent entry is gone.
    #[test]
    fn an_entry_the_forget_removed_or_retired_is_forgotten_whatever_its_row_says() {
        use crate::stores::sources::EntryState;
        let states = HashMap::from([(7, EntryState::Superseded), (8, EntryState::Live)]);
        let mut ws = crate::episodes::WriteState::default();
        ws.forgotten_entries.extend([7, 9]);
        assert_eq!(state_of(&states, &ws, 7), EntryState::Forgotten);
        assert_eq!(state_of(&states, &ws, 9), EntryState::Forgotten);
        assert_eq!(state_of(&states, &ws, 8), EntryState::Live);
        assert_eq!(state_of(&states, &ws, 10), EntryState::Gone);
        ws.forgotten_entries.clear();
        assert_eq!(state_of(&states, &ws, 7), EntryState::Superseded);
    }

    /// #2392: a long value written over a long value answers with the
    /// action, the slot and both lengths in a bounded answer; short values
    /// and a contested answer's competing values come back whole.
    #[test]
    fn a_long_rewrite_answers_its_kind_and_lengths_not_the_text() {
        let long = |c: &str| c.repeat(3_500);
        let (new, old) = (long("n"), long("o"));
        let mut answer = json!({
            "action": "superseded", "entity": "session:ab", "attribute": "handoff",
            "value": new, "supersedes_value": old, "superseded_by_value": null,
        });
        trim_echo(&mut answer, &new);
        assert!(answer.to_string().len() < 700, "{answer}");
        assert_eq!(answer["action"], "superseded");
        assert_eq!(
            (&answer["entity"], &answer["attribute"]),
            (&json!("session:ab"), &json!("handoff"))
        );
        assert_eq!(answer["value_bytes"], 3_500);
        assert_eq!(answer["supersedes_value_bytes"], 3_500);
        assert_eq!(answer["value"], format!("{}…", "n".repeat(ECHO_MAX_BYTES)));
        assert!(answer["superseded_by_value"].is_null());
        assert!(answer.get("superseded_by_value_bytes").is_none());

        // A cut never splits a character: byte 200 falls inside the first
        // "é", so the cut steps back to the 199 bytes before it.
        let wide = format!("{}{}", "a".repeat(ECHO_MAX_BYTES - 1), "é".repeat(100));
        let mut answer = json!({"action": "inserted", "value": wide});
        trim_echo(&mut answer, &wide);
        assert_eq!(
            answer["value"],
            format!("{}…", "a".repeat(ECHO_MAX_BYTES - 1))
        );
        assert_eq!(answer["value_bytes"], ECHO_MAX_BYTES - 1 + 200);

        // A verbatim rewrite the bank confirms is the value sent: cut too.
        let same = long("s");
        let mut answer = json!({"action": "confirmed", "value": same});
        trim_echo(&mut answer, &same);
        assert_eq!(answer["value_bytes"], 3_500);

        // Near-miss: values at the bound, and a stored value that is not the
        // one sent, come back whole with no lengths.
        let edge = "x".repeat(ECHO_MAX_BYTES);
        let kept = long("k");
        let mut answer = json!({"action": "confirmed", "value": kept, "supersedes_value": edge});
        trim_echo(&mut answer, &long("s"));
        assert_eq!(answer["value"], json!(kept));
        assert_eq!(answer["supersedes_value"], json!(edge));
        assert!(
            answer.get("value_bytes").is_none() && answer.get("supersedes_value_bytes").is_none()
        );
    }

    /// #2392: a contested answer still shows both values whole, the parked
    /// one and the current winner, so the caller can tell them apart even
    /// when they share a long prefix.
    #[test]
    fn a_contested_answer_keeps_both_values_whole() {
        let shared = "h".repeat(3_000);
        let (mine, theirs) = (format!("{shared} mine"), format!("{shared} theirs"));
        let mut answer = json!({
            "action": "contested", "value": mine, "supersedes_value": null,
            "current": {"value": theirs, "supersedes_value": "o".repeat(3_000)},
        });
        trim_echo(&mut answer, &mine);
        assert_eq!(answer["value"], json!(mine));
        assert_eq!(answer["current"]["value"], json!(theirs));
        assert_eq!(answer["current"]["supersedes_value_bytes"], 3_000);
    }

    #[test]
    fn label_args_resolve_like_python() {
        use crate::labels::{Resolved, resolve_authority};
        let r = |l: LabelArg, v: &str| l.resolve(v, resolve_authority);
        assert_eq!(r(LabelArg::Inherit, "you must").unwrap(), Resolved::Inherit);
        assert_eq!(
            r(LabelArg::Requested(None), "x").unwrap(),
            Resolved::Set(None)
        );
        assert_eq!(
            r(LabelArg::Requested(Some(" Quoted ".into())), "x").unwrap(),
            Resolved::Set(Some("quoted".into()))
        );
        assert!(r(LabelArg::Requested(Some("loud".into())), "x").is_err());
    }
}
