//! The report: counts in, JSON lines out. Pure, so every rule about what a
//! number means (a null rate, an absent section, which denominator) is testable
//! without a database.
//!
//! The vocabulary is fixed here and repeated in `meta.notes`:
//! * an *event* is one logged search (`retrieval_events` row); a *served row* is
//!   one entry in one event's list; a *credit* is a `retrieval_uses` row;
//! * *unlabelled* is no signal at all, which is not *unused*: a use rate divides
//!   only by rows in events some `memory_outcome` labelled;
//! * a rate with nothing to divide by is `null`, and a section the bank cannot
//!   answer carries `status: "absent"` and a reason, never zeros.
use super::query::{Bounds, Counts, Credits, Events, Lessons, Rank, Schema, Stale, UsedIds};
use serde_json::{Value, json};

pub(super) const SCHEMA_VERSION: i64 = 1;

/// The window, in epoch seconds, and when the report was made.
#[derive(Debug, Clone, Copy)]
pub(super) struct Window {
    pub since: f64,
    pub until: f64,
    pub generated_at: f64,
}

/// `n / d`, or `null` when there is nothing to divide by. Six decimals: a rate
/// is a summary, and the counts beside it are exact.
fn ratio(n: i64, d: i64) -> Value {
    if d <= 0 {
        return Value::Null;
    }
    let value = (n as f64 / d as f64 * 1e6).round() / 1e6;
    json!(value)
}

fn utc(seconds: f64) -> Value {
    let whole = seconds.floor();
    let nanos = ((seconds - whole) * 1e9).round().clamp(0.0, 999_999_999.0) as u32;
    chrono::DateTime::from_timestamp(whole as i64, nanos)
        .map(|t| Value::String(t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)))
        .unwrap_or(Value::Null)
}

fn absent(record: &str, reason: &str) -> Value {
    json!({"record": record, "status": "absent", "reason": reason})
}

fn bounds(bounds: &Option<Bounds>) -> Value {
    match bounds {
        None => Value::Null,
        Some(b) => json!({"earliest": b.earliest, "latest": b.latest}),
    }
}

const NOTES: [&str; 9] = [
    "events are logged searches, served rows are entries in their lists, credits are recorded uses; none of the three is the other",
    "unlabelled is not unused: use rates divide only by served rows in events that a memory_outcome labelled, and a bucket with no such rows has a null rate",
    "the log writes a use row only for an entry that was credited, so an event counts as labelled only when at least one of its entries was; an event whose entries were all unused looks unlabelled, so a use rate is conditioned on events with a credit: never lower than, and often higher than, the same rate over every event",
    "served lists, ranks and credit rates use pre-projection candidates, including fact restatements MCP drops. Only events.mcp_serve counts rendered MCP entries. Unobserved events include older logs, non-MCP calls and incomplete writes. Rendering does not establish delivery or attention",
    "outcome labels are the agent's own account (used_ids); a get or reinforce credit shows one entry was read and says nothing about the others",
    "rank is the logged served position, or the position in the logged list where no rank was logged (rank_from_position_rows); rank_gap_rows counts rows whose logged rank differs from their list position",
    "stale: observed rows carry the supersession multiplier logged when they were served; proxy rows compare the entry's current superseded_at with the serve time and miss an entry removed since (unresolved_rows)",
    "labels can arrive after the window ends, so a window ending near generated_at undercounts them",
    "every logged event in the window is counted: no agent-origin, session, probe or burst filter is applied",
];

fn meta(window: &Window, counts: &Counts) -> Value {
    let schema = &counts.schema;
    json!({
        "record": "meta",
        "schema": SCHEMA_VERSION,
        "generated_at": window.generated_at,
        "generated_at_utc": utc(window.generated_at),
        "window": {
            "since": window.since,
            "until": window.until,
            "since_utc": utc(window.since),
            "until_utc": utc(window.until),
            "days": ratio_days(window),
            "bounds": "since inclusive, until exclusive",
        },
        "scope": "one bank, aggregate counts only: no query, entry text, id, session, episode, project or principal is read out",
        "filters": "none: every logged event in the window is counted",
        "available": {
            "retrieval_events": schema.events,
            "retrieval_uses": schema.uses,
            "lesson_search_events": schema.lessons,
            "outcome_signals": schema.outcomes,
            "outcome_signals_used_ids": schema.used_ids,
            "retrieval_events_served_facts": schema.served_facts,
        },
        "log": {
            "retrieval_events": bounds(&counts.log_events),
            "lesson_search_events": bounds(&counts.log_lessons),
            "outcome_signals": bounds(&counts.log_outcomes),
        },
        "notes": NOTES,
    })
}

fn ratio_days(window: &Window) -> Value {
    json!(((window.until - window.since) / 86400.0 * 1e6).round() / 1e6)
}

fn events_reason(schema: &Schema) -> &'static str {
    if schema.events {
        ""
    } else {
        "the retrieval_events table is missing from this bank"
    }
}

fn events(events: &Events, schema: &Schema) -> Value {
    let projection = if events.mcp_observed > 0 {
        json!({"status": "ok", "observed_events": events.mcp_observed,
               "empty_events": events.mcp_empty, "displayed_rows": events.mcp_rows,
               "unobserved_events": events.events - events.mcp_observed})
    } else {
        json!({"status": "absent", "reason": "no recorded MCP projections in this window"})
    };
    let facts = if schema.served_facts {
        json!({"status": "ok", "events": events.facts_events, "rows": events.facts_rows})
    } else {
        json!({"status": "absent", "reason": "retrieval_events has no served_facts column (older schema)"})
    };
    json!({
        "record": "events",
        "status": "ok",
        "events": events.events,
        "events_serving_entries": events.serving,
        "events_empty": events.empty,
        "events_served_malformed": events.malformed,
        "events_without_session": events.no_session,
        "distinct_sessions": events.distinct_sessions,
        "warmup_probe_events": events.warmup,
        "origin_search": events.origin_search,
        "origin_other": events.origin_other,
        "first_event_at": events.first,
        "last_event_at": events.last,
        "served_facts": facts,
        "mcp_serve": projection,
    })
}

fn labels(credits: &Credits) -> Value {
    json!({
        "record": "labels",
        "status": "ok",
        "denominator": "events_serving_entries",
        "denominator_events": credits.denominator_events,
        "events_labelled_any": credits.events_any,
        "events_labelled_outcome": credits.events_outcome,
        "events_labelled_get": credits.events_get,
        "events_labelled_reinforce": credits.events_reinforce,
        "events_labelled_other": credits.events_other,
        "label_coverage_any": ratio(credits.events_any, credits.denominator_events),
        "label_coverage_outcome": ratio(credits.events_outcome, credits.denominator_events),
        "label_coverage_get": ratio(credits.events_get, credits.denominator_events),
        "label_coverage_reinforce": ratio(credits.events_reinforce, credits.denominator_events),
        "label_coverage_other": ratio(credits.events_other, credits.denominator_events),
        "credit_rows": credits.credit_rows,
        "credited_pairs": credits.pairs,
        "credited_pairs_outcome": credits.pairs_outcome,
        "credited_pairs_get": credits.pairs_get,
        "credited_pairs_reinforce": credits.pairs_reinforce,
        "credited_pairs_other": credits.pairs_other,
        "credited_pairs_outcome_and_dereference": credits.pairs_outcome_and_dereference,
        "credited_pairs_without_served_row": credits.pairs_without_served_row,
        "distinct_entries_served": credits.entries_served,
        "distinct_entries_credited": credits.entries_credited,
        "distinct_entries_credited_outcome": credits.entries_credited_outcome,
        "entries_credited_outcome_in_multiple_events": credits.entries_credited_outcome_repeat,
        "served_rows": credits.served_rows,
        "served_rows_without_entry_id": credits.served_rows_without_entry_id,
    })
}

fn rank_line(bucket: &str, r: &Rank) -> Value {
    json!({
        "record": "rank",
        "bucket": bucket,
        "status": "ok",
        "served_rows": r.rows,
        "rows_in_outcome_labelled_events": r.rows_labelled,
        "outcome_credited_rows": r.outcome_credited,
        "rows_in_outcome_labelled_events_not_credited": r.rows_labelled - r.outcome_credited,
        "outcome_use_rate": ratio(r.outcome_credited, r.rows_labelled),
        "deref_get_rows": r.deref_get,
        "deref_reinforce_rows": r.deref_reinforce,
        "rank_from_position_rows": r.from_position,
        "rank_gap_rows": r.gap,
    })
}

fn ranks(ranks: &[Rank]) -> Vec<Value> {
    let mut lines: Vec<Value> = ranks.iter().map(|r| rank_line(r.bucket, r)).collect();
    let mut all = Rank {
        bucket: "all",
        ..Rank::default()
    };
    for r in ranks {
        all.rows += r.rows;
        all.rows_labelled += r.rows_labelled;
        all.outcome_credited += r.outcome_credited;
        all.deref_get += r.deref_get;
        all.deref_reinforce += r.deref_reinforce;
        all.from_position += r.from_position;
        all.gap += r.gap;
    }
    lines.push(rank_line("all", &all));
    lines
}

fn used_ids(u: &UsedIds) -> Value {
    let named = u.ids_credited + u.ids_unmatched + u.ids_served_elsewhere;
    json!({
        "record": "used_ids",
        "status": "ok",
        "signals": u.signals,
        "signals_with_record": u.with_record,
        "signals_without_record": u.without_record,
        "signals_unchecked": u.unchecked,
        "signals_unrecognised": u.unrecognised,
        "signals_with_unmatched": u.with_unmatched,
        "ids_credited": u.ids_credited,
        "ids_unmatched": u.ids_unmatched,
        "ids_served_elsewhere": u.ids_served_elsewhere,
        "ids_unchecked": u.ids_unchecked,
        "unmatched_share": ratio(u.ids_unmatched, named),
        "unmatched_share_denominator": "ids_credited + ids_unmatched + ids_served_elsewhere",
        "without_record_means": "no ids named, retrieval log off, row predates the record, the record write failed, or a signal that is not a memory_outcome call (a dream or fact correction): not zero unmatched",
    })
}

fn lessons(l: &Lessons) -> Value {
    json!({
        "record": "lessons",
        "status": "ok",
        "searches": l.searches,
        "searches_without_session": l.without_session,
        "distinct_sessions": l.distinct_sessions,
        "searches_served_nothing": l.served_nothing,
        "searches_served_malformed": l.served_malformed,
        "lessons_served": l.lessons_served,
        "use_signal": "absent",
        "use_signal_note": "no table links a lesson search to a later use, so lesson use cannot be measured from the log",
    })
}

fn stale(s: &Stale) -> Value {
    let resolved = s.observed_rows + s.proxy_rows;
    let stale_rows = s.observed_stale + s.proxy_stale;
    json!({
        "record": "stale",
        "status": "ok",
        "served_rows": s.served_rows,
        "observed": {
            "rows": s.observed_rows,
            "stale_rows": s.observed_stale,
            "stale_rate": ratio(s.observed_stale, s.observed_rows),
            "events_with_stale_row": s.observed_events_with_stale,
        },
        "proxy": {
            "rows": s.proxy_rows,
            "stale_rows": s.proxy_stale,
            "stale_rate": ratio(s.proxy_stale, s.proxy_rows),
        },
        "unresolved_rows": s.unresolved,
        "approximate_stale_rate": ratio(stale_rows, resolved),
        "approximate_stale_rate_denominator": "observed rows + proxy rows; unresolved rows are left out, not counted as fresh",
    })
}

/// Every record, in order, ending with `end`. The `end` record's count includes
/// itself, so a reader holding the lines can tell a complete report from a cut one.
pub(super) fn records(window: &Window, counts: &Counts) -> Vec<Value> {
    let schema = &counts.schema;
    let mut out = vec![meta(window, counts)];
    out.push(match &counts.events {
        Some(e) => events(e, schema),
        None => absent("events", events_reason(schema)),
    });
    out.push(match &counts.credits {
        Some(c) => labels(c),
        None if !schema.events => absent("labels", events_reason(schema)),
        None => absent("labels", "the retrieval_uses table is missing from this bank (older schema): no use label was ever recorded"),
    });
    match &counts.ranks {
        Some(r) => out.extend(ranks(r)),
        None if !schema.events => out.push(absent("rank", events_reason(schema))),
        None => out.push(absent("rank", "the retrieval_uses table is missing from this bank (older schema): no use label was ever recorded")),
    }
    out.push(match &counts.used_ids {
        Some(u) => used_ids(u),
        None if !schema.outcomes => absent(
            "used_ids",
            "the outcome_signals table is missing from this bank",
        ),
        None => absent(
            "used_ids",
            "outcome_signals has no used_ids column (schema older than v44)",
        ),
    });
    out.push(match &counts.lessons {
        Some(l) => lessons(l),
        None => absent(
            "lessons",
            "the lesson_search_events table is missing from this bank (schema older than v44)",
        ),
    });
    out.push(match &counts.stale {
        Some(s) => stale(s),
        None if !schema.events => absent("stale", events_reason(schema)),
        None => absent("stale", "the entries table is missing from this bank"),
    });
    let total = out.len() as i64 + 1;
    out.push(json!({"record": "end", "records": total}));
    out
}

/// Whether `text` is a whole report: every line a JSON object and the last an
/// `end` record whose count is the number of lines, itself included.
pub(super) fn is_complete(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let Some(last) = lines.last() else {
        return false;
    };
    text.ends_with('\n')
        && lines
            .iter()
            .all(|l| serde_json::from_str::<Value>(l).is_ok_and(|v| v.is_object()))
        && serde_json::from_str::<Value>(last)
            .is_ok_and(|v| v["record"] == "end" && v["records"] == json!(lines.len()))
}

/// The JSON-lines text: one compact object per line, LF-terminated, keys sorted.
pub(super) fn render(records: &[Value]) -> Result<String, ()> {
    let mut text = String::new();
    for record in records {
        // serde_json refuses what JSON cannot spell (NaN), and the report would
        // then be refused whole rather than written with a hole.
        text.push_str(&serde_json::to_string(record).map_err(|_| ())?);
        text.push('\n');
    }
    Ok(text)
}

/// Reject a record that names a field the report must never carry.
#[cfg(test)]
pub(super) fn assert_no_identity_fields(value: &Value) {
    const FORBIDDEN: [&str; 10] = [
        "entry_id",
        "session_id",
        "episode_id",
        "query_text",
        "text",
        "principal",
        "project",
        "task",
        "event_id",
        "ids",
    ];
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                assert!(!FORBIDDEN.contains(&key.as_str()), "forbidden field {key}");
                assert_no_identity_fields(inner);
            }
        }
        Value::Array(items) => items.iter().for_each(assert_no_identity_fields),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> Window {
        Window {
            since: 1_800_000_000.0,
            until: 1_800_086_400.0,
            generated_at: 1_800_090_000.5,
        }
    }

    fn full_counts() -> Counts {
        Counts {
            schema: Schema {
                events: true,
                uses: true,
                lessons: true,
                outcomes: true,
                entries: true,
                served_facts: true,
                params: true,
                used_ids: true,
            },
            log_events: Some(Bounds {
                earliest: Some(1.0),
                latest: Some(2.0),
            }),
            events: Some(Events {
                events: 10,
                serving: 8,
                empty: 2,
                ..Events::default()
            }),
            credits: Some(Credits {
                denominator_events: 8,
                events_any: 4,
                events_outcome: 2,
                ..Credits::default()
            }),
            ranks: Some(
                super::super::query::BUCKETS
                    .iter()
                    .map(|&bucket| Rank {
                        bucket,
                        ..Rank::default()
                    })
                    .collect(),
            ),
            used_ids: Some(UsedIds::default()),
            lessons: Some(Lessons::default()),
            stale: Some(Stale::default()),
            ..Counts::default()
        }
    }

    fn parsed(counts: &Counts) -> Vec<Value> {
        let text = render(&records(&window(), counts)).unwrap();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn a_rate_with_nothing_to_divide_by_is_null_not_zero() {
        assert_eq!(ratio(0, 0), Value::Null);
        assert_eq!(ratio(5, 0), Value::Null);
        assert_eq!(ratio(0, 4), json!(0.0));
        assert_eq!(ratio(1, 3), json!(0.333333));
        assert_eq!(ratio(2, 3), json!(0.666667));
    }

    #[test]
    fn unlabelled_rows_have_a_null_use_rate_and_labelled_unused_rows_have_zero() {
        let unlabelled = Rank {
            bucket: "3",
            rows: 7,
            ..Rank::default()
        };
        let unused = Rank {
            bucket: "1",
            rows: 9,
            rows_labelled: 4,
            ..Rank::default()
        };
        assert_eq!(rank_line("3", &unlabelled)["outcome_use_rate"], Value::Null);
        assert_eq!(rank_line("1", &unused)["outcome_use_rate"], json!(0.0));
        assert_eq!(
            rank_line("1", &unused)["rows_in_outcome_labelled_events_not_credited"],
            json!(4)
        );
    }

    #[test]
    fn rank_all_sums_the_buckets_and_every_bucket_appears_once() {
        let mut counts = full_counts();
        counts.ranks.as_mut().unwrap()[0].rows = 6;
        counts.ranks.as_mut().unwrap()[0].rows_labelled = 2;
        counts.ranks.as_mut().unwrap()[0].outcome_credited = 1;
        counts.ranks.as_mut().unwrap()[4].rows = 3;
        let lines = parsed(&counts);
        let buckets: Vec<&str> = lines
            .iter()
            .filter(|l| l["record"] == "rank")
            .map(|l| l["bucket"].as_str().unwrap())
            .collect();
        assert_eq!(buckets, ["0", "1", "2", "3", "4-7", "8+", "all"]);
        let all = lines.iter().find(|l| l["bucket"] == "all").unwrap();
        assert_eq!(all["served_rows"], json!(9));
        assert_eq!(all["outcome_use_rate"], json!(0.5));
    }

    #[test]
    fn a_cut_or_altered_report_is_not_complete() {
        let text = render(&records(&window(), &full_counts())).unwrap();
        assert!(is_complete(&text));
        let lines: Vec<&str> = text.lines().collect();
        // Cut anywhere: a missing tail, a missing newline, a dropped middle line.
        assert!(!is_complete(&lines[..lines.len() - 1].join("\n")));
        assert!(!is_complete(&format!(
            "{}\n",
            lines[..lines.len() - 1].join("\n")
        )));
        assert!(!is_complete(text.trim_end()));
        let mut dropped = lines.clone();
        dropped.remove(2);
        assert!(!is_complete(&format!("{}\n", dropped.join("\n"))));
        assert!(!is_complete(""));
        assert!(!is_complete("not json\n"));
    }

    #[test]
    fn label_coverage_has_a_rate_for_every_source() {
        let line = labels(&Credits {
            denominator_events: 8,
            events_any: 5,
            events_outcome: 2,
            events_get: 4,
            events_reinforce: 1,
            events_other: 0,
            ..Credits::default()
        });
        assert_eq!(line["label_coverage_get"], json!(0.5));
        assert_eq!(line["label_coverage_reinforce"], json!(0.125));
        assert_eq!(line["label_coverage_other"], json!(0.0));
        assert_eq!(
            labels(&Credits::default())["label_coverage_get"],
            Value::Null
        );
    }

    #[test]
    fn the_end_record_counts_every_line_including_itself() {
        let lines = parsed(&full_counts());
        let last = lines.last().unwrap();
        assert_eq!(last, &json!({"record": "end", "records": lines.len()}));
        assert_eq!(lines[0]["record"], "meta");
        let text = render(&records(&window(), &full_counts())).unwrap();
        assert!(text.ends_with("}\n"));
        assert!(!text.contains('\r'));
    }

    #[test]
    fn a_section_the_bank_cannot_answer_says_so_and_carries_no_numbers() {
        let mut counts = full_counts();
        counts.schema.uses = false;
        counts.schema.lessons = false;
        counts.schema.used_ids = false;
        counts.credits = None;
        counts.ranks = None;
        counts.lessons = None;
        counts.used_ids = None;
        let lines = parsed(&counts);
        for name in ["labels", "rank", "lessons", "used_ids"] {
            let line = lines.iter().find(|l| l["record"] == name).unwrap();
            assert_eq!(line["status"], "absent", "{name}");
            assert!(!line["reason"].as_str().unwrap().is_empty());
            assert_eq!(
                line.as_object().unwrap().len(),
                3,
                "{name}: no numbers on an absent section"
            );
        }
        assert_eq!(
            lines.iter().find(|l| l["record"] == "events").unwrap()["status"],
            "ok"
        );
    }

    #[test]
    fn no_events_table_makes_every_event_section_absent_not_zero() {
        let counts = Counts {
            schema: Schema::default(),
            ..Counts::default()
        };
        let lines = parsed(&counts);
        for name in ["events", "labels", "rank", "stale"] {
            let line = lines.iter().find(|l| l["record"] == name).unwrap();
            assert_eq!(line["status"], "absent", "{name}");
            assert!(
                line["reason"]
                    .as_str()
                    .unwrap()
                    .contains("retrieval_events"),
                "{name}"
            );
        }
    }

    #[test]
    fn stale_keeps_observed_proxy_and_unresolved_apart() {
        let line = stale(&Stale {
            served_rows: 20,
            observed_rows: 4,
            observed_stale: 1,
            observed_events_with_stale: 1,
            proxy_rows: 10,
            proxy_stale: 2,
            unresolved: 6,
        });
        assert_eq!(line["observed"]["stale_rate"], json!(0.25));
        assert_eq!(line["proxy"]["stale_rate"], json!(0.2));
        assert_eq!(line["approximate_stale_rate"], json!(0.214286));
        assert_eq!(line["unresolved_rows"], json!(6));
        let none = stale(&Stale::default());
        assert_eq!(none["approximate_stale_rate"], Value::Null);
        assert_eq!(none["observed"]["stale_rate"], Value::Null);
    }

    #[test]
    fn used_ids_unmatched_share_leaves_unchecked_out_of_its_denominator() {
        let line = used_ids(&UsedIds {
            ids_credited: 3,
            ids_unmatched: 3,
            ids_served_elsewhere: 1,
            ids_unchecked: 50,
            without_record: 9,
            ..UsedIds::default()
        });
        assert_eq!(line["unmatched_share"], json!(0.428571));
        assert_eq!(
            used_ids(&UsedIds::default())["unmatched_share"],
            Value::Null
        );
        assert_eq!(line["signals_without_record"], json!(9));
    }

    #[test]
    fn the_report_names_no_text_id_session_or_principal_field() {
        for line in parsed(&full_counts()) {
            assert_no_identity_fields(&line);
        }
    }

    #[test]
    fn the_window_is_echoed_in_epoch_and_utc() {
        let meta = &parsed(&full_counts())[0];
        assert_eq!(meta["window"]["since"], json!(1_800_000_000.0));
        assert_eq!(meta["window"]["since_utc"], json!("2027-01-15T08:00:00Z"));
        assert_eq!(meta["window"]["days"], json!(1.0));
        assert_eq!(meta["generated_at"], json!(1_800_090_000.5));
        assert_eq!(meta["schema"], json!(1));
        assert!(meta["filters"].as_str().unwrap().starts_with("none"));
    }
}
