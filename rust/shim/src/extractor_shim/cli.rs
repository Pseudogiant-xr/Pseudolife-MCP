use super::{
    config::{Config, Kind},
    json,
};
use process_wrap::tokio::*;
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::PathBuf,
    process::Stdio,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug)]
pub(super) struct Failure {
    pub message: String,
    pub sign_in: bool,
}
impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            sign_in: false,
        }
    }
}
impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        e.to_string().into()
    }
}

pub(super) fn sign_in(kind: Kind, text: &str) -> bool {
    let pattern = if kind == Kind::Claude {
        r"(?i)failed to authenticate|authentication_error|authentication_failed|oauth (?:token|session)|not logged in|please run /login|please log ?in again|invalid api key|\bunauthori[sz]ed\b|api error: 401\b"
    } else {
        r"(?i)not logged in|codex login|\bunauthori[sz]ed\b|token_expired|token (?:has )?expired|could not be refreshed|incorrect api key|invalid_api_key"
    };
    regex::Regex::new(pattern)
        .expect("static regex")
        .is_match(text)
}

pub(super) fn strip_fence(s: &str) -> String {
    let re = regex::Regex::new(r"(?s)^\s*```(?:json)?\s*(.*?)\s*```\s*$").expect("static regex");
    re.captures(s)
        .map(|m| m[1].trim().to_owned())
        .unwrap_or_else(|| s.trim().to_owned())
}

fn bounded(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.into();
    }
    format!(
        "{} ... {}",
        json::head(s, n / 3),
        s.chars()
            .skip(s.chars().count() - (n - n / 3 - 5))
            .collect::<String>()
    )
}

fn cli_output(kind: Kind, out: &str, err: &str) -> (String, String) {
    let mut streams = vec![];
    let mut events = 0;
    for (name, raw) in [("stdout", out), ("stderr", err)] {
        let mut text = raw.trim().to_owned();
        if name == "stdout" {
            if kind == Kind::Claude {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    let v = if json::truth(&v["result"]) {
                        &v["result"]
                    } else {
                        &v["error"]
                    };
                    if json::truth(v) {
                        text = json::text(v);
                    }
                }
            } else {
                text = text
                    .lines()
                    .filter(|l| {
                        if l.trim_start().starts_with('{') {
                            events += 1;
                            false
                        } else {
                            true
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
            }
        }
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !text.is_empty() {
            streams.push((name, text));
        }
    }
    let full = streams
        .iter()
        .map(|(_, s)| s.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let limit = 480 / streams.len().max(1);
    let mut detail = streams
        .iter()
        .map(|(name, s)| format!("{name}: {}", bounded(s, limit)))
        .collect::<Vec<_>>()
        .join("; ");
    if detail.is_empty() {
        detail = if events > 0 {
            format!(
                "(no message: stdout had {events} JSON events and none an error; stderr was empty)"
            )
        } else {
            "(no output on stdout or stderr)".into()
        };
    }
    (detail, full)
}

enum ReplyError {
    Failed(String),
    Missing(String),
    Malformed(String),
}

fn codex_reply(out: &str) -> Result<String, ReplyError> {
    let mut reply = None;
    for line in out.lines() {
        let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        match ev["type"].as_str() {
            Some("turn.failed" | "error") => {
                let msg = if json::truth(&ev["error"]["message"]) {
                    json::text(&ev["error"]["message"])
                } else if json::truth(&ev["message"]) {
                    json::text(&ev["message"])
                } else {
                    json::head(&json::dumps(&ev, true), 200)
                };
                return Err(ReplyError::Failed(format!("codex exec failed: {msg}")));
            }
            Some("item.completed") if ev["item"]["type"] == "agent_message" => {
                reply = Some(ev["item"]["text"].clone())
            }
            _ => {}
        }
    }
    let reply = reply.ok_or_else(|| {
        ReplyError::Missing(format!(
            "codex exec produced no agent_message (stream: {})",
            json::repr(&json::head(out, 200))
        ))
    })?;
    if json::truth(&reply) && !reply.is_string() {
        return Err(ReplyError::Malformed(format!(
            "'{}' object has no attribute 'strip'",
            json::typename(&reply)
        )));
    }
    Ok(strip_fence(reply.as_str().unwrap_or("")))
}

/// Flags that keep each `claude -p` call apart from the user's own Claude
/// Code setup. `--safe-mode` loads none of their own hooks, installed plugins
/// (the Pseudolife plugin's own hooks included), CLAUDE.md files or skills
/// (administrator-managed settings and plugins still apply), while sign-in (subscription login, API key, `apiKeyHelper`) works as
/// usual; `--no-session-persistence` keeps the calls out of the user's
/// session transcripts. The Codex arguments isolate the same way.
pub(super) const CLAUDE_ISOLATION: [&str; 2] = ["--safe-mode", "--no-session-persistence"];

/// Environment every `claude -p` call runs with, set after the managed-mode
/// scrub so it always applies. Prompt caching is off: each extraction prompt
/// ends in its own batch's notes and known facts, so a call's cache entry is
/// almost never read back, and on a Claude subscription the CLI writes it at
/// the one-hour rate (twice the input price). Measured on 7 December 2026
/// (Claude CLI 2.1.337, claude-opus-5-5, five claims calls per setting):
/// $0.243 with the default cache, $0.166 with a five-minute one, $0.165 with
/// caching off. A CLI that predates the variable ignores it.
pub(super) const CLAUDE_CHILD_ENV: [(&str, &str); 1] = [("DISABLE_PROMPT_CACHING", "1")];

/// The isolation flag a Claude CLI too old to know it refused: a stderr line
/// that is exactly its option parser's `error: unknown option '<flag>'`, so
/// the same words quoted inside another failure never count.
pub(super) fn refused_isolation_flag(stderr: &str) -> Option<&'static str> {
    CLAUDE_ISOLATION.into_iter().find(|flag| {
        let refusal = format!("error: unknown option '{flag}'");
        stderr.lines().any(|line| line.trim() == refusal)
    })
}

/// The one log line for a refused isolation flag: what it costs and the fix.
pub(super) fn isolation_notice(flag: &str, retry_after: std::time::Duration) -> String {
    let cost = if flag == "--safe-mode" {
        "extractor calls run with the user's Claude Code hooks, installed plugins and CLAUDE.md files"
    } else {
        "each extractor call leaves a session transcript under ~/.claude/projects"
    };
    let secs = (retry_after.as_secs_f64() * 1000.0).round() / 1000.0;
    format!(
        "claude shim: this Claude CLI does not accept {flag}, so {cost}; update the Claude CLI on the shim host (`claude update`). The shim offers {flag} again every {secs} seconds, so no restart is needed"
    )
}

/// What one shim's serialized calls carry from call to call.
#[derive(Default)]
pub(super) struct Calls {
    /// Isolation flags this CLI refused, and when. A refused flag is left out
    /// until the health interval has passed, then offered again, so a CLI
    /// updated under a running shim regains isolation without a restart.
    refused: std::collections::BTreeMap<&'static str, std::time::Instant>,
    /// Flags already reported in the log, so the notice is one line each.
    reported: std::collections::BTreeSet<&'static str>,
}

impl Calls {
    /// The isolation flags to pass on this call.
    pub(super) fn isolation(&mut self, retry_after: std::time::Duration) -> Vec<&'static str> {
        self.refused.retain(|_, at| at.elapsed() < retry_after);
        CLAUDE_ISOLATION
            .into_iter()
            .filter(|flag| !self.refused.contains_key(flag))
            .collect()
    }
    /// Records a refused flag; true when it has not been reported before.
    pub(super) fn refuse(&mut self, flag: &'static str) -> bool {
        self.refused.insert(flag, std::time::Instant::now());
        self.reported.insert(flag)
    }
}

/// One call's system prompt in a file only this user can read, removed after
/// the call. It never goes on the command line, which other accounts can list.
pub(super) struct Instructions(PathBuf);
impl Instructions {
    pub fn new(text: &str) -> Result<Self, std::io::Error> {
        let path =
            std::env::temp_dir().join(format!("extractor-shim-instr-{}.md", uuid::Uuid::new_v4()));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        private_mode(&mut opts);
        let mut file = opts.open(&path)?;
        let written = Self(path);
        file.write_all(text.as_bytes())?;
        Ok(written)
    }
}

/// A file these options create is readable by its owner only.
fn private_mode(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = options;
}
impl Drop for Instructions {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Runs the CLI once with `args`, writing `payload` to its stdin.
async fn run(
    c: &Config,
    args: &[String],
    payload: &str,
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>), Failure> {
    let mut command = CommandWrap::with_new(&c.cli, |cmd| {
        if let Some(cwd) = &c.cwd {
            cmd.current_dir(cwd);
        }
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if c.managed {
            for (k, _) in std::env::vars_os() {
                let name = k.to_string_lossy();
                if ["CLAUDECODE", "CLAUDE_PID", "CLAUDE_EFFORT"].contains(&name.as_ref())
                    || name.starts_with("CLAUDE_CODE_")
                    || name.starts_with("CLAUDE_AGENT_SDK_")
                {
                    cmd.env_remove(k);
                }
            }
        }
        if c.kind == Kind::Claude {
            cmd.envs(CLAUDE_CHILD_ENV);
        }
    });
    command.wrap(KillOnDrop);
    #[cfg(unix)]
    command.wrap(ProcessSession);
    #[cfg(windows)]
    {
        let mut flags = CreationFlags(Default::default());
        flags.0.0 = 0x08000000; // CREATE_NO_WINDOW, also preserved by JobObject.
        command.wrap(flags);
        command.wrap(JobObject);
    }
    let mut child = command.spawn()?;
    let mut stdin = child.stdin().take().expect("piped stdin");
    let mut stdout = child.stdout().take().expect("piped stdout");
    let mut stderr = child.stderr().take().expect("piped stderr");
    let mut out = Vec::new();
    let mut err = Vec::new();
    let result = tokio::time::timeout(c.timeout, async {
        let input = async {
            let result = stdin.write_all(payload.as_bytes()).await;
            drop(stdin);
            match result {
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
                other => other,
            }
        };
        let (_, _, _, status) = tokio::try_join!(
            input,
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err),
            child.wait()
        )?;
        Ok::<_, std::io::Error>(status)
    })
    .await;
    let status = match result {
        Ok(Ok(s)) => s,
        result => {
            // The group/job remains owned until it is killed and reaped; the
            // request mutex cannot be released while descendants still run.
            let _ = Box::into_pin(child.kill()).await;
            if let Ok(Err(e)) = result {
                return Err(e.into());
            }
            let argv = std::iter::once(c.cli.to_string_lossy().into_owned())
                .chain(args.iter().cloned())
                .map(|s| json::repr(&s))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "Command '[{argv}]' timed out after {} seconds",
                crate::float_repr::finite_float(c.timeout.as_secs_f64()).expect("finite timeout")
            )
            .into());
        }
    };
    Ok((status, out, err))
}

pub(super) async fn call(
    c: &Config,
    calls: &mut Calls,
    system: &str,
    user: &str,
    model: &str,
    effort: Option<&str>,
) -> Result<String, Failure> {
    let shipped = include_str!("../../../../evals/prompts/assistant_facts_provenance.txt")
        .replace("\r\n", "\n");
    let system = match c.system.as_deref().filter(|s| !s.is_empty()) {
        Some(override_) if system.starts_with(&shipped) => {
            format!("{override_}{}", &system[shipped.len()..])
        }
        _ => system.into(),
    };
    let mut args: Vec<String> = if c.kind == Kind::Claude {
        [
            "-p",
            "--model",
            model,
            "--output-format",
            "json",
            "--strict-mcp-config",
            "--mcp-config",
            "{\"mcpServers\":{}}",
            "--tools",
            "",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    } else {
        [
            "exec",
            "--model",
            model,
            "--json",
            "--sandbox",
            "read-only",
            "--ephemeral",
            "--ignore-user-config",
            "--skip-git-repo-check",
            "-c",
            "features.hooks=false",
            "-c",
            "web_search=disabled",
            "-c",
            "features.shell_tool=false",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    };
    // The isolation flags go here, decided per attempt (see `Calls`).
    let isolation_at = args.len();
    if let Some(effort) = effort.or(c.effort.as_deref()).filter(|s| !s.is_empty()) {
        if c.kind == Kind::Claude {
            args.extend(["--effort".into(), effort.into()]);
        } else {
            args.extend(["-c".into(), format!("model_reasoning_effort={effort}")]);
        }
    }
    // Held until the CLI has ended, retries included.
    let mut prompt = None;
    if !system.is_empty() {
        // Codex: match Path.write_text's native newline translation.
        let file = Instructions::new(&if c.kind == Kind::Codex && cfg!(windows) {
            system.replace('\n', "\r\n")
        } else {
            system
        })?;
        let path = file.0.display();
        args.extend(if c.kind == Kind::Claude {
            ["--system-prompt-file".into(), path.to_string()]
        } else {
            ["-c".into(), format!("model_instructions_file={path}")]
        });
        prompt = Some(file);
    }
    if c.kind == Kind::Codex {
        args.push("-".into());
    }
    // Decided once per call: a flag refused during this call stays out of its
    // retries whatever the retry interval (a zero --health-ttl included).
    let mut isolation = if c.kind == Kind::Claude {
        calls.isolation(c.ttl)
    } else {
        vec![]
    };
    let (status, out, err) = loop {
        let mut argv = args.clone();
        argv.splice(
            isolation_at..isolation_at,
            isolation.iter().map(|flag| (*flag).to_owned()),
        );
        let (status, out, err) = run(c, &argv, user).await?;
        if !status.success()
            && let Some(flag) = refused_isolation_flag(&String::from_utf8_lossy(&err))
                .filter(|flag| isolation.contains(flag))
        {
            isolation.retain(|offered| *offered != flag);
            if calls.refuse(flag) {
                log(c, &isolation_notice(flag, c.ttl));
            }
            continue;
        }
        break (status, out, err);
    };
    let out = String::from_utf8_lossy(&out);
    drop(prompt);
    let err = String::from_utf8_lossy(&err);
    if !status.success() {
        let (mut detail, mut full) = cli_output(c.kind, &out, &err);
        if c.kind == Kind::Codex {
            match codex_reply(&out) {
                Err(ReplyError::Failed(message)) => {
                    detail = message.clone();
                    full = message;
                }
                Err(ReplyError::Malformed(message)) => return Err(message.into()),
                _ => {}
            }
        }
        let prefix = if c.kind == Kind::Claude {
            "claude -p"
        } else {
            "codex exec"
        };
        #[cfg(unix)]
        let rc = {
            use std::os::unix::process::ExitStatusExt;
            status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(1))
        };
        #[cfg(windows)]
        let rc = status.code().unwrap_or(-1);
        return Err(Failure {
            message: format!("{prefix} rc={rc}: {detail}"),
            sign_in: sign_in(c.kind, &full),
        });
    }
    if c.kind == Kind::Codex {
        return codex_reply(&out).map_err(|error| {
            let message = match error {
                ReplyError::Failed(s) | ReplyError::Missing(s) | ReplyError::Malformed(s) => s,
            };
            Failure {
                sign_in: sign_in(c.kind, &message),
                message,
            }
        });
    }
    let value = serde_json::from_str::<Value>(&out)
        .map_err(|e| Failure::from(super::decode_error(&out, e)))?;
    if !value.is_object() {
        return Err(format!("'{}' object has no attribute 'get'", json::typename(&value)).into());
    }
    if json::truth(&value["is_error"]) {
        let result = json::text(&value["result"]);
        return Err(Failure {
            message: format!("claude -p error result: {}", json::head(&result, 400)),
            sign_in: sign_in(c.kind, &result),
        });
    }
    let result = &value["result"];
    if json::truth(result) && !result.is_string() {
        return Err(format!(
            "'{}' object has no attribute 'strip'",
            json::typename(result)
        )
        .into());
    }
    Ok(strip_fence(result.as_str().unwrap_or("")))
}

/// One line on stdout and in the log file, each best effort: a request that
/// logs must not fail because nobody reads the shim's output any more.
pub(super) fn log(c: &Config, line: &str) {
    let _ = writeln!(std::io::stdout().lock(), "{line}");
    if let Some(path) = &c.log {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        private_mode(&mut options);
        if let Ok(mut f) = options.open(path) {
            let _ = writeln!(f, "{line}");
        }
    }
}

/// Keeps a log an earlier shim created to its owner, once at start. Only a
/// regular file: `--log` may name a device.
pub(super) fn keep_log_private(c: &Config) {
    #[cfg(unix)]
    if let Some(path) = c.log.as_ref().filter(|path| path.is_file())
        && let Ok(file) = OpenOptions::new().append(true).open(path)
        && let Ok(info) = file.metadata()
    {
        use std::os::unix::fs::PermissionsExt;
        if info.is_file() && info.permissions().mode() & 0o077 != 0 {
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
    }
    #[cfg(not(unix))]
    let _ = c;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_refused_isolation_flag_is_read_from_the_exact_cli_error() {
        assert_eq!(
            refused_isolation_flag("error: unknown option '--safe-mode'\n"),
            Some("--safe-mode")
        );
        assert_eq!(
            refused_isolation_flag("error: unknown option '--no-session-persistence'"),
            Some("--no-session-persistence")
        );
        // Near misses: another unknown option, a longer flag that starts with
        // ours, and the flag named in an unrelated failure.
        for stderr in [
            "error: unknown option '--verbose'",
            "error: unknown option '--safe-modes'",
            "wrapper failed; the last run said error: unknown option '--safe-mode'",
            "claude: error: unknown option '--safe-mode' (cached)",
            "error: option '--safe-mode' cannot be used with '--bare'",
            "API Error: 500 while running with --safe-mode",
            "",
        ] {
            assert_eq!(refused_isolation_flag(stderr), None, "{stderr}");
        }
    }

    #[test]
    fn a_refused_flag_is_left_out_until_the_retry_interval_passes() {
        let mut calls = Calls::default();
        let hour = Duration::from_secs(3600);
        assert_eq!(calls.isolation(hour), CLAUDE_ISOLATION);
        assert!(calls.refuse("--safe-mode"), "the first refusal is reported");
        assert_eq!(calls.isolation(hour), ["--no-session-persistence"]);
        // Offered again once the interval has passed (an updated CLI), and a
        // second refusal is not reported again.
        assert_eq!(calls.isolation(Duration::ZERO), CLAUDE_ISOLATION);
        assert!(!calls.refuse("--safe-mode"));
    }

    #[test]
    fn the_notice_names_the_cost_and_the_fix() {
        let notice = isolation_notice("--safe-mode", Duration::from_secs(300));
        assert!(
            notice.contains("hooks, installed plugins and CLAUDE.md files"),
            "{notice}"
        );
        assert!(notice.contains("`claude update`"), "{notice}");
        assert!(notice.contains("every 300 seconds"), "{notice}");
        let notice = isolation_notice("--no-session-persistence", Duration::from_millis(2500));
        assert!(notice.contains("session transcript"), "{notice}");
        assert!(notice.contains("every 2.5 seconds"), "{notice}");
    }

    /// A fake `claude` that journals its argv and refuses the named flags the
    /// way the real CLI's option parser does.
    #[cfg(unix)]
    struct FakeClaude {
        dir: PathBuf,
    }

    #[cfg(unix)]
    impl FakeClaude {
        fn new(refuse: &[&str], fail_with: Option<&str>) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir =
                std::env::temp_dir().join(format!("claude-isolation-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            let journal = dir.join("journal");
            let mut script = format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '[%s]' \"$a\"; done >> '{}'\necho >> '{}'\nprintf '%s\\n' \"${{DISABLE_PROMPT_CACHING-unset}}\" >> '{}'\n",
                journal.display(),
                journal.display(),
                dir.join("caching").display()
            );
            // The prompt file the call names, as this run could read it.
            script += &format!(
                "for a in \"$@\"; do f=${{a#model_instructions_file=}}; case $f in */extractor-shim-instr-*) ls -l \"$f\" | cut -c1-10; cat \"$f\"; echo;; esac; done >> '{}'\n",
                dir.join("prompts").display()
            );
            for flag in refuse {
                script += &format!(
                    "for a in \"$@\"; do [ \"$a\" = '{flag}' ] && {{ echo \"error: unknown option '{flag}'\" >&2; exit 1; }}; done\n"
                );
            }
            if let Some(stderr) = fail_with {
                script += &format!("echo \"{stderr}\" >&2\nexit 1\n");
            }
            script += "printf '{\"result\":\"OK\"}'\n";
            let cli = dir.join("claude");
            fs::write(&cli, script).unwrap();
            fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
            Self { dir }
        }
        fn config(&self) -> Config {
            self.config_with(&[])
        }
        fn config_with(&self, extra: &[&str]) -> Config {
            let mut args: Vec<std::ffi::OsString> = vec![
                "claude".into(),
                "--cli".into(),
                self.dir.join("claude").into_os_string(),
                "--model".into(),
                "fixture".into(),
            ];
            args.extend(extra.iter().map(Into::into));
            super::super::config::parse(args).unwrap().unwrap()
        }
        /// The mode and text of every prompt file a run was given.
        fn prompts(&self) -> String {
            fs::read_to_string(self.dir.join("prompts")).unwrap_or_default()
        }
        fn argvs(&self) -> Vec<String> {
            fs::read_to_string(self.dir.join("journal"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }
        /// `DISABLE_PROMPT_CACHING` as each CLI run saw it (`unset` when absent).
        fn caching(&self) -> Vec<String> {
            fs::read_to_string(self.dir.join("caching"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    #[cfg(unix)]
    impl Drop for FakeClaude {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[cfg(unix)]
    const ISOLATED: &str = "[-p][--model][fixture][--output-format][json][--strict-mcp-config][--mcp-config][{\"mcpServers\":{}}][--tools][][--safe-mode][--no-session-persistence]";

    #[cfg(unix)]
    #[tokio::test]
    async fn each_claude_call_passes_the_isolation_flags() {
        let fake = FakeClaude::new(&[], None);
        let c = fake.config();
        let mut calls = Calls::default();
        assert_eq!(
            call(&c, &mut calls, "", "hi", "fixture", None)
                .await
                .unwrap(),
            "OK"
        );
        assert_eq!(
            call(&c, &mut calls, "sys", "hi", "fixture", Some("low"))
                .await
                .unwrap(),
            "OK"
        );
        let argvs = fake.argvs();
        assert_eq!(argvs.len(), 2);
        assert_eq!(argvs[0], ISOLATED);
        let with_prompt = format!("{ISOLATED}[--effort][low][--system-prompt-file][");
        assert!(argvs[1].starts_with(&with_prompt), "{}", argvs[1]);
    }

    /// Each call's system prompt, however long, reaches the CLI as a file
    /// only this user can read, and the file is gone afterwards.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_system_prompt_reaches_both_clis_in_a_private_file() {
        let long = "known fact ".repeat(3000);
        for kind in ["claude", "codex"] {
            let fake = FakeClaude::new(&["--safe-mode"], None);
            let c = super::super::config::parse(vec![
                kind.into(),
                "--cli".into(),
                fake.dir.join("claude").into_os_string(),
                "--model".into(),
                "fixture".into(),
            ])
            .unwrap()
            .unwrap();
            let mut calls = Calls::default();
            for system in ["known fact one", long.as_str()] {
                let _ = call(&c, &mut calls, system, "hi", "fixture", None).await;
            }
            // Claude ran three times: once more without the refused flag.
            let first = "-rw-------\nknown fact one\n";
            let expected = if kind == "claude" {
                format!("{first}{first}-rw-------\n{long}\n")
            } else {
                format!("{first}-rw-------\n{long}\n")
            };
            assert_eq!(fake.prompts(), expected, "{kind}");
            for argv in fake.argvs() {
                assert!(!argv.contains("known fact"), "{kind}: {argv}");
                let path = argv
                    .split(['[', ']', '='])
                    .find(|a| a.contains("shim-instr-"));
                assert!(!PathBuf::from(path.unwrap()).exists(), "{kind}: {argv}");
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_time_out_names_no_prompt() {
        use std::os::unix::fs::PermissionsExt;
        let fake = FakeClaude::new(&[], None);
        let cli = fake.dir.join("claude");
        fs::write(&cli, "#!/bin/sh\nexec sleep 30\n").unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        let c = fake.config_with(&["--call-timeout", "0.2"]);
        let mut calls = Calls::default();
        let error = call(&c, &mut calls, "known fact one", "hi", "fixture", None)
            .await
            .unwrap_err()
            .message;
        assert!(error.contains("timed out after 0.2 seconds"), "{error}");
        assert!(!error.contains("known fact"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn the_log_is_its_owners_only() {
        use std::os::unix::fs::PermissionsExt;
        let fake = FakeClaude::new(&[], None);
        let mode =
            |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let new = fake.dir.join("logs/new.log");
        let old = fake.dir.join("old.log");
        fs::write(&old, "earlier line\n").unwrap();
        fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();
        for path in [&new, &old] {
            let c = fake.config_with(&["--log", path.to_str().unwrap()]);
            keep_log_private(&c);
            log(&c, "a line");
            assert_eq!(mode(path), 0o600, "{}", path.display());
        }
        assert_eq!(fs::read_to_string(&old).unwrap(), "earlier line\na line\n");
        // A device stays as it is, and a missing log is not made here.
        let null = mode(std::path::Path::new("/dev/null"));
        keep_log_private(&fake.config_with(&["--log", "/dev/null"]));
        assert_eq!(mode(std::path::Path::new("/dev/null")), null);
        let missing = fake.dir.join("missing.log");
        keep_log_private(&fake.config_with(&["--log", missing.to_str().unwrap()]));
        assert!(!missing.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_that_refuses_a_flag_is_called_again_without_it() {
        let fake = FakeClaude::new(&["--safe-mode"], None);
        let c = fake.config();
        let mut calls = Calls::default();
        assert_eq!(
            call(&c, &mut calls, "", "hi", "fixture", None)
                .await
                .unwrap(),
            "OK"
        );
        // Later calls skip the refused flag straight away.
        assert_eq!(
            call(&c, &mut calls, "", "hi", "fixture", None)
                .await
                .unwrap(),
            "OK"
        );
        let without = ISOLATED.replace("[--safe-mode]", "");
        assert_eq!(
            fake.argvs(),
            [ISOLATED.to_owned(), without.clone(), without]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_zero_retry_interval_still_drops_the_flag_for_the_call() {
        // --health-ttl 0 expires a refusal at once; the call itself must not
        // offer the refused flag again, or it would loop forever.
        let fake = FakeClaude::new(&["--safe-mode"], None);
        let c = fake.config_with(&["--health-ttl", "0"]);
        let mut calls = Calls::default();
        let answer = tokio::time::timeout(
            Duration::from_secs(30),
            call(&c, &mut calls, "", "hi", "fixture", None),
        )
        .await
        .expect("the call ends");
        assert_eq!(answer.unwrap(), "OK");
        let without = ISOLATED.replace("[--safe-mode]", "");
        assert_eq!(fake.argvs(), [ISOLATED.to_owned(), without]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cli_that_refuses_both_flags_still_answers() {
        let fake = FakeClaude::new(&["--safe-mode", "--no-session-persistence"], None);
        let c = fake.config();
        let mut calls = Calls::default();
        assert_eq!(
            call(&c, &mut calls, "", "hi", "fixture", None)
                .await
                .unwrap(),
            "OK"
        );
        let argvs = fake.argvs();
        assert_eq!(argvs.len(), 3, "{argvs:?}");
        assert!(!argvs[2].contains("[--safe-mode]") && !argvs[2].contains("[--no-session"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn another_unknown_option_is_an_ordinary_failure() {
        let fake = FakeClaude::new(&[], Some("error: unknown option '--verbose'"));
        let c = fake.config();
        let mut calls = Calls::default();
        let error = call(&c, &mut calls, "", "hi", "fixture", None)
            .await
            .unwrap_err();
        assert!(
            error.message.contains("unknown option '--verbose'"),
            "{}",
            error.message
        );
        assert_eq!(fake.argvs(), [ISOLATED]);
        assert_eq!(calls.isolation(Duration::from_secs(3600)), CLAUDE_ISOLATION);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn each_claude_call_runs_with_prompt_caching_off() {
        let fake = FakeClaude::new(&[], None);
        let c = fake.config();
        let mut calls = Calls::default();
        call(&c, &mut calls, "sys", "hi", "fixture", None)
            .await
            .unwrap();
        assert_eq!(fake.caching(), ["1"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_managed_shim_also_runs_claude_with_prompt_caching_off() {
        let fake = FakeClaude::new(&[], None);
        let settings = fake.dir.join("shims.env");
        fs::write(&settings, "").unwrap();
        let (settings, log, receipts) = (
            settings.display().to_string(),
            fake.dir.join("shim.log").display().to_string(),
            fake.dir.join("receipts").display().to_string(),
        );
        let c = fake.config_with(&[
            "--env-file",
            &settings,
            "--log",
            &log,
            "--receipt-dir",
            &receipts,
        ]);
        assert!(c.managed);
        let mut calls = Calls::default();
        call(&c, &mut calls, "", "hi", "fixture", None)
            .await
            .unwrap();
        assert_eq!(fake.caching(), ["1"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_retry_without_a_refused_flag_also_runs_with_prompt_caching_off() {
        let fake = FakeClaude::new(&["--safe-mode"], None);
        let c = fake.config();
        let mut calls = Calls::default();
        call(&c, &mut calls, "", "hi", "fixture", None)
            .await
            .unwrap();
        assert_eq!(fake.caching(), ["1", "1"]);
    }

    // This only discriminates when the test process does not itself export
    // DISABLE_PROMPT_CACHING=1; the extractor contract harness seeds 0 and
    // records the Codex child's value, so it checks this robustly.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_call_is_left_alone() {
        let fake = FakeClaude::new(&[], None);
        let c = super::super::config::parse(vec![
            "codex".into(),
            "--cli".into(),
            fake.dir.join("claude").into_os_string(),
            "--model".into(),
            "fixture".into(),
        ])
        .unwrap()
        .unwrap();
        let mut calls = Calls::default();
        let _ = call(&c, &mut calls, "", "hi", "fixture", None).await;
        let inherited = std::env::var("DISABLE_PROMPT_CACHING").unwrap_or_else(|_| "unset".into());
        assert_eq!(fake.caching(), [inherited]);
    }
}
