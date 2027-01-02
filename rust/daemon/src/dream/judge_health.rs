//! Which review judges are failing (#1517).
//!
//! A judge never fails its sweep: a dead endpoint is an `error` field in an
//! answer nobody keeps. This record keeps it, so `memory_dream(status)` can
//! say that a judge has stopped doing its job.
//!
//! It lives in the process, like the stall record: a restart starts from
//! none, and a judge that still fails is named again after
//! [`ALERT_AFTER`] sweeps. Only the sweep adds to it; a changed Dream or Deep
//! dream setting empties it.
//!
//! From then on the sweep leaves out the call that fails, for twice its
//! interval and then twice as long after each failure, up to an hour
//! (#2610). The pause begins when the sweep ends. A judge's second and third
//! opinion pause on their own: one whose model is down does not stop the
//! first.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Map, Value, json};

use super::run::Retry;
use crate::config::Config;

/// Failed sweeps in a row before a judge is worth a person's attention and is
/// left out for a while: one failure is a restart or a busy model, and the
/// next sweep retries.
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
    /// Until when the sweep leaves the call that failed out.
    pub retry_at: Option<f64>,
}

/// The calls a sweep leaves out because they kept failing, in the order of
/// [`ERRORS`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Paused([bool; 3]);

impl Paused {
    /// The judge itself: with its first opinion it gives none of the others.
    pub(crate) fn judge(self) -> bool {
        self.0[0]
    }
    pub(crate) fn second(self) -> bool {
        self.0[1]
    }
    pub(crate) fn third(self) -> bool {
        self.0[2]
    }
}

/// One call's run of failures.
struct Run {
    failure: Failure,
    retry: Option<Retry>,
    /// It failed in the sweep that is still going.
    new: bool,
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

/// The runs of failures of each judge's calls, with the settings of its last
/// sweep. They can change while the daemon runs (#2550): a count made under
/// other settings says nothing of the judge that runs now.
#[derive(Default)]
pub struct JudgeFailures(Mutex<BTreeMap<&'static str, Judge>>);

type Judge = (Arc<Config>, [Option<Run>; 3]);

/// Whether a judge is asked the same way under both.
fn same_judge(a: &Config, b: &Config) -> bool {
    a.dream == b.dream && a.deep_dream == b.deep_dream
}

impl JudgeFailures {
    /// What a sweep at `at` leaves out of `judge` under `config`.
    pub(crate) fn paused(&self, judge: &str, config: &Config, at: Instant) -> Paused {
        let failures = self.0.lock().expect("judge failures lock");
        let Some((_, runs)) = failures
            .get(judge)
            .filter(|(under, _)| same_judge(under, config))
        else {
            return Paused::default();
        };
        Paused(
            runs.each_ref()
                .map(|run| run.as_ref().is_some_and(|r| r.left(at).is_some())),
        )
    }

    /// Take one sweep's `answer` of `judge`, asked without what was `paused`.
    /// Any answer without an error ends the run of failures of each call it
    /// did not leave out, one that called no model included: a row
    /// the endpoint could not judge stays unjudged and is asked again, so a
    /// judge with nothing to ask has nothing it fails at, and one that was
    /// turned off is not failing. (A sweep whose whole budget went to one
    /// opinion ends the run of another it did not ask; that one is asked
    /// again once the backlog is through.) A judge that fails itself says
    /// nothing of its further opinions, and a sweep cut short by shutdown
    /// says nothing. `config` is what ran when the judge was asked: a run of
    /// failures under other settings ends there.
    pub(crate) fn record(
        &self,
        judge: &'static str,
        answer: &Map<String, Value>,
        config: &Arc<Config>,
        paused: Paused,
    ) {
        if answer.get("skipped").and_then(Value::as_str) == Some("stopping") {
            return;
        }
        let errors = ERRORS.map(|(key, _)| match answer.get(key) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(other) => Some(other.to_string()),
        });
        let failed = errors[0].is_some();
        let mut failures = self.0.lock().expect("judge failures lock");
        let mut runs = match failures.remove(judge) {
            Some((under, runs)) if same_judge(&under, config) => runs,
            _ => Default::default(),
        };
        for (i, (run, error)) in runs.iter_mut().zip(errors).enumerate() {
            if let Some(text) = error {
                *run = Some(Run::after(run.take(), &text));
            } else if !(paused.0[i] || failed && i > 0) {
                *run = None;
            }
        }
        if runs.iter().any(Option::is_some) {
            failures.insert(judge, (config.clone(), runs));
        }
    }

    /// A sweep ended at `at`: what failed in it, and too often, waits from
    /// now. First for two intervals: with one the next sweep would ask again.
    pub(crate) fn sweep_ended(&self, at: Instant) {
        let mut failures = self.0.lock().expect("judge failures lock");
        for (config, runs) in failures.values_mut() {
            for run in runs.iter_mut().flatten() {
                if std::mem::take(&mut run.new) && run.failure.consecutive >= ALERT_AFTER {
                    run.retry = Some(Retry::after(run.retry.as_ref(), &config.dream, 2.0, at));
                }
            }
        }
    }

    /// A changed setting starts the count again, also when it is changed
    /// back before the next sweep.
    pub(crate) fn forget(&self) {
        self.0.lock().expect("judge failures lock").clear();
    }

    /// The judges that fail under `config`, the running settings, in the
    /// sweep's order. One judge can fail in more than one call: each is said.
    pub(crate) fn failing(&self, config: &Config) -> Vec<(&'static str, Failure)> {
        let (at, now) = (Instant::now(), crate::episodes::now());
        let failures = self.0.lock().expect("judge failures lock");
        JUDGES
            .into_iter()
            .filter_map(|j| failures.get(j).map(|f| (j, f)))
            .filter(|(_, (under, _))| same_judge(under, config))
            .filter_map(|(judge, (_, runs))| {
                let each = runs.iter().zip(ERRORS).filter_map(|(run, (_, which))| {
                    let run = run.as_ref()?;
                    let mut failure = run.failure.clone();
                    failure.last_error = format!("{which}{}", failure.last_error);
                    failure.retry_at = run.left(at).map(|left| now + left);
                    Some(failure)
                });
                each.reduce(Failure::and).map(|failure| (judge, failure))
            })
            .collect()
    }

    /// As if `seconds` had gone by.
    #[cfg(test)]
    pub(crate) fn wait(&self, seconds: u64) {
        let mut failures = self.0.lock().unwrap();
        for (_, runs) in failures.values_mut() {
            for retry in runs.iter_mut().flatten().filter_map(|r| r.retry.as_mut()) {
                retry.wait(seconds);
            }
        }
    }
}

impl Run {
    /// One more failure after `last`.
    fn after(last: Option<Self>, error: &str) -> Self {
        let cause = Cause::of(error);
        Self {
            failure: Failure {
                consecutive: last.as_ref().map_or(0, |r| r.failure.consecutive) + 1,
                last_error: cause.words(),
                last_error_at: crate::episodes::now(),
                next_step: (cause == Cause::NotOnlyJson)
                    .then(|| super::extractor::refused_next_step(error))
                    .flatten(),
                retry_at: None,
            },
            retry: last.and_then(|r| r.retry),
            new: true,
        }
    }

    fn left(&self, at: Instant) -> Option<f64> {
        self.retry.as_ref()?.remaining(at)
    }
}

impl Failure {
    /// Two calls of one judge that fail, as the status says them. `self` is
    /// the earlier opinion; while the judge itself is paused, so are the
    /// others.
    fn and(self, other: Self) -> Self {
        Self {
            consecutive: self.consecutive.max(other.consecutive),
            last_error: format!("{}; {}", self.last_error, other.last_error),
            last_error_at: self.last_error_at.max(other.last_error_at),
            next_step: self.next_step.or(other.next_step),
            retry_at: self.retry_at.or(other.retry_at),
        }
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
                if let Some(at) = f.retry_at {
                    entry["retry_at"] = json!(at);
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
            let wait = f.retry_at.map(|at| {
                let at = super::run::local_minute(at);
                format!(". The sweeps leave the call that fails out until {at}")
            });
            let step = f.next_step.as_deref().map(|s| format!(". {s}"));
            format!(
                "the {judge} judge has failed {} sweeps in a row, last with: {}{}{}",
                f.consecutive,
                f.last_error,
                wait.unwrap_or_default(),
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

    /// One sweep with nothing left out.
    impl JudgeFailures {
        fn take(&self, judge: &'static str, answer: &Map<String, Value>, config: &Arc<Config>) {
            self.take_at(judge, answer, config, Instant::now());
        }

        fn take_at(
            &self,
            judge: &'static str,
            answer: &Map<String, Value>,
            config: &Arc<Config>,
            at: Instant,
        ) {
            self.record(judge, answer, config, Paused::default());
            self.sweep_ended(at);
        }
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
            f.take("link", &failed(), &running());
            let now = f.failing(&running());
            assert_eq!(now.len(), 1);
            assert_eq!((now[0].0, now[0].1.consecutive), ("link", n));
            assert_eq!(reasons(&now).is_empty(), n < ALERT_AFTER, "sweep {n}");
        }
        let now = f.failing(&running());
        assert_eq!(
            reasons(&now),
            [format!(
                "the link judge has failed 4 sweeps in a row, last with: HTTP Error 500. The \
                 sweeps leave the call that fails out until {}",
                crate::dream::run::local_minute(now[0].1.retry_at.unwrap())
            )]
        );
        let (at, until) = (now[0].1.last_error_at, now[0].1.retry_at);
        assert_eq!(
            view(&now),
            json!({"link": {"consecutive": 4, "last_error": "HTTP Error 500",
                            "last_error_at": at, "retry_at": until}})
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
        for _ in 1..=3 {
            f.take("merge", &failed(), &old);
        }
        assert_eq!(f.failing(&old)[0].1.consecutive, 3);
        assert!(f.failing(&new).is_empty(), "before the next sweep");
        f.take("merge", &failed(), &new);
        assert_eq!(f.failing(&new)[0].1.consecutive, 1);
        // Saved again while the judge ran: the answer is the old settings'.
        f.take("merge", &failed(), &new);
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
            f.take("merge", &failed(), &running());
            f.take("merge", &failed(), &running());
            f.take("junk", &failed(), &running());
            let stopping = answer(json!({"judged": 0, "skipped": "stopping"}));
            f.take("merge", &stopping, &running());
            assert_eq!(f.failing(&running())[0].1.consecutive, 2, "{fine}");
            f.take("merge", &answer(fine.clone()), &running());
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
        f.take("merge", &a, &running());
        assert_eq!(
            f.failing(&running())[0].1.last_error,
            "second opinion: HTTP Error 502"
        );
        let both = answer(json!({
            "judged": 5,
            "second_opinion_error": "HTTP Error 502",
            "third_opinion_error": "HTTP Error 503"
        }));
        f.take("merge", &both, &running());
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
            for _ in 1..=3 {
                f.take("merge", &answer(json!({field: refused})), &running());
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
        f.take("merge", &answer(json!({"error": said})), &running());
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
                    for _ in 1..=3 {
                        f.take("merge", &a, &running());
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

    /// Three failures in a row, then a pause of two sweep intervals that
    /// doubles with each further failure, up to an hour (#2610).
    #[test]
    fn a_judge_that_keeps_failing_is_left_out_for_longer_each_time() {
        let (f, config) = (JudgeFailures::default(), running());
        let mut at = Instant::now();
        let interval = config.dream.sweep_interval_seconds;
        let asked = |n: f64| std::time::Duration::from_secs_f64(interval * n);
        let out = |at| f.paused("merge", &config, at).judge();
        for n in 1..=3 {
            assert!(!out(at), "sweep {n}");
            f.take_at("merge", &failed(), &config, at);
            at += asked(1.0);
        }
        at -= asked(1.0);
        for sweeps in [2.0, 4.0, 6.0, 6.0] {
            assert!(out(at + asked(1.0)), "{sweeps}: the next sweep");
            assert!(out(at + asked(sweeps - 0.1)), "{sweeps}: the last one");
            assert!(!f.paused("link", &config, at).judge(), "another judge");
            at += asked(sweeps);
            assert!(!out(at), "{sweeps}: over");
            f.take_at("merge", &failed(), &config, at);
        }
        // A sweep that leaves it out does not prolong the pause.
        f.sweep_ended(at + asked(5.0));
        assert!(!out(at + asked(6.0)));
        // One answer ends it, and the count begins again.
        f.take("merge", &answer(json!({"judged": 1})), &config);
        assert!(!out(at));
        f.take_at("merge", &failed(), &config, at);
        assert!(!out(at));
        assert_eq!(f.failing(&config)[0].1.consecutive, 1);
    }

    /// A model that hangs can keep a sweep busy for longer than the pause: it
    /// counts from the sweep's end, as the wait for the next sweep does.
    #[test]
    fn a_long_sweep_does_not_use_the_pause_up() {
        let (f, config, asked) = (JudgeFailures::default(), running(), Instant::now());
        for _ in 1..=3 {
            f.take_at("merge", &failed(), &config, asked);
        }
        f.record("merge", &failed(), &config, Paused::default());
        let minutes = |n: u64| std::time::Duration::from_secs(60 * n);
        let ended = asked + minutes(50);
        f.sweep_ended(ended);
        let out = |at| f.paused("merge", &config, at).judge();
        assert!(out(ended + minutes(10)), "the next sweep");
        assert!(!out(ended + minutes(40)));
    }

    #[test]
    fn a_changed_setting_ends_the_pause() {
        let (f, old, mut new) = (JudgeFailures::default(), running(), Config::default());
        for _ in 1..=3 {
            f.take("merge", &failed(), &old);
        }
        let now = Instant::now();
        assert!(f.paused("merge", &old, now).judge());
        new.deep_dream.judge_url = Some("http://b.example/v1".into());
        let new = Arc::new(new);
        assert_eq!(f.paused("merge", &new, now), Paused::default());
        f.take("merge", &failed(), &new);
        assert_eq!(f.paused("merge", &new, now), Paused::default());
        assert!(f.failing(&new)[0].1.retry_at.is_none());
    }

    /// A second model that is down pauses on its own. The sweeps in between,
    /// which do not ask it, neither end its run nor add to it.
    #[test]
    fn a_later_opinion_pauses_without_the_judge() {
        let (f, config, now) = (JudgeFailures::default(), running(), Instant::now());
        let down = answer(json!({"judged": 5, "second_opinion_error": "HTTP Error 502"}));
        for _ in 1..=3 {
            f.take("merge", &down, &config);
        }
        let paused = f.paused("merge", &config, now);
        assert_eq!(paused, Paused([false, true, false]));
        f.record("merge", &answer(json!({"judged": 5})), &config, paused);
        assert_eq!(f.paused("merge", &config, now), paused);
        // A failure of the judge itself hides what the others did.
        f.record("merge", &failed(), &config, paused);
        let (_, failure) = f.failing(&config).remove(0);
        assert_eq!(
            (failure.consecutive, failure.last_error.as_str()),
            (3, "HTTP Error 500; second opinion: HTTP Error 502")
        );
        assert!(failure.retry_at.is_some());
        // Asked again after the pause, it answers.
        f.take("merge", &answer(json!({"judged": 5})), &config);
        assert!(f.failing(&config).is_empty());
    }
}
