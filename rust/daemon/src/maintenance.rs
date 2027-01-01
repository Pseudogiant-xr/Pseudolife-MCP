//! Sweep maintenance policy (`memory/compaction.py`, `storage/postgres.py`).

use std::collections::{HashMap, HashSet};
use tokio_postgres::Client;

pub struct CompactRecord<'a> {
    pub entity_norm: &'a str,
    pub attribute_norm: &'a str,
    pub status: &'a str,
    pub superseded_at: Option<f64>,
    pub asserted_at: f64,
}

/// `compact_store`'s purge (`memory/compaction.py:24-64`) over one store's
/// records: removes [`compaction_victims`] and returns the slots it purged,
/// which the store marks dirty (its slot rewrite is the delete path, as in
/// Python: no separate SQL). The caller rebuilds its indexes.
pub fn compact_records<T>(
    records: &mut Vec<T>,
    view: impl for<'a> Fn(&'a T) -> CompactRecord<'a>,
    keep: i64,
    min_age_days: f64,
    now: f64,
) -> std::collections::BTreeSet<(String, String)> {
    compact_records_sparing(records, view, keep, min_age_days, now, |_| false)
}

/// [`compact_records`], keeping every victim `spared` names: the cortex
/// spares the history a dream rollback can still restore from (#2377).
pub fn compact_records_sparing<T>(
    records: &mut Vec<T>,
    view: impl for<'a> Fn(&'a T) -> CompactRecord<'a>,
    keep: i64,
    min_age_days: f64,
    now: f64,
    spared: impl Fn(&T) -> bool,
) -> std::collections::BTreeSet<(String, String)> {
    let victims: HashSet<usize> = {
        let views: Vec<CompactRecord<'_>> = records.iter().map(&view).collect();
        compaction_victims(&views, keep, min_age_days, now)
            .into_iter()
            .filter(|&i| !spared(&records[i]))
            .collect()
    };
    let mut purged = std::collections::BTreeSet::new();
    for &i in &victims {
        let r = view(&records[i]);
        purged.insert((r.entity_norm.to_string(), r.attribute_norm.to_string()));
    }
    let mut i = 0;
    records.retain(|_| {
        let keep = !victims.contains(&i);
        i += 1;
        keep
    });
    purged
}

/// Returns resident ordinals to remove. The canonical-store owner rebuilds
/// its current index, marks affected slots dirty and persists through its
/// existing slot-rewrite API; direct DELETE would lose Python's row-ID and
/// sequence behavior.
pub fn compaction_victims(
    records: &[CompactRecord<'_>],
    keep: i64,
    min_age_days: f64,
    now: f64,
) -> Vec<usize> {
    let cutoff = now - min_age_days.max(0.0) * 86400.0;
    type Slot<'a> = (&'a str, &'a str);
    type SortKey = (f64, f64, usize);
    let mut pools: HashMap<Slot<'_>, Vec<SortKey>> = HashMap::new();
    for (i, record) in records.iter().enumerate() {
        if crate::mutants::active("compact-skip-removed") && record.status == "removed" {
            continue;
        }
        if matches!(record.status, "superseded" | "retired" | "removed") {
            pools
                .entry((record.entity_norm, record.attribute_norm))
                .or_default()
                .push((record.superseded_at.unwrap_or(0.0), record.asserted_at, i));
        }
    }
    let mut victims = HashSet::new();
    for pool in pools.values_mut() {
        pool.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| b.1.total_cmp(&a.1))
                .then_with(|| {
                    if crate::mutants::active("compact-reverse-ordinal") {
                        a.2.cmp(&b.2)
                    } else {
                        b.2.cmp(&a.2)
                    }
                })
        });
        for (sup, _, i) in pool.iter().skip(keep.max(0) as usize) {
            if *sup < cutoff {
                victims.insert(*i);
            }
        }
    }
    (0..records.len()).filter(|i| victims.contains(i)).collect()
}

/// Fence and recover the leased writer before the atomic journal prune.
pub async fn prune_runs(client: &Client, keep: i64, now: f64) -> Result<u64, String> {
    crate::txn::run(client, |client| async move {
        let cutoff = if crate::mutants::active("runs-no-stale-failure") { f64::MIN } else { now - 86400.0 };
        client.execute("UPDATE dream_runs SET status='failed' WHERE status='running' AND started_at < $1 AND NOT (tallies ? 'undone')", &[&cutoff]).await?;
        // A run whose undo has begun keeps its journal until that is finished (#2721).
        client.execute("DELETE FROM dream_runs WHERE id NOT IN (SELECT id FROM dream_runs ORDER BY id DESC LIMIT $1) AND NOT (tallies ? 'undone') AND status <> 'running'", &[&keep.max(0)]).await
    }).await.map_err(|e: tokio_postgres::Error| e.to_string())
}

/// Each DELETE is a separate PostgreSQL transaction, like the oracle.
pub async fn prune_retrieval(client: &Client, cutoff: f64) -> Result<u64, String> {
    crate::txn::with_client(client, |client| async move {
        let cutoff = if crate::mutants::active("retrieval-no-prune") {
            f64::MIN
        } else {
            cutoff
        };
        if crate::mutants::active("retrieval-rewrite-expired") {
            client
                .execute(
                    "UPDATE retrieval_events SET created_at=$1 WHERE created_at < $2",
                    &[&(cutoff + 1.0), &cutoff],
                )
                .await?;
        }
        if crate::mutants::active("retrieval-sequence-advance") {
            client
                .query_one("SELECT nextval('retrieval_events_id_seq')", &[])
                .await?;
        }
        let events = client
            .execute(
                "DELETE FROM retrieval_events WHERE created_at < $1",
                &[&cutoff],
            )
            .await?;
        let lessons = client
            .execute(
                "DELETE FROM lesson_search_events WHERE created_at < $1",
                &[&cutoff],
            )
            .await?;
        Ok(events + lessons)
    })
    .await
    .map_err(|e: tokio_postgres::Error| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn background_runs_obey_writer_recovery() {
        crate::txn::tests::background_recovers_before_write(|client| {
            Box::pin(async move {
                assert!(prune_runs(client, 2, 100.0).await.is_err());
            })
        })
        .await;
    }

    #[tokio::test]
    async fn background_retrieval_obeys_writer_recovery() {
        crate::txn::tests::background_recovers_before_write(|client| {
            Box::pin(async move {
                assert!(prune_retrieval(client, 100.0).await.is_err());
            })
        })
        .await;
    }

    #[test]
    fn live_python_compaction_goldens() {
        let golden: serde_json::Value =
            serde_json::from_str(include_str!("../harness/goldens/maintenance-policy.json"))
                .unwrap();
        for case in golden["compaction"].as_array().unwrap() {
            let rows: Vec<_> = case["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| CompactRecord {
                    entity_norm: r[0].as_str().unwrap(),
                    attribute_norm: r[1].as_str().unwrap(),
                    status: r[2].as_str().unwrap(),
                    superseded_at: r[3].as_f64(),
                    asserted_at: r[4].as_f64().unwrap(),
                })
                .collect();
            let victims = compaction_victims(
                &rows,
                case["keep"].as_i64().unwrap(),
                case["min_age_days"].as_f64().unwrap(),
                case["now"].as_f64().unwrap(),
            );
            assert_eq!(serde_json::json!(victims), case["victims"]);
        }
    }
    #[test]
    fn compaction_keeps_live_rows_newest_and_exact_cutoff() {
        let rows: Vec<_> = [
            ("current", Some(1.0), 1.0),
            ("contested", Some(1.0), 1.0),
            ("superseded", Some(10.0), 1.0),
            ("retired", Some(10.0), 2.0),
            ("removed", Some(10.0), 2.0),
            ("superseded", Some(20.0), 0.0),
        ]
        .iter()
        .map(|(status, sup, asserted)| CompactRecord {
            entity_norm: "e",
            attribute_norm: "a",
            status,
            superseded_at: *sup,
            asserted_at: *asserted,
        })
        .collect();
        assert_eq!(compaction_victims(&rows, 2, 0.0, 15.0), vec![2, 3]);
        assert_eq!(compaction_victims(&rows, 0, 0.0, 10.0), Vec::<usize>::new());
        assert_eq!(compaction_victims(&rows, -1, -1.0, 15.0), vec![2, 3, 4]);
    }

    #[test]
    fn a_spared_victim_stays_and_the_rest_still_go() {
        let mut records = vec![
            ("superseded", 10.0),
            ("superseded", 20.0),
            ("removed", 30.0),
        ];
        let purged = compact_records_sparing(
            &mut records,
            |r| CompactRecord {
                entity_norm: "e",
                attribute_norm: "a",
                status: r.0,
                superseded_at: Some(r.1),
                asserted_at: 0.0,
            },
            0,
            0.0,
            100.0,
            |r| (15.0..=25.0).contains(&r.1),
        );
        assert_eq!(records, [("superseded", 20.0)]);
        assert_eq!(purged.len(), 1, "the slot still purged");
    }
}
