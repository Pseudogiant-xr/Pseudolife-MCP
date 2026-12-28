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
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use crate::config::Config;

/// Failed sweeps in a row before a judge is worth a person's attention: one
/// failure is a restart or a busy model, and the next sweep retries.
pub(crate) const ALERT_AFTER: u32 = 3;

/// The judges in the order the sweep runs them.
pub(crate) const JUDGES: [&str; 5] = ["merge", "link", "junk", "curation", "candidate"];

/// The errors a judge's answer can carry, and which of its calls failed.
const ERRORS: [(&str, &str); 3] = [
    ("error", ""),
    ("second_opinion_error", "second opinion: "),
    ("third_opinion_error", "third opinion: "),
];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Failure {
    /// Failed sweeps since the last one that did not fail.
    pub consecutive: u32,
    /// The daemon's own words ([`Cause`]), never the endpoint's.
    pub last_error: String,
    pub last_error_at: f64,
    /// What to change, where the daemon refused the reply and knows it.
    pub next_step: Option<String>,
}

/// What a judge's call failed with, as far as the status says it. A closed
/// set on purpose: an error's text can quote the endpoint, and so repeat the
/// key it was sent, whole, cut or encoded. So no part of that text is ever
/// passed on. What the daemon does not recognise here is [`Self::Other`],
/// and the daemon log, where every judge prints its error, has the text.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cause {
    Http(u16),
    TimedOut,
    Refused,
    Unreachable,
    Cut,
    NotOnlyJson,
    Other,
}

impl Cause {
    /// Read from `<stage> failed: <text>`, where the daemon wrote the stage
    /// and the start of the text (`extractor`'s `Raised`).
    fn of(error: &str) -> Self {
        let text = error.split_once(" failed: ").map_or(error, |(_, t)| t);
        if let Some(rest) = text.strip_prefix("HTTP Error ") {
            let code = rest.split(':').next().unwrap_or_default();
            return match code.parse::<u16>() {
                Ok(code @ 100..=599) => Self::Http(code),
                _ => Self::Other,
            };
        }
        if let Some(io) = text.strip_prefix("<urlopen error ") {
            // ECONNREFUSED on Linux, macOS and Windows.
            let refused = ["(os error 111)>", "(os error 61)>", "(os error 10061)>"];
            return if io == "timed out>" {
                Self::TimedOut
            } else if refused.iter().any(|end| io.ends_with(end)) {
                Self::Refused
            } else {
                Self::Unreachable
            };
        }
        match text {
            "timed out" => Self::TimedOut,
            "Remote end closed connection without response" | "IncompleteRead" => Self::Cut,
            _ if super::extractor::refused_next_step(text).is_some() => Self::NotOnlyJson,
            _ => Self::Other,
        }
    }

    fn words(self) -> String {
        match self {
            Self::Http(code) => return format!("HTTP Error {code}"),
            Self::TimedOut => "timed out",
            Self::Refused => "connection refused",
            Self::Unreachable => "could not connect",
            Self::Cut => "the connection closed before the answer was complete",
            Self::NotOnlyJson => "the reply was not only JSON",
            Self::Other => "an error (see the daemon log)",
        }
        .into()
    }
}

/// Each judge's run of failures, with the settings of its last sweep. They
/// can change while the daemon runs (#2550): a count made under other settings
/// says nothing of the judge that runs now.
#[derive(Default)]
pub struct JudgeFailures(Mutex<BTreeMap<&'static str, (Arc<Config>, Failure)>>);

/// Whether a judge is asked the same way under both.
fn same_judge(a: &Config, b: &Config) -> bool {
    a.dream == b.dream && a.deep_dream == b.deep_dream
}

impl JudgeFailures {
    /// Take one sweep's `answer` of `judge`. Any answer without an error
    /// ends its run of failures, one that called no model included: a row
    /// the endpoint could not judge stays unjudged and is asked again, so a
    /// judge with nothing to ask has nothing it fails at, and one that was
    /// turned off is not failing. (A sweep whose whole budget went to one
    /// opinion ends the run of another it did not ask; that one is asked
    /// again once the backlog is through.) A sweep cut short by shutdown
    /// says nothing. `config` is what ran when the judge was asked: a run of
    /// failures under other settings ends there.
    pub(crate) fn record(
        &self,
        judge: &'static str,
        answer: &Map<String, Value>,
        config: &Arc<Config>,
        now: f64,
    ) {
        if answer.get("skipped").and_then(Value::as_str) == Some("stopping") {
            return;
        }
        // One sweep can fail in more than one call: each is said, and the
        // sweep counts once.
        let mut errors: Vec<String> = Vec::new();
        let mut next_step = None;
        for (key, which) in ERRORS {
            let text = match answer.get(key) {
                None | Some(Value::Null) => continue,
                Some(Value::String(s)) if s.is_empty() => continue,
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
            };
            let cause = Cause::of(&text);
            if cause == Cause::NotOnlyJson {
                next_step = next_step.or_else(|| super::extractor::refused_next_step(&text));
            }
            errors.push(format!("{which}{}", cause.words()));
        }
        let mut failures = self.0.lock().expect("judge failures lock");
        if errors.is_empty() {
            failures.remove(judge);
            return;
        }
        let last_error = errors.join("; ");
        let before = failures
            .get(judge)
            .filter(|(under, _)| same_judge(under, config));
        let consecutive = before.map_or(0, |(_, f)| f.consecutive) + 1;
        let failure = Failure {
            consecutive,
            last_error,
            last_error_at: now,
            next_step,
        };
        failures.insert(judge, (config.clone(), failure));
    }

    /// The judges that fail under `config`, the running settings, in the
    /// sweep's order.
    pub(crate) fn failing(&self, config: &Config) -> Vec<(&'static str, Failure)> {
        let failures = self.0.lock().expect("judge failures lock");
        JUDGES
            .into_iter()
            .filter_map(|j| failures.get(j).map(|f| (j, f)))
            .filter(|(_, (under, _))| same_judge(under, config))
            .map(|(j, (_, f))| (j, f.clone()))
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
                let mut entry = json!({"consecutive": f.consecutive,
                                       "last_error": f.last_error,
                                       "last_error_at": f.last_error_at});
                if let Some(step) = &f.next_step {
                    entry["next_step"] = json!(step);
                }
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
            let step = f.next_step.as_deref().map(|s| format!(". {s}"));
            format!(
                "the {judge} judge has failed {} sweeps in a row, last with: {}{}",
                f.consecutive,
                f.last_error,
                step.unwrap_or_default()
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running() -> Arc<Config> {
        Arc::default()
    }

    fn answer(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    fn failed() -> Map<String, Value> {
        let error = "judge_merges failed: HTTP Error 500: Internal Server Error";
        answer(json!({"judged": 0, "error": error}))
    }

    #[test]
    fn a_judge_is_named_after_three_failed_sweeps_in_a_row() {
        let f = JudgeFailures::default();
        for n in 1..=4u32 {
            f.record("link", &failed(), &running(), f64::from(n));
            let now = f.failing(&running());
            assert_eq!(now.len(), 1);
            assert_eq!((now[0].0, now[0].1.consecutive), ("link", n));
            assert_eq!(reasons(&now).is_empty(), n < ALERT_AFTER, "sweep {n}");
        }
        let now = f.failing(&running());
        assert_eq!(
            reasons(&now),
            ["the link judge has failed 4 sweeps in a row, last with: HTTP Error 500"]
        );
        assert_eq!(
            view(&now),
            json!({"link": {"consecutive": 4, "last_error": "HTTP Error 500",
                            "last_error_at": 4.0}})
        );
    }

    /// A count belongs to the settings it was made under. Two failures of one
    /// endpoint and one of the next are not three in a row, and nothing is
    /// said of the new settings before a sweep has used them, nor by a call
    /// that began under the old ones and ended after the save.
    #[test]
    fn a_save_starts_the_count_again() {
        let f = JudgeFailures::default();
        let (old, mut new) = (running(), Config::default());
        new.deep_dream.judge_url = Some("http://b.example/v1".into());
        let new = Arc::new(new);
        for n in 1..=3 {
            f.record("merge", &failed(), &old, f64::from(n));
        }
        assert_eq!(f.failing(&old)[0].1.consecutive, 3);
        assert!(f.failing(&new).is_empty(), "before the next sweep");
        f.record("merge", &failed(), &new, 4.0);
        assert_eq!(f.failing(&new)[0].1.consecutive, 1);
        // Saved again while the judge ran: the answer is the old settings'.
        f.record("merge", &failed(), &new, 5.0);
        assert!(f.failing(&old).is_empty(), "a late answer");
        // Dreaming switched off: no judge runs, so none is failing.
        let mut off = (*new).clone();
        off.dream.enabled = false;
        assert!(f.failing(&off).is_empty(), "off");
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
            f.record("merge", &failed(), &running(), 1.0);
            f.record("merge", &failed(), &running(), 2.0);
            f.record("junk", &failed(), &running(), 2.0);
            let stopping = answer(json!({"judged": 0, "skipped": "stopping"}));
            f.record("merge", &stopping, &running(), 3.0);
            assert_eq!(f.failing(&running())[0].1.consecutive, 2, "{fine}");
            f.record("merge", &answer(fine.clone()), &running(), 4.0);
            let left: Vec<_> = f.failing(&running()).into_iter().map(|(j, _)| j).collect();
            assert_eq!(left, ["junk"], "{fine}");
        }
    }

    /// A second model that is down stops every automatic decision that
    /// needs its vote, whatever the first one answers.
    #[test]
    fn a_later_opinion_that_fails_counts_and_is_named() {
        let f = JudgeFailures::default();
        let a = answer(json!({"judged": 5, "second_opinion_error": "HTTP Error 502"}));
        f.record("merge", &a, &running(), 1.0);
        assert_eq!(
            f.failing(&running())[0].1.last_error,
            "second opinion: HTTP Error 502"
        );
        let both = answer(json!({
            "judged": 5,
            "second_opinion_error": "HTTP Error 502",
            "third_opinion_error": "HTTP Error 503"
        }));
        f.record("merge", &both, &running(), 2.0);
        let now = f.failing(&running())[0].1.clone();
        assert_eq!(
            (now.consecutive, now.last_error.as_str()),
            (
                2,
                "second opinion: HTTP Error 502; third opinion: HTTP Error 503"
            )
        );
    }

    /// A reply that is not wholly JSON comes from an endpoint that works:
    /// what helps is another model, and the record keeps that advice.
    #[test]
    fn a_refused_reply_keeps_its_next_step() {
        use super::super::extractor::{JudgeEffect, judge_reply};
        let refused = judge_reply(
            "Here you are: {\"verdicts\": [{\"id\": 1}]}",
            "judge_merges",
            JudgeEffect::Destructive,
            |rows| Ok(rows.to_vec()),
        )
        .unwrap_err();
        for (field, which) in [("error", ""), ("second_opinion_error", "second opinion: ")] {
            let f = JudgeFailures::default();
            for n in 1..=3 {
                f.record(
                    "merge",
                    &answer(json!({field: refused})),
                    &running(),
                    f64::from(n),
                );
            }
            let now = f.failing(&running());
            let step = view(&now)["merge"]["next_step"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(
                step.starts_with("Use a judge model that answers with JSON only (")
                    && step.contains("memory.deep_dream.judge_mode to off"),
                "{step}"
            );
            assert_eq!(
                now[0].1.last_error,
                format!("{which}the reply was not only JSON")
            );
            assert!(reasons(&now)[0].ends_with(&step), "{:?}", reasons(&now));
        }
        // An endpoint that sends the same sentence is not a refused reply.
        let f = JudgeFailures::default();
        let said = format!("judge_merges failed: HTTP Error 500: {refused}");
        f.record("merge", &answer(json!({"error": said})), &running(), 1.0);
        let now = view(&f.failing(&running()));
        assert_eq!(now["merge"]["last_error"], "HTTP Error 500");
        assert!(now["merge"].get("next_step").is_none(), "{now}");
    }

    /// The daemon's own error texts, each by its cause.
    #[test]
    fn every_error_the_daemon_writes_has_its_words() {
        for (text, words) in [
            ("HTTP Error 500: Internal Server Error", "HTTP Error 500"),
            ("HTTP Error 502", "HTTP Error 502"),
            ("timed out", "timed out"),
            ("<urlopen error timed out>", "timed out"),
            (
                "<urlopen error Connection refused (os error 111)>",
                "connection refused",
            ),
            (
                "<urlopen error failed to lookup address information>",
                "could not connect",
            ),
            (
                "Remote end closed connection without response",
                "the connection closed before the answer was complete",
            ),
            ("KeyError", "an error (see the daemon log)"),
        ] {
            assert_eq!(
                Cause::of(&format!("judge_links failed: {text}")).words(),
                words
            );
            assert_eq!(Cause::of(text).words(), words);
        }
    }

    /// No word of an endpoint's reaches the status, so no key it repeats
    /// does, in whatever shape: every text below comes out as one of the
    /// daemon's own sentences.
    #[test]
    fn nothing_an_endpoint_says_reaches_the_record() {
        let said = [
            "HTTP Error 401: no client otter7 here",
            "HTTP Error 401: idOTTER7end",
            "HTTP Error 307: moved; redirect to http://ott%65r7.example/ refused",
            "HTTP Error 401otter7",
            "HTTP Error otter7: 401",
            "<urlopen error otter7>",
            "timed out otter7",
            "'otter7'",
            "nonnumeric port: 'otter7'",
            "judge_merges failed: otter7",
            "otter7",
        ];
        let own = [
            "HTTP Error 401",
            "HTTP Error 307",
            "could not connect",
            "an error (see the daemon log)",
        ];
        for (field, which) in ERRORS {
            for error in said {
                for label in ["", "judge_junk failed: "] {
                    let f = JudgeFailures::default();
                    let a = answer(json!({"judged": 0, field: format!("{label}{error}")}));
                    for n in 1..=3 {
                        f.record("merge", &a, &running(), f64::from(n));
                    }
                    let now = f.failing(&running());
                    let words = now[0].1.last_error.strip_prefix(which).unwrap();
                    assert!(own.contains(&words), "{field} {error:?}: {words:?}");
                    let all = format!("{} {:?}", view(&now), reasons(&now)).to_lowercase();
                    assert!(!all.contains("ott"), "{field} {error:?}: {all}");
                }
            }
        }
    }
}
