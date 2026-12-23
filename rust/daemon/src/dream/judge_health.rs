//! Which review judges are failing (#1517).
//!
//! A judge never fails its sweep: a dead endpoint is an `error` field in an
//! answer nobody keeps. This record keeps it, so `memory_dream(status)` can
//! say that a judge has stopped doing its job.
//!
//! It lives in the process, like the stall record: a restart starts from
//! none, and a judge that still fails is named again after
//! [`ALERT_AFTER`] sweeps. The sweep is its only writer.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde_json::{Map, Value, json};

/// Failed sweeps in a row before a judge is worth a person's attention: one
/// failure is a restart or a busy model, and the next sweep retries.
pub(crate) const ALERT_AFTER: u32 = 3;

/// The judges in the order the sweep runs them.
pub(crate) const JUDGES: [&str; 5] = ["merge", "link", "junk", "curation", "candidate"];

/// The error a judge's answer carries, and which of its calls failed.
const ERRORS: [(&str, &str); 3] = [
    ("error", ""),
    ("second_opinion_error", "second opinion: "),
    ("third_opinion_error", "third opinion: "),
];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Failure {
    /// Failed sweeps since the last one that did not fail.
    pub consecutive: u32,
    pub last_error: String,
    pub last_error_at: f64,
}

/// Every key a judge's call may send: the judges' own, and the extractor's,
/// which a judge without an endpoint of its own uses. An endpoint can echo
/// the key it was sent, in a shape no pattern knows, so the record takes
/// each one out of the error by its value.
pub(crate) fn judge_keys_with(
    dream: &crate::config::DreamConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<String> {
    let mut keys = super::extractor::extractor_keys_with(dream, env);
    keys.extend(super::judge::JUDGE_KEY_VARS.into_iter().filter_map(env));
    keys
}

#[derive(Default)]
pub struct JudgeFailures(Mutex<BTreeMap<&'static str, Failure>>);

impl JudgeFailures {
    /// Take one sweep's `answer` of `judge`. Any answer without an error
    /// ends its run of failures, one that called no model included: a row
    /// the endpoint could not judge stays unjudged and is asked again, so a
    /// judge with nothing to ask has nothing it fails at, and one that was
    /// turned off is not failing. A sweep cut short by shutdown says
    /// nothing. `keys` ([`judge_keys_with`]) never reach the record.
    pub(crate) fn record(
        &self,
        judge: &'static str,
        answer: &Map<String, Value>,
        keys: &[String],
        now: f64,
    ) {
        if answer.get("skipped").and_then(Value::as_str) == Some("stopping") {
            return;
        }
        let error = ERRORS.iter().find_map(|(key, which)| {
            let text = match answer.get(*key)? {
                Value::Null => return None,
                Value::String(s) if s.is_empty() => return None,
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            // The stall record's scrubbing of an endpoint's words: no key, no
            // path, one line.
            let text =
                super::stall_text::safe_detail_with(&text, keys).unwrap_or_else(|| "failed".into());
            Some(format!("{which}{text}"))
        });
        let mut failures = self.0.lock().expect("judge failures lock");
        let Some(last_error) = error else {
            failures.remove(judge);
            return;
        };
        let consecutive = failures.get(judge).map_or(0, |f| f.consecutive) + 1;
        failures.insert(
            judge,
            Failure {
                consecutive,
                last_error,
                last_error_at: now,
            },
        );
    }

    /// The failing judges, in the sweep's order.
    pub(crate) fn failing(&self) -> Vec<(&'static str, Failure)> {
        let failures = self.0.lock().expect("judge failures lock");
        JUDGES
            .into_iter()
            .filter_map(|j| failures.get(j).map(|f| (j, f.clone())))
            .collect()
    }
}

/// The status' `judge_failures` block: one entry per judge whose last sweep
/// failed.
pub(crate) fn view(failing: &[(&'static str, Failure)]) -> Value {
    Value::Object(
        failing
            .iter()
            .map(|(judge, f)| {
                let entry = json!({"consecutive": f.consecutive, "last_error": f.last_error,
                                   "last_error_at": f.last_error_at});
                ((*judge).to_string(), entry)
            })
            .collect(),
    )
}

/// One reason per judge that failed [`ALERT_AFTER`] sweeps in a row.
pub(crate) fn reasons(failing: &[(&'static str, Failure)]) -> Vec<String> {
    failing
        .iter()
        .filter(|(_, f)| f.consecutive >= ALERT_AFTER)
        .map(|(judge, f)| {
            format!(
                "the {judge} judge has failed {} sweeps in a row, last with: {}",
                f.consecutive, f.last_error
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    fn failed() -> Map<String, Value> {
        answer(json!({"judged": 0, "error": "judge_merges failed: HTTP Error 500"}))
    }

    #[test]
    fn a_judge_is_named_after_three_failed_sweeps_in_a_row() {
        let f = JudgeFailures::default();
        for n in 1..=4u32 {
            f.record("link", &failed(), &[], f64::from(n));
            let now = f.failing();
            assert_eq!(now.len(), 1);
            assert_eq!((now[0].0, now[0].1.consecutive), ("link", n));
            assert_eq!(reasons(&now).is_empty(), n < ALERT_AFTER, "sweep {n}");
        }
        let now = f.failing();
        assert_eq!(
            reasons(&now),
            ["the link judge has failed 4 sweeps in a row, last with: \
              judge_merges failed: HTTP Error 500"]
        );
        assert_eq!(
            view(&now),
            json!({"link": {"consecutive": 4, "last_error":
                "judge_merges failed: HTTP Error 500", "last_error_at": 4.0}})
        );
    }

    /// The near misses: a judge that answers, has nothing to ask or is
    /// turned off is not failing, and a shutdown neither adds nor clears.
    #[test]
    fn an_answer_without_an_error_ends_the_run() {
        for fine in [
            json!({"judged": 3}),
            json!({"judged": 0}),
            json!({"judged": 0, "skipped": "judges_disabled"}),
            json!({"judged": 2, "second_opinion_error": null}),
        ] {
            let f = JudgeFailures::default();
            f.record("merge", &failed(), &[], 1.0);
            f.record("merge", &failed(), &[], 2.0);
            f.record("junk", &failed(), &[], 2.0);
            let stopping = answer(json!({"judged": 0, "skipped": "stopping"}));
            f.record("merge", &stopping, &[], 3.0);
            assert_eq!(f.failing()[0].1.consecutive, 2, "{fine}");
            f.record("merge", &answer(fine.clone()), &[], 4.0);
            let left: Vec<_> = f.failing().into_iter().map(|(j, _)| j).collect();
            assert_eq!(left, ["junk"], "{fine}");
        }
    }

    /// A second model that is down stops every automatic decision that
    /// needs its vote, whatever the first one answers.
    #[test]
    fn a_later_opinion_that_fails_counts_and_is_named() {
        let f = JudgeFailures::default();
        let a = answer(json!({"judged": 5, "second_opinion_error": "HTTP Error 502"}));
        f.record("merge", &a, &[], 1.0);
        assert_eq!(
            f.failing()[0].1.last_error,
            "second opinion: HTTP Error 502"
        );
    }

    #[test]
    fn an_endpoints_words_are_scrubbed() {
        let f = JudgeFailures::default();
        let a = answer(json!({"judged": 0, "error":
            "judge_links failed: http://10.0.0.7:8083/v1/chat?key=abc Authorization: Bearer abcdefghijkl"}));
        f.record("link", &a, &[], 1.0);
        let text = f.failing()[0].1.last_error.clone();
        assert!(!text.contains("abc"), "{text}");
    }

    /// A key with no token shape, echoed in a reason phrase of the endpoint's
    /// own: only its value gives it away. Every key a judge may send is known,
    /// its own three and the extractor's.
    #[test]
    fn no_key_a_judge_sends_reaches_the_record() {
        let vars = [
            "PSEUDOLIFE_JUDGE_API_KEY",
            "PSEUDOLIFE_JUDGE_SECOND_API_KEY",
            "PSEUDOLIFE_JUDGE_THIRD_API_KEY",
            "PSEUDOLIFE_DREAM_API_KEY",
            "PSEUDOLIFE_DREAM_FALLBACK_API_KEY",
        ];
        let value = |name: &str| format!("plain words of {}", name.to_lowercase());
        let env = |name: &str| vars.contains(&name).then(|| value(name));
        let keys = judge_keys_with(&crate::config::DreamConfig::default(), &env);
        for name in vars {
            for field in ["error", "second_opinion_error", "third_opinion_error"] {
                let said = format!("HTTP Error 401: no client {} here", value(name));
                let a = answer(json!({"judged": 0, field: said}));
                let f = JudgeFailures::default();
                f.record("merge", &a, &keys, 1.0);
                let text = f.failing()[0].1.last_error.clone();
                assert!(!text.contains("plain words"), "{name} in {field}: {text}");
                assert!(text.contains("HTTP Error 401"), "{name} in {field}: {text}");
                // The control: without the keys the words come through, so
                // it is their value that takes them out.
                f.record("merge", &a, &[], 2.0);
                let text = f.failing()[0].1.last_error.clone();
                assert!(text.contains("plain words"), "{name} in {field}: {text}");
            }
        }
    }
}
