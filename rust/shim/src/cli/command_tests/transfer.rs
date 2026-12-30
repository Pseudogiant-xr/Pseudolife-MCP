use super::*;
use std::io::{Read, Write};
use std::path::Path;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

fn archive(b: &Bank, version: u32, members: &[(&str, &str)]) {
    let mut zip = ZipWriter::new(File::create(b.home.join("bank.zip")).unwrap());
    zip.start_file("manifest.json", SimpleFileOptions::default())
        .unwrap();
    write!(
        zip,
        r#"{{"format_version":1.0,"schema_version":{version}}}"#
    )
    .unwrap();
    for (table, rows) in members {
        zip.start_file(format!("{table}.jsonl"), SimpleFileOptions::default())
            .unwrap();
        zip.write_all(rows.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

// This test holds an idle observation connection. Only the guard tests
// below omit --force.
fn load(b: &Bank) -> String {
    String::from_utf8(b.run(&["import", "--force", "bank.zip"], 0).stdout).unwrap()
}

/// import-flag-cleared, import-injected-bank-id, import-injected-ext-marker,
/// import-format-float, import-relation-conflict. Metadata belongs either
/// to the archive or to this bank. An existing relation still gets its inverse.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn import_distinguishes_local_and_portable_state() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    b.sql(r#"INSERT INTO meta (key,value) VALUES ('curation_listing_spelling_v2','{"copied":0}'),
             ('coordination_bank_id','"target"') ON CONFLICT (key) DO UPDATE SET value=excluded.value;
             INSERT INTO relations (name,description,created_at) VALUES ('ships','target',1)"#).await;
    archive(
        &b,
        39,
        &[
            (
                "meta",
                r#"{"key":"coordination_bank_id","value":"source"}
{"key":"sampleext_schema_version","value":34}"#,
            ),
            (
                "relations",
                r#"{"name":"ships","description":"source","created_at":2,"inverse_of":"shipped-by"}
{"name":"shipped-by","description":"new","created_at":2}"#,
            ),
        ],
    );
    let report = load(&b);
    assert!(report.lines().any(|l| l.trim() == "relations: 1"));
    b.check(
        "SELECT NOT EXISTS (SELECT FROM meta WHERE key IN
             ('curation_listing_spelling_v2','sampleext_schema_version'))",
    )
    .await;
    b.check("SELECT value #>> '{}' = 'target' FROM meta WHERE key='coordination_bank_id'")
        .await;
    b.check(
        "SELECT description='target' AND inverse_of='shipped-by'
             FROM relations WHERE name='ships'",
    )
    .await;
}

/// import-flag-from-export. A real export replaces the target's spelling flag.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn the_exported_flag_replaces_the_targets() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    b.sql(
        r#"INSERT INTO meta (key,value) VALUES ('curation_listing_spelling_v2','{"copied":2}')
             ON CONFLICT (key) DO UPDATE SET value=excluded.value"#,
    )
    .await;
    b.run(&["export", "--out", "bank.zip"], 0);
    b.sql(r#"UPDATE meta SET value='{"copied":0}' WHERE key='curation_listing_spelling_v2'"#)
        .await;
    load(&b);
    b.check("SELECT value->>'copied' = '2' FROM meta WHERE key='curation_listing_spelling_v2'")
        .await;
}

/// import-huge-int-float, import-nonfinite-floats, import-mixed-columns.
/// Preserve values and distinguish an omitted column from a supplied one.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn numeric_values_survive_different_column_sets() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    archive(
        &b,
        39,
        &[(
            "episodes",
            r#"{"id":"a","title":"large","started_at":18446744073709551616}
{"id":"b","title":"other","started_at":NaN,"ended_at":Infinity,"hint":"kept"}"#,
        )],
    );
    load(&b);
    b.check(
        "SELECT started_at = 18446744073709551616::float8 AND hint IS NULL
             FROM episodes WHERE id='a'",
    )
    .await;
    b.check(
        "SELECT started_at = 'NaN'::float8 AND ended_at = 'Infinity'::float8
             AND hint = 'kept' FROM episodes WHERE id='b'",
    )
    .await;
}

fn traces(b: &Bank, version: u32, invalidations: Option<&str>) {
    let vector = format!("[{}]", vec!["0"; 1024].join(","));
    let entries = format!(
        r#"{{"id":1,"band":"warm","text":"first","ts":1,"embedding":"{vector}","superseded_at":3}}"#
    );
    let mut members = vec![
        ("entries", entries.as_str()),
        (
            "memory_traces",
            r#"{"entity_norm":"rack","attribute_norm":"port","entry_id":1,"created_at":2}"#,
        ),
    ];
    if let Some(rows) = invalidations {
        members.push(("memory_trace_invalidations", rows));
    }
    archive(b, version, &members);
}

/// import-no-v39-backfill. A missing file requires a counted backfill.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn missing_invalidations_are_rebuilt() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    traces(&b, 38, None);
    let report = load(&b);
    assert!(
        report
            .lines()
            .any(|l| l.trim() == "memory_trace_invalidations: 1")
    );
    b.check(
        "SELECT source_entry_id=1 AND invalidated_at=3 AND cause='source_superseded'
             FROM memory_trace_invalidations",
    )
    .await;
}

/// import-empty-v39. An empty file explicitly means there are no invalidations.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn empty_invalidations_stay_empty() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    traces(&b, 39, Some(""));
    load(&b);
    b.check("SELECT count(*)=1 FROM memory_traces").await;
    b.check("SELECT NOT EXISTS (SELECT FROM memory_trace_invalidations)")
        .await;
}

/// import-legacy-entries, import-legacy-with-v39. A newer file in an old
/// archive is authoritative even though the notes predate dream tracking.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn legacy_notes_keep_the_supplied_invalidations() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    traces(
        &b,
        37,
        Some(
            r#"{"entity_norm":"rack","attribute_norm":"port","source_entry_id":1,"invalidated_at":9,"cause":"source_superseded"}"#,
        ),
    );
    load(&b);
    b.check("SELECT dream_state IS NULL FROM entries WHERE id=1")
        .await;
    b.check("SELECT source_entry_id=1 AND invalidated_at=9 FROM memory_trace_invalidations")
        .await;
}

const EPISODE: &str = r#"{"id":"a","title":"incoming","started_at":1}"#;

fn refused(b: &Bank) {
    archive(b, 39, &[("episodes", EPISODE)]);
    let result = b.run(&["import", "bank.zip"], 1);
    assert!(String::from_utf8_lossy(&result.stderr).contains("other connection"));
}

/// import-blank-bank-guard-first. Refusal precedes even schema creation.
#[tokio::test]
#[ignore = "database_tests.py with an empty database"]
async fn busy_blank_target_stays_blank() {
    let b = Bank::new(bank_for_tests::EMPTY).await;
    refused(&b);
    b.check("SELECT NOT EXISTS (SELECT FROM pg_tables WHERE schemaname='public')")
        .await;
}

/// import-other-connection-refused. Even a harmless looking idle reader counts.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn busy_target_stays_unchanged() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    b.sql("INSERT INTO episodes (id,title,started_at) VALUES ('old','keep',1)")
        .await;
    refused(&b);
    b.check("SELECT id='old' AND title='keep' FROM episodes")
        .await;
}

/// import-commit-lost-unknown. The importer loses its own connection at
/// COMMIT and cannot promise either a rollback or a successful import.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn lost_commit_answer_calls_for_inspection() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    b.sql(
        "CREATE FUNCTION disconnect_import() RETURNS trigger LANGUAGE plpgsql AS $$
           BEGIN PERFORM pg_terminate_backend(pg_backend_pid()); RETURN NULL; END $$;
           CREATE CONSTRAINT TRIGGER disconnect_import AFTER INSERT ON episodes
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION disconnect_import()",
    )
    .await;
    archive(&b, 39, &[("episodes", EPISODE)]);
    let out = b.run(&["import", "--force", "bank.zip"], 1);
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(message.contains("may have been committed"));
    assert!(message.contains("inspect the target bank before retrying"));
    assert!(!message.contains("not committed"));
}

fn check_export(path: &Path) {
    let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
    let manifest: Value = serde_json::from_reader(zip.by_name("manifest.json").unwrap()).unwrap();
    let counts = manifest["counts"].as_object().unwrap();
    // Independent of both the exporter and its manifest. Omitting a
    // table from both the counts and the ZIP must still fail this check.
    let portable = [
        "meta",
        "episodes",
        "entries",
        "entry_reinstatement_decisions",
        "entities",
        "entity_aliases",
        "relations",
        "edges",
        "edge_evidence",
        "edge_proposals",
        "entity_proposals",
        "entity_kinds",
        "dismissed_pairs",
        "facts",
        "world_facts",
        "lessons",
        "outcome_signals",
        "communities",
        "entity_communities",
        "memory_traces",
        "memory_trace_invalidations",
        "entity_sources",
        "merge_decisions",
        "chronicle_events",
        "curation_judgments",
        "store_decisions",
        "reference_chunks",
    ];
    assert_eq!(counts.len(), portable.len());
    assert_eq!(zip.len(), portable.len() + 1);
    for table in portable {
        assert!(counts.contains_key(table), "missing {table}");
    }
    for (table, expected) in counts {
        let mut rows = String::new();
        zip.by_name(&format!("{table}.jsonl"))
            .unwrap()
            .read_to_string(&mut rows)
            .unwrap();
        assert_eq!(expected.as_u64().unwrap(), rows.lines().count() as u64);
        if table == "episodes" {
            let row: Value = serde_json::from_str(&rows).unwrap();
            assert_eq!(row["title"], "incoming");
        }
    }
}

/// export-default-out, export-overwrites. The archive goes to the working
/// directory by default and a subsequent explicit export replaces old bytes.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn export_creates_and_replaces_complete_archives() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    archive(&b, 39, &[("episodes", EPISODE)]);
    load(&b);
    // Tokyo is UTC+9 year round. A UTC filename would otherwise pass
    // unnoticed on a runner configured for UTC.
    let local_second = || chrono::Utc::now().timestamp() + 9 * 3600;
    let before = local_second();
    let result = b
        .command(&["export"])
        .env("TZ", "Asia/Tokyo")
        .output()
        .unwrap();
    let after = local_second();
    assert!(result.status.success());
    let file = fs::read_dir(&b.home)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("pseudolife-export-")
        })
        .unwrap();
    let stamp = chrono::NaiveDateTime::parse_from_str(
        file.file_name().unwrap().to_str().unwrap(),
        "pseudolife-export-%Y%m%d-%H%M%S.zip",
    )
    .unwrap();
    assert!((before..=after).contains(&stamp.and_utc().timestamp()));
    check_export(&file);
    fs::write(b.home.join("bank.zip"), b"previous").unwrap();
    b.run(&["export", "--out", "bank.zip"], 0);
    check_export(&b.home.join("bank.zip"));
}

/// export-help-stdout-closed, import-stdout-closed, export-stdout-closed.
/// Close the reader before launch so even the first write sees a broken pipe.
#[tokio::test]
#[ignore = "database_tests.py with a disposable bank"]
async fn output_failure_does_not_undo_a_transfer() {
    let b = Bank::new(bank_for_tests::CURRENT).await;
    let closed = |args: &[&str]| {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let result = b.command(args).stdout(writer).status().unwrap();
        assert_eq!(result.code(), Some(120));
    };
    closed(&["export", "--help"]);
    archive(&b, 39, &[("episodes", EPISODE)]);
    closed(&["import", "--force", "bank.zip"]);
    b.check("SELECT title='incoming' FROM episodes WHERE id='a'")
        .await;
    closed(&["export", "--out", "out.zip"]);
    check_export(&b.home.join("out.zip"));
}
