//! Ingest and search through the registered tools. Each test gets a fresh
//! bank and the offline embedder from startup_ci.py.

use crate::store::gate_tests::{Fixture, Who, call, execute, open, try_call};
use serde_json::{Value, json};
use std::path::Path;

async fn documents() -> Fixture {
    // Use the fixture's own scratch directory below the temporary root.
    let root = json!(std::env::temp_dir());
    let yaml = format!(
        "memory:\n  reference:\n    ingest_roots: [{root}]\n    chunk_size: 32\n    chunk_overlap: 0\n"
    );
    open("documents", &yaml).await
}

async fn ingest(f: &Fixture, path: &Path, text: &str, source: Option<&str>) -> Value {
    std::fs::write(path, text).unwrap();
    let args = json!({"path": path, "source": source});
    let answer = Box::pin(call(&f.app, "document_ingest", args)).await;
    assert!(!answer.to_string().contains("pl-store-fixture"));
    answer
}

async fn check_stats(f: &Fixture, documents: usize, chunks: usize) {
    let stats = Box::pin(call(&f.app, "memory_stats", json!({}))).await;
    assert_eq!(stats["reference_document_count"], documents);
    assert_eq!(stats["reference_bank_size"], chunks);
}

/// Compare all the hits, independent of how the fixture breaks score ties.
async fn hits(f: &Fixture) -> Vec<(String, String)> {
    let args = json!({"query": "report", "top_k": 20});
    let answer = Box::pin(call(&f.app, "document_search", args)).await;
    let mut hits: Vec<_> = answer["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["source"].as_str().unwrap().to_owned(),
                v["text"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    hits.sort();
    hits
}

#[tokio::test]
#[ignore]
async fn names_and_headers_do_not_identify_a_document() {
    let f = documents().await;
    let dir = &f.svc.data_dir;
    std::fs::create_dir(dir.join("second")).unwrap();
    let a = dir.join("report.txt");
    let b = dir.join("second/report.txt");
    let header = "Report for ".repeat(10);
    let first = format!("{header}Monday");
    let second = format!("{header}Tuesday");
    ingest(&f, &a, &first, None).await;
    let added = ingest(&f, &b, &second, None).await;
    check_stats(&f, 2, 2).await;
    let source = "report.txt".to_string();
    assert_eq!(
        hits(&f).await,
        [(source.clone(), first), (source.clone(), second.clone())]
    );
    assert_eq!(added["source"], "report.txt");
    assert_eq!(added["chunks_total"], 1);
    assert_eq!(added["chunks_replaced"], 0);
    assert!(added.get("other_sources").is_none());
    assert!(added.get("warning").is_none());
    let changed = ingest(&f, &a, "Friday", Some("report.txt")).await;
    assert_eq!(changed["chunks_replaced"], 1);
    assert_eq!(
        hits(&f).await,
        [(source.clone(), "Friday".into()), (source, second)]
    );
}

#[tokio::test]
#[ignore]
async fn a_scratch_file_keeps_each_label() {
    let f = documents().await;
    let path = f.svc.data_dir.join("scratch.txt");
    ingest(&f, &path, &"a".repeat(150), Some("first")).await;
    let added = ingest(&f, &path, "blue", Some("second")).await;
    assert_eq!(
        added["other_sources"],
        json!([{"source":"first","chunks":2}])
    );
    assert_eq!(added["chunks_replaced"], 0);
    check_stats(&f, 2, 3).await;
    let changed = ingest(&f, &path, "red", Some("first")).await;
    assert_eq!(changed["chunks_replaced"], 2);
    assert_eq!(
        changed["other_sources"],
        json!([{"source":"second","chunks":1}])
    );
    assert_eq!(
        hits(&f).await,
        [
            ("first".into(), "red".into()),
            ("second".into(), "blue".into())
        ]
    );
}

#[tokio::test]
#[ignore]
async fn a_shorter_revision_replaces_only_its_own_chunks() {
    let f = documents().await;
    let path = f.svc.data_dir.join("manual.txt");
    let other = f.svc.data_dir.join("another.txt");
    let old = format!("{}old tail", "o".repeat(256));
    let neighbour = format!("{}kept tail", "o".repeat(256));
    let before = ingest(&f, &path, &old, Some("shared")).await;
    assert_eq!(before["chunks_stored"], 3);
    ingest(&f, &other, &neighbour, Some("shared")).await;
    let f = f.reopen().await;
    let answer = ingest(&f, &path, "new", Some("shared")).await;
    let label = "shared".to_owned();
    assert_eq!(
        hits(&f).await,
        [
            (label.clone(), "kept tail".into()),
            (label.clone(), "new".into()),
            (label.clone(), "o".repeat(128)),
            (label, "o".repeat(128)),
        ]
    );
    assert_eq!(answer["chunks_replaced"], 3);
    assert_eq!(answer["chunks_stored"], 1);
    let again = ingest(&f, &path, "new", Some("shared")).await;
    assert_eq!(again["chunks_replaced"], 1);
    assert_eq!(hits(&f).await.len(), 4);
}

#[tokio::test]
#[ignore]
async fn a_failed_replacement_keeps_the_whole_old_document() {
    let f = documents().await;
    let path = f.svc.data_dir.join("manual.txt");
    ingest(&f, &path, &"a".repeat(300), None).await;
    let before = hits(&f).await;
    assert_eq!(before.len(), 3);
    // Reject the second chunk, after the first write and tail removal.
    execute(
        &f.ready,
        "ALTER TABLE reference_chunks ADD CONSTRAINT reject_second \
         CHECK (chunk_index <> 1 OR text <> 'fail')",
    )
    .await;
    std::fs::write(&path, format!("{}fail", "b".repeat(128))).unwrap();
    let args = json!({"path": path});
    Box::pin(try_call(&f.app, "document_ingest", args, Who::default()))
        .await
        .unwrap_err();
    assert_eq!(hits(&f).await, before);
    execute(
        &f.ready,
        "ALTER TABLE reference_chunks DROP CONSTRAINT reject_second",
    )
    .await;
    let answer = ingest(&f, &path, &format!("{}fail", "b".repeat(128)), None).await;
    assert_eq!(
        hits(&f).await,
        [
            ("manual.txt".into(), "b".repeat(128)),
            ("manual.txt".into(), "fail".into())
        ]
    );
    assert_eq!(answer["chunks_replaced"], 3);
}

#[tokio::test]
#[ignore]
async fn pathless_chunks_survive_and_the_caller_is_warned() {
    let f = documents().await;
    let path = f.svc.data_dir.join("notes.md");
    ingest(&f, &path, "short", None).await;
    // The old notes.md ID and metadata, including the exact same text.
    execute(
        &f.ready,
        "UPDATE reference_chunks SET id = 'b66f887079ab3166414cebd9dc7dbef8', \
         metadata = jsonb_build_object('source', source, 'chunk_index', chunk_index, \
                                      'timestamp', ingested_at)",
    )
    .await;
    check_stats(&f, 1, 1).await;
    let answer = ingest(&f, &path, "short", None).await;
    check_stats(&f, 2, 2).await;
    assert_eq!(hits(&f).await.len(), 2);
    assert_eq!(answer["chunks_replaced"], 0);
    assert_eq!(answer["legacy_chunks"], 1);
    assert!(answer["warning"].as_str().unwrap().contains("source"));
    ingest(&f, &path, "changed", None).await;
    assert_eq!(
        hits(&f).await,
        [
            ("notes.md".into(), "changed".into()),
            ("notes.md".into(), "short".into())
        ]
    );
}

#[tokio::test]
#[ignore]
async fn an_empty_read_warns_and_keeps_the_text() {
    let f = documents().await;
    let path = f.svc.data_dir.join("notes.md");
    ingest(&f, &path, "readable", None).await;
    let answer = ingest(&f, &path, " \n", Some("")).await;
    assert_eq!(hits(&f).await, [("notes.md".into(), "readable".into())]);
    assert_eq!(answer["chunks_stored"], 0);
    assert_eq!(answer["chunks_replaced"], 0);
    assert!(answer["warning"].as_str().unwrap().contains("readable"));
}

#[cfg(unix)]
#[tokio::test]
#[ignore]
async fn a_link_follows_the_target_and_a_move_keeps_the_old_copy() {
    let f = documents().await;
    let file = f.svc.data_dir.join("file.txt");
    let link = f.svc.data_dir.join("link.txt");
    let moved = f.svc.data_dir.join("moved.txt");
    ingest(&f, &file, "one", Some("report")).await;
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let update = ingest(&f, &link, "two", Some("report")).await;
    assert_eq!(hits(&f).await, [("report".into(), "two".into())]);
    assert_eq!(update["chunks_replaced"], 1);
    std::fs::rename(file, &moved).unwrap();
    let added = ingest(&f, &moved, "two", Some("report")).await;
    assert_eq!(added["chunks_replaced"], 0);
    assert_eq!(hits(&f).await.len(), 2);
}
