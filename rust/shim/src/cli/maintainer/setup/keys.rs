//! The keys, one step at a time: go on from whatever the bank says now. No
//! key: make a one-time code, print one link, wait. A key that waits: ask
//! once whether it is the owner's. A key that works: say so, and replace it
//! only when asked to.
//!
//! The wait reads the bank's state again and again instead of holding one
//! `enrol-code` process: a restarted container, a key made through another
//! link and an answer given in another terminal are then all just the next
//! state. Nothing here accepts a key without a typed y, and an interrupt or a
//! closed terminal leaves a waiting key as it is.
use super::{
    Error, Result,
    prompt::{Answer, Terminal},
    system::{self, Tier},
};
use crate::board::identity::hex_hash;
use chrono::{DateTime, Local, TimeZone, Utc};
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// The label of the key that waits, for the interrupt's last line.
pub(super) type Waiting = Arc<Mutex<Option<String>>>;

/// How long a printed link is good for a browser that must sign in first:
/// the daemon's sign-in codes last five minutes (`console_sessions`).
const SIGNIN_LIFE: Duration = Duration::from_secs(300);
/// The key code itself (`BOOTSTRAP_TTL`).
const CODE_LIFE: Duration = Duration::from_secs(600);
/// `BOOTSTRAP_MAX_FAILURES`.
const TRIES: i64 = 5;
/// Between two reads of the bank while waiting (a design choice: short enough
/// that the terminal answers as the browser finishes).
const POLL: Duration = Duration::from_secs(2);
/// The same once the link is over: another window may still go on.
const REST: Duration = Duration::from_secs(20);
const GUIDE: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP/blob/master/docs/guide/configuration.md#maintainer-messages-and-roles-from-the-console";

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Key {
    pub prefix: String,
    pub label: String,
    pub state: String,
    /// These are absent when the daemon's image is older than this client.
    pub created_at: Option<f64>,
    pub active_from: Option<f64>,
    pub last_used_at: Option<f64>,
    pub signs_in: Option<bool>,
}

/// An unused one-time code, named by the start of its hash.
#[derive(Clone, Debug, PartialEq)]
struct Code {
    id: String,
    failed: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Keys {
    all: Vec<Key>,
    codes: Option<Vec<Code>>,
}

impl Keys {
    /// `None` when the bank could not be read.
    pub(super) fn read(state: &Value) -> Option<Self> {
        let text = |v: &Value| v.as_str().unwrap_or("").to_owned();
        let all = state["keys"]
            .as_array()?
            .iter()
            .map(|k| Key {
                prefix: text(&k["prefix"]),
                label: text(&k["label"]),
                state: text(&k["state"]),
                created_at: k["created_at"].as_f64(),
                active_from: k["active_from"].as_f64(),
                last_used_at: k["last_used_at"].as_f64(),
                signs_in: k["signs_in"].as_bool(),
            })
            .collect();
        let codes = state["codes"].as_array().map(|codes| {
            codes
                .iter()
                .map(|c| Code {
                    id: text(&c["id"]),
                    failed: c["failed_attempts"].as_i64().unwrap_or(0),
                })
                .collect()
        });
        Some(Self { all, codes })
    }

    pub(super) fn waiting(&self) -> Option<&Key> {
        self.all.iter().find(|k| k.state == "pending")
    }

    pub(super) fn any_active(&self) -> bool {
        self.all.iter().any(|k| k.state == "active")
    }

    fn active(&self) -> Vec<&Key> {
        self.all.iter().filter(|k| k.state == "active").collect()
    }

    fn find(&self, prefix: &str) -> Option<&Key> {
        self.all.iter().find(|k| k.prefix == prefix)
    }
}

/// The start of a code's hash: enough to tell two codes apart.
pub(super) fn code_id(hash: &str) -> &str {
    hash.get(..16).unwrap_or(hash)
}

fn now() -> f64 {
    Utc::now().timestamp_millis() as f64 / 1000.0
}

fn local(at: f64) -> Option<DateTime<Local>> {
    at.is_finite()
        .then(|| Local.timestamp_opt(at.floor() as i64, 0).single())
        .flatten()
}

fn ago(seconds: f64) -> String {
    let count = |n: f64, unit: &str| {
        let n = n.floor() as i64;
        format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
    };
    match seconds {
        s if s < 60.0 => "just now".into(),
        s if s < 3600.0 => count(s / 60.0, "minute"),
        s if s < 86400.0 => count(s / 3600.0, "hour"),
        s => count(s / 86400.0, "day"),
    }
}

/// "24 December 2026, 02:31", this computer's time.
fn moment(at: f64) -> Option<String> {
    Some(local(at)?.format("%-d %B %Y, %H:%M").to_string())
}

fn quoted(label: &str) -> String {
    format!("\"{}\"", printable(label))
}

/// A label is text from the bank: nothing in it may drive the terminal.
fn printable(label: &str) -> String {
    label
        .chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

fn last_used(key: &Key) -> String {
    match key.last_used_at {
        Some(at) => format!("last used {}", ago(now() - at)),
        None => "never used".into(),
    }
}

/// `--check`'s words for a key that waits.
pub(super) fn waiting_line(key: &Key) -> String {
    let since = key
        .created_at
        .and_then(moment)
        .map(|at| format!(" since {at}"))
        .unwrap_or_default();
    format!("{} waits for your answer{since}", quoted(&key.label))
}

pub(super) struct Session {
    pub tier: Tier,
    pub origin: String,
    pub port: u16,
    /// The command that goes on from here, as this run was started.
    pub resume: String,
    pub waiting: Waiting,
    pub terminal: Terminal,
}

/// What a printed link came to.
enum Wait {
    /// Something about the keys changed: read them again.
    Changed,
    NewLink,
    /// Another window printed a newer link.
    Superseded,
    Closed,
}

impl Session {
    async fn read(&self) -> Result<Keys> {
        let state = system::host(&self.tier, &["--host-state"]).await?;
        Keys::read(&state).ok_or_else(|| self.unreadable(&state))
    }

    pub(super) fn unreadable(&self, state: &Value) -> Error {
        Error::refused(format!(
            "could not read the keys ({}); the address is in place: run `{}` again once the bank answers",
            state["keys_error"].as_str().unwrap_or("no reason given"),
            self.resume
        ))
    }

    fn note(&self, label: Option<&str>) {
        *self
            .waiting
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = label.map(str::to_owned);
    }

    async fn maintainer(&self, args: &[&str]) -> Result<system::Output> {
        let command = system::command(&self.tier, &[&["maintainer"][..], args].concat())?;
        Ok(system::run(&command, 120).await)
    }

    /// `quiet`: the plan before this changed nothing.
    pub(super) async fn run(&mut self, mut keys: Keys, replace: bool, quiet: bool) -> Result<u8> {
        if !super::prompt::interactive() {
            return self.unattended(&keys, replace, quiet);
        }
        let mut lead = "Open this link in your browser to make your key:";
        let mut replace = replace;
        loop {
            if let Some(key) = keys.waiting().cloned() {
                match self.question(&key).await? {
                    Some(code) => return Ok(code),
                    None => lead = "Here is a new link:",
                }
            } else if keys.any_active() {
                if !replace {
                    self.works(&keys, quiet);
                    return Ok(0);
                }
                replace = false;
                match self.replace(&keys).await? {
                    Some(code) => return Ok(code),
                    None => lead = "Open this link to sign in again and make your new key:",
                }
            } else {
                match self.link(lead).await? {
                    Wait::Changed => {}
                    Wait::NewLink => lead = "Here is a new link:",
                    Wait::Superseded => {
                        println!(
                            "Another window printed a newer link. Go on there, or run `{}` again.",
                            self.resume
                        );
                        return Ok(4);
                    }
                    Wait::Closed => {
                        println!("Stopped. Run `{}` again for a new link.", self.resume);
                        return Ok(4);
                    }
                }
            }
            keys = self.read().await?;
        }
    }

    /// Nobody to ask: say where things stand and which command goes on.
    fn unattended(&self, keys: &Keys, replace: bool, quiet: bool) -> Result<u8> {
        if replace {
            return Err(Error::new(
                format!(
                    "no terminal to ask on; nothing changed: run `{}` in a terminal",
                    self.resume
                ),
                2,
            ));
        }
        if let Some(key) = keys.waiting() {
            println!(
                "The key {}. Run `{}` in a terminal to answer.",
                waiting_line(key),
                self.resume
            );
        } else if keys.any_active() {
            self.works(keys, quiet);
        } else {
            println!(
                "The address is in place ({}). Making a key needs you: run `{}` in a terminal.",
                self.origin, self.resume
            );
        }
        Ok(0)
    }

    fn works(&self, keys: &Keys, quiet: bool) {
        let active = keys.active();
        let usable: Vec<_> = active
            .iter()
            .filter(|k| k.active_from.is_none_or(|from| from <= now()))
            .collect();
        let nothing = if quiet { " Nothing changed." } else { "" };
        let replace = format!("{} --replace", self.resume);
        match usable.as_slice() {
            [] => println!(
                "Your new key {} works from {}.{nothing} Lost it: {replace}",
                quoted(&active[0].label),
                active[0]
                    .active_from
                    .and_then(moment)
                    .unwrap_or_else(|| "tomorrow".into())
            ),
            [key] => println!(
                "Your key {} works ({}).{nothing} Lost it, or want a new one: {replace}",
                quoted(&key.label),
                last_used(key)
            ),
            keys => println!(
                "Your keys work: {}.{nothing} Lost one: {replace}",
                keys.iter()
                    .map(|k| format!("{} ({})", quoted(&k.label), last_used(k)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// Ask about one waiting key. `None`: it is gone, make another.
    async fn question(&mut self, key: &Key) -> Result<Option<u8>> {
        self.note(Some(&key.label));
        println!("\nA key is waiting for your answer.");
        println!("  Name   {}", printable(&key.label));
        if let Some(at) = key.created_at
            && let Some(when) = moment(at)
        {
            println!("  Made   {when} ({})", ago(now() - at));
        }
        println!("  ID     {}", printable(&key.prefix));
        println!("The page where you made it shows the same ID.");
        let mine = self
            .terminal
            .decide("Is this yours? y uses it, n removes it [y/n]: ")
            .await;
        let mine = match mine {
            Ok(mine) => mine,
            Err(error) => {
                self.note(None);
                return Err(Error::refused(format!(
                    "this terminal cannot ask ({error}). Nothing was decided: {} still waits. Run `{}` in another terminal",
                    quoted(&key.label),
                    self.resume
                )));
            }
        };
        let Some(mine) = mine else {
            println!(
                "\nNothing was decided: {} still waits. Run this again, today or later: {}",
                quoted(&key.label),
                self.resume
            );
            self.note(None);
            return Ok(Some(4));
        };
        self.note(None);
        let refusal = if mine {
            let output = self.maintainer(&["confirm", "--", &key.prefix]).await?;
            (output.code != 0).then(|| output.detail())
        } else {
            self.reject(&key.prefix).await?
        };
        if let Some(refusal) = refusal {
            if let Some(code) = self.answered(&key.prefix).await? {
                return Ok(code);
            }
            return Err(Error::refused(format!(
                "the daemon did not take the answer ({refusal}); the key still waits: run `{}` again",
                self.resume
            )));
        }
        if !mine {
            println!(
                "Removed: nobody can use that key. If you did not make it, someone else had your link."
            );
            return Ok(None);
        }
        // The yes is given, whatever the next read says.
        let done = self.read().await.ok();
        let now = done.as_ref().and_then(|keys| keys.find(&key.prefix));
        println!("Done. {}", what_it_does(now.unwrap_or(key)));
        Ok(Some(0))
    }

    /// Remove a key only while it still waits: another window may be saying
    /// yes to it at this moment. `Some`: why it was not removed.
    async fn reject(&self, prefix: &str) -> Result<Option<String>> {
        match system::host(&self.tier, &["--host-reject", prefix]).await {
            Ok(answer) if answer["removed"] == true => Ok(None),
            Ok(_) => Ok(Some("it no longer waits".into())),
            // An image from before `--host-reject`. Its `revoke` ends a key
            // in any state, so look at the key right before.
            Err(error) if error.message.contains("usage: ") => {
                let keys = self.read().await?;
                if keys.find(prefix).is_none_or(|key| key.state != "pending") {
                    return Ok(Some("it no longer waits".into()));
                }
                let output = self.maintainer(&["revoke", "--", prefix]).await?;
                Ok((output.code != 0).then(|| output.detail()))
            }
            Err(error) => Ok(Some(error.message)),
        }
    }

    /// Whether another window decided about the key meanwhile, and what is
    /// left to do then: `Some(Some(0))` it works, `Some(None)` it is gone.
    async fn answered(&self, prefix: &str) -> Result<Option<Option<u8>>> {
        let keys = self.read().await?;
        Ok(match keys.find(prefix) {
            Some(key) if key.state == "active" => {
                println!(
                    "Another window already answered. Done. {}",
                    what_it_does(key)
                );
                Some(Some(0))
            }
            Some(key) if key.state == "pending" => None,
            _ => {
                println!("Another window already answered: this key was removed.");
                Some(None)
            }
        })
    }

    /// `--replace`: one question. `None`: every key is gone, make a new one.
    async fn replace(&mut self, keys: &Keys) -> Result<Option<u8>> {
        let active = keys.active();
        if let [key] = active.as_slice() {
            let question = format!(
                "Replace {}? It stops working, and every browser it signed in is signed out within seconds. [y/N]: ",
                quoted(&key.label)
            );
            let prefix = key.prefix.clone();
            let answer = self.terminal.ask(&question).await;
            return match self.asked(answer)? {
                Answer::Line(line) if matches!(line.to_lowercase().as_str(), "y" | "yes") => {
                    self.remove(&["revoke", "--", &prefix]).await?;
                    println!("Removed.");
                    Ok(None)
                }
                _ => {
                    println!("Nothing changed.");
                    Ok(Some(0))
                }
            };
        }
        println!(
            "Which key do you want to remove? Every browser it signed in is signed out within seconds."
        );
        for (index, key) in active.iter().enumerate() {
            println!(
                "  {}  {}, {}",
                index + 1,
                quoted(&key.label),
                last_used(key)
            );
        }
        let chosen: Vec<(String, String)> = active
            .iter()
            .map(|k| (k.prefix.clone(), quoted(&k.label)))
            .collect();
        let answer = self
            .terminal
            .ask("Type its number, or all to remove every key and make a new one. Enter changes nothing: ")
            .await;
        let line = match self.asked(answer)? {
            Answer::Line(line) => line.to_lowercase(),
            Answer::Closed => String::new(),
        };
        if line == "all" {
            self.remove(&["reset", "--yes"]).await?;
            println!("Removed.");
            return Ok(None);
        }
        let Some((prefix, label)) = line
            .parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| chosen.get(n))
        else {
            println!("Nothing changed.");
            return Ok(Some(0));
        };
        self.remove(&["revoke", "--", prefix]).await?;
        println!(
            "Removed {label}. To add a new key: Console, Settings, Your passkeys, Add another device."
        );
        Ok(Some(0))
    }

    /// `--replace` goes on only from a question that was really asked.
    fn asked(&self, answer: std::io::Result<Answer>) -> Result<Answer> {
        answer.map_err(|error| {
            Error::refused(format!(
                "this terminal cannot ask ({error}). Nothing changed: run `{} --replace` in another terminal",
                self.resume
            ))
        })
    }

    async fn remove(&self, args: &[&str]) -> Result<()> {
        let output = self.maintainer(args).await?;
        if output.code == 0 {
            return Ok(());
        }
        Err(Error::refused(format!(
            "the key was not removed ({}): run `{} --replace` again",
            output.detail(),
            self.resume
        )))
    }

    async fn link(&mut self, lead: &str) -> Result<Wait> {
        let output = self.maintainer(&["enrol-code", "--no-wait"]).await?;
        let code = output
            .out
            .lines()
            .find_map(|line| line.strip_prefix("One-time enrolment code: "))
            .map(str::trim)
            .filter(|code| {
                output.code == 0
                    && !code.is_empty()
                    && code.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .map(str::to_owned);
        let Some(code) = code else {
            // Another window may have made a key since the state was read.
            if self
                .read()
                .await
                .is_ok_and(|keys| keys.waiting().is_some() || keys.any_active())
            {
                return Ok(Wait::Changed);
            }
            for text in [&output.out, &output.err] {
                if !text.trim().is_empty() {
                    println!("{}", text.trim_end());
                }
            }
            return Err(Error::refused(format!(
                "no code could be made; run `{}` again",
                self.resume
            )));
        };
        let signin = system::signin_code(&self.tier, self.port).await;
        for line in link_text(&self.origin, &code, signin.as_deref(), lead) {
            println!("{line}");
        }
        let life = if signin.is_some() {
            SIGNIN_LIFE
        } else {
            CODE_LIFE
        };
        self.wait(&hex_hash(&code), life).await
    }

    async fn wait(&mut self, hash: &str, life: Duration) -> Result<Wait> {
        let started = Instant::now();
        // The offer of a new link is on screen: from here an Enter takes it.
        let mut offered = false;
        let mut away = false;
        loop {
            tokio::select! {
                answer = self.terminal.next() => match answer {
                    Answer::Closed => return Ok(Wait::Closed),
                    Answer::Line(_) if offered => return Ok(Wait::NewLink),
                    // Before that an Enter is only an Enter: a new link would
                    // end the one that may just be open.
                    Answer::Line(_) => continue,
                },
                () = tokio::time::sleep(pace(started.elapsed(), offered)) => {}
            }
            let elapsed = started.elapsed();
            let keys = match self.read().await {
                Ok(keys) => {
                    if away {
                        away = false;
                        println!("It is back. Still waiting for the key.");
                    }
                    Some(keys)
                }
                Err(_) => {
                    if !away {
                        away = true;
                        println!("The daemon does not answer. Waiting for it.");
                    }
                    None
                }
            };
            match keys.map_or_else(
                || stay_or_offer(elapsed, life),
                |keys| look(&keys, code_id(hash), elapsed, life),
            ) {
                Look::Stay => {}
                Look::Changed => return Ok(Wait::Changed),
                Look::Superseded => return Ok(Wait::Superseded),
                Look::Removed => {
                    println!("Another window already answered: the key was removed.");
                    return Ok(Wait::NewLink);
                }
                Look::RunOut if !offered => {
                    offered = true;
                    self.terminal
                        .offer("The link has run out. Press Enter for a new one:\n");
                }
                Look::Burnt if !offered => {
                    offered = true;
                    println!(
                        "The key code was typed wrong {TRIES} times, so it no longer works. If that was not you, someone else tried."
                    );
                    self.terminal.offer("Press Enter for a new link:\n");
                }
                Look::RunOut | Look::Burnt => {}
            }
        }
    }
}

/// One look at the bank while a link is out.
#[derive(Debug, PartialEq)]
enum Look {
    Stay,
    /// A key exists: ask about it, or say that it works.
    Changed,
    Superseded,
    /// Our code was used, and the key it made is gone again.
    Removed,
    Burnt,
    RunOut,
}

/// How long until the next look. A code past its life brings no key any more,
/// but another window may, so the look only gets rarer.
fn pace(elapsed: Duration, offered: bool) -> Duration {
    if offered && elapsed >= CODE_LIFE {
        REST
    } else {
        POLL
    }
}

fn stay_or_offer(elapsed: Duration, life: Duration) -> Look {
    if elapsed >= life {
        Look::RunOut
    } else {
        Look::Stay
    }
}

fn look(keys: &Keys, id: &str, elapsed: Duration, life: Duration) -> Look {
    if keys.waiting().is_some() || keys.any_active() {
        return Look::Changed;
    }
    // An older image does not tell the codes.
    let Some(codes) = &keys.codes else {
        return stay_or_offer(elapsed, life);
    };
    match codes.iter().find(|code| code.id == id) {
        Some(code) if code.failed >= TRIES => Look::Burnt,
        Some(_) => stay_or_offer(elapsed, life),
        None if !codes.is_empty() => Look::Superseded,
        // A code that ran out may be cleared away without having been used.
        None if elapsed >= CODE_LIFE => Look::RunOut,
        None => Look::Removed,
    }
}

fn what_it_does(key: &Key) -> String {
    let label = quoted(&key.label);
    match key.signs_in {
        Some(true) => {
            format!("{label} signs you in to the Console and signs your Board messages and roles.")
        }
        Some(false) => format!(
            "{label} signs your Board messages and roles. To sign in with it too: Console, Settings, Your passkeys."
        ),
        None => format!("{label} works now."),
    }
}

/// The link and the one line for a person who cannot open it.
fn link_text(origin: &str, code: &str, signin: Option<&str>, lead: &str) -> Vec<String> {
    let mut lines = vec![String::new(), lead.to_owned(), String::new()];
    let signin_part = signin.map(|s| format!("code={s}&")).unwrap_or_default();
    lines.push(format!(
        "  {origin}/ui/#/signin?{signin_part}to=settings&key={code}"
    ));
    lines.push(String::new());
    lines.push(format!(
        "It works once, for {} minutes. Do not share it.",
        if signin.is_some() { 5 } else { 10 }
    ));
    lines.push(match signin {
        Some(signin) => format!(
            "Cannot open it? Go to {origin}/ui/ and type the sign-in code {signin}, then in Settings the key code {code}."
        ),
        None => format!(
            "The page asks you to sign in first: sign in as the owner of this bank. Cannot open the link? Go to {origin}/ui/, sign in, and type the key code {code} in Settings, Your passkeys."
        ),
    });
    if let Some(port) = localhost_port(origin) {
        match ssh_target(
            std::env::var("SSH_CONNECTION").ok().as_deref(),
            std::env::var("USER").ok().as_deref(),
        ) {
            Some(target) => {
                lines.push(
                    "The link opens only in a browser on this computer. To open it on your own computer, run this there first and leave it running:".into(),
                );
                lines.push(format!("  ssh -L {port}:localhost:{port} {target}"));
            }
            None => lines.push(format!(
                "The link opens only in a browser on this computer. Another way: {GUIDE}"
            )),
        }
    }
    lines.push("Waiting for the key. Ctrl-C stops; nothing is lost.".into());
    lines
}

fn localhost_port(origin: &str) -> Option<u16> {
    let rest = origin.strip_prefix("http://localhost")?;
    match rest.strip_prefix(':') {
        Some(port) => port.parse().ok(),
        None => rest.is_empty().then_some(80),
    }
}

/// `user@host` (and `-p` for another port) of the ssh session this runs in:
/// `SSH_CONNECTION` is "client-address client-port server-address server-port".
fn ssh_target(connection: Option<&str>, user: Option<&str>) -> Option<String> {
    let mut fields = connection?.split(' ').skip(2);
    let host = fields.next()?.parse::<std::net::IpAddr>().ok()?.to_string();
    let port: u16 = fields.next()?.parse().ok()?;
    let user = user.filter(|u| {
        !u.is_empty()
            && !u.starts_with('-')
            && u.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })?;
    Some(if port == 22 {
        format!("{user}@{host}")
    } else {
        format!("-p {port} {user}@{host}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_older_image_still_gives_name_and_state() {
        let keys = Keys::read(&json!({"keys": [
            {"prefix": "fixture-key1", "label": "Laptop", "state": "pending"}
        ]}))
        .unwrap();
        let key = keys.waiting().unwrap();
        assert_eq!((key.created_at, key.signs_in), (None, None));
        assert_eq!(keys.codes, None);
        assert_eq!(waiting_line(key), "\"Laptop\" waits for your answer");
        assert_eq!(what_it_does(key), "\"Laptop\" works now.");
        assert!(Keys::read(&json!({"keys": null})).is_none());
    }

    #[test]
    fn one_look_at_the_bank_says_what_became_of_the_link() {
        let life = SIGNIN_LIFE;
        let early = Duration::from_secs(10);
        let bank =
            |keys: Value, codes: Value| Keys::read(&json!({"keys": keys, "codes": codes})).unwrap();
        let mine = |failed: i64| json!([{"id": "mine", "failed_attempts": failed}]);
        let at = |keys: &Keys, elapsed| look(keys, "mine", elapsed, life);
        let open = bank(json!([]), mine(0));
        assert_eq!(at(&open, early), Look::Stay);
        assert_eq!(at(&open, life), Look::RunOut);
        assert_eq!(at(&bank(json!([]), mine(4)), early), Look::Stay);
        assert_eq!(at(&bank(json!([]), mine(5)), early), Look::Burnt);
        // Another window's code replaced ours; ours was used and its key removed.
        let other = json!([{"id": "other", "failed_attempts": 0}]);
        assert_eq!(at(&bank(json!([]), other.clone()), early), Look::Superseded);
        assert_eq!(at(&bank(json!([]), json!([])), early), Look::Removed);
        // A key counts whichever link made it, also after ours has run out.
        for state in ["pending", "active"] {
            let key = json!([{"prefix": "k", "label": "l", "state": state}]);
            assert_eq!(at(&bank(key.clone(), json!([])), early), Look::Changed);
            assert_eq!(at(&bank(key, other.clone()), life), Look::Changed);
        }
        let gone = json!([{"prefix": "k", "label": "l", "state": "revoked"}]);
        assert_eq!(at(&bank(gone, mine(0)), early), Look::Stay);
        // A code cleared away after its life was not used by anybody.
        assert_eq!(at(&bank(json!([]), json!([])), CODE_LIFE), Look::RunOut);
        // An older image tells no codes: only time decides.
        let old = Keys::read(&json!({"keys": []})).unwrap();
        assert_eq!(at(&old, early), Look::Stay);
        assert_eq!(at(&old, life), Look::RunOut);
    }

    #[test]
    fn the_bank_is_watched_for_as_long_as_the_command_waits() {
        for (elapsed, offered, pause) in [
            (Duration::ZERO, false, POLL),
            // The offer is out, and the code itself may still bring a key.
            (SIGNIN_LIFE, true, POLL),
            (CODE_LIFE, true, REST),
            (CODE_LIFE * 100, true, REST),
        ] {
            assert_eq!(pace(elapsed, offered), pause, "{elapsed:?} {offered}");
        }
    }

    #[test]
    fn a_label_cannot_drive_the_terminal() {
        assert_eq!(quoted("a\u{1b}[2J\nb"), "\"a\u{fffd}[2J\u{fffd}b\"");
    }

    #[test]
    fn the_link_holds_the_codes_in_its_fragment_only() {
        let text = link_text(
            "https://console.example.com:8443",
            "ABCDEFGHJK",
            Some("ABCD-EFGH-JKMN"),
            "Open this link in your browser to make your key:",
        );
        assert_eq!(
            text[3],
            "  https://console.example.com:8443/ui/#/signin?code=ABCD-EFGH-JKMN&to=settings&key=ABCDEFGHJK"
        );
        assert!(text.iter().any(|l| l.contains("for 5 minutes")));
        let (before, _) = text[3].split_once('#').unwrap();
        assert!(!before.contains("ABCD"));
        let alone = link_text("https://console.example.com", "ABCDEFGHJK", None, "x");
        assert_eq!(
            alone[3],
            "  https://console.example.com/ui/#/signin?to=settings&key=ABCDEFGHJK"
        );
        assert!(alone.iter().any(|l| l.contains("for 10 minutes")));
    }

    #[test]
    fn a_localhost_link_over_ssh_comes_with_the_tunnel_that_opens_it() {
        assert_eq!(localhost_port("http://localhost:8765"), Some(8765));
        assert_eq!(localhost_port("http://localhost"), Some(80));
        assert_eq!(localhost_port("https://localhost.example.com"), None);
        let session = Some("10.0.0.5 50000 10.0.0.9 22");
        assert_eq!(
            ssh_target(session, Some("owner")).as_deref(),
            Some("owner@10.0.0.9")
        );
        assert_eq!(
            ssh_target(Some("10.0.0.5 50000 10.0.0.9 2222"), Some("owner")).as_deref(),
            Some("-p 2222 owner@10.0.0.9")
        );
        for user in [
            None,
            Some(""),
            Some("-oProxyCommand=x"),
            Some("a b"),
            Some("a;b"),
        ] {
            assert_eq!(ssh_target(session, user), None, "{user:?}");
        }
        for connection in [None, Some(""), Some("a b c d"), Some("10.0.0.5 1 host 22")] {
            assert_eq!(
                ssh_target(connection, Some("owner")),
                None,
                "{connection:?}"
            );
        }
    }

    #[test]
    fn ages_are_plain_words() {
        for (seconds, text) in [
            (-5.0, "just now"),
            (59.0, "just now"),
            (60.0, "1 minute ago"),
            (7200.0, "2 hours ago"),
            (8.5 * 86400.0, "8 days ago"),
        ] {
            assert_eq!(ago(seconds), text);
        }
        assert!(moment(f64::NAN).is_none());
        assert!(moment(1_797_000_000.0).unwrap().contains(" 2026, "));
    }
}
