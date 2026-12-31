//! Docker operator rerun and the stopped-daemon psql fallback.
use super::*;
use crate::pg::resolution;
use std::{ffi::OsString, io::Write, process::Stdio, time::Duration};
use tokio::io::AsyncWriteExt;

const POSTGRES: &str = "pseudolife-mcp-postgres";
const PSQL: &str = r#"psql -X -q -tA -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB""#;
const LIST: &str = include_str!("list_sql.sql");
const OLD_LIST: &str = include_str!("list_sql_v53.sql");
const LIST_ERROR: Refusal = Refusal::new(
    "the PostgreSQL container returned an invalid invite list response; update the daemon and PostgreSQL schema before listing again",
);

fn program(name: &str) -> Option<std::path::PathBuf> {
    let mut names = vec![name.to_owned()];
    if cfg!(windows) {
        names.extend(
            std::env::var("PATHEXT")
                .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
                .split(';')
                .filter(|ext| !ext.is_empty())
                .map(|ext| format!("{name}{ext}")),
        );
    }
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        for name in &names {
            let path = dir.join(name);
            if path.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if path.metadata().ok()?.permissions().mode() & 0o111 == 0 {
                        continue;
                    }
                }
                return Some(path);
            }
        }
    }
    None
}

pub(super) fn docker_available() -> bool {
    std::env::var_os("PSEUDOLIFE_DOCKER").is_some_and(|v| !v.is_empty())
        || program("docker").is_some()
}

fn docker() -> OsString {
    std::env::var_os("PSEUDOLIFE_DOCKER")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "docker".into())
}

/// The `tailscale` `expose status` would run, from `find_tailscale()`'s
/// answer: absent is no URL; an unsafe lookup requires an explicit --url.
fn tailscale_binary(lookup: Result<Option<String>, ()>) -> Result<Option<PathBuf>, Refusal> {
    lookup
        .map(|found| found.map(PathBuf::from))
        .map_err(|()| Refusal::new("tailscale could not be located safely from PATH; pass --url with the daemon origin to skip discovery"))
}

/// Discover an exposed origin before anything is written.
pub(super) async fn exposed_url(port: u32) -> Result<Option<String>, Refusal> {
    // `expose_cli.find_tailscale()`, as `expose status` finds it: absolute
    // PATH directories only, never the current directory.
    let Some(binary) = tailscale_binary(crate::cli::program_lookup::find_tailscale())? else {
        return Ok(None);
    };
    Ok(exposed_url_with(&binary, port).await)
}

/// What `expose status` reads from a `tailscale ... --json` answer: `None`
/// (no URL) for output that is not UTF-8 or nests more than
/// `expose_cli.JSON_DEPTH_LIMIT` brackets at once (`_read`, `_json`), else
/// the parsed value when it is JSON.
fn tailscale_json(output: &Output) -> Option<serde_json::Value> {
    if !output.utf8
        || crate::cli::pyjson::brackets_past(&output.stdout, crate::cli::pyjson::EXPOSE_DEPTH)
    {
        return None;
    }
    serde_json::from_str(&output.stdout).ok()
}

async fn exposed_url_with(binary: &std::path::Path, port: u32) -> Option<String> {
    let binary = binary.to_path_buf();
    let query = |args: &[&str]| {
        let mut command = vec![binary.clone().into_os_string()];
        command.extend(args.iter().map(|arg| OsString::from(*arg)));
        command
    };
    let status = tailscale_json(&capture(&query(&["status", "--json"]), None).await)?;
    if status["BackendState"] != "Running" {
        return None;
    }
    let serve = capture(&query(&["serve", "status", "--json"]), None).await;
    if serve.code != 0 {
        return None;
    }
    let serve = tailscale_json(&serve)?;
    if !ours(&serve, port) {
        return None;
    }
    let ip = capture(&query(&["ip", "-4"]), None).await;
    // `expose_cli._tailnet_ipv4`: an `ip -4` that is not UTF-8 counts as failed.
    let mut ips: Vec<&str> = if ip.code == 0 && ip.utf8 {
        ip.stdout.split_whitespace().collect()
    } else {
        Vec::new()
    };
    if let Some(own) = status["Self"]["TailscaleIPs"].as_array() {
        ips.extend(own.iter().filter_map(|ip| ip.as_str()));
    }
    let ip = ips
        .into_iter()
        .find(|ip| crate::cli::program_lookup::is_ipv4(ip))?;
    Some(format!("http://{ip}:{port}"))
}

fn ours(config: &serde_json::Value, port: u32) -> bool {
    let funnel = |v: &serde_json::Value| {
        v["AllowFunnel"].as_object().is_some_and(|m| {
            m.iter()
                .any(|(k, v)| k.ends_with(&format!(":{port}")) && truthy(v))
        })
    };
    if funnel(config)
        || config["Foreground"]
            .as_object()
            .is_some_and(|m| m.values().any(funnel))
    {
        return false;
    }
    let handler = &config["TCP"][port.to_string()];
    handler["TCPForward"] == format!("127.0.0.1:{port}")
        && !["TerminateTLS", "HTTPS", "HTTP", "ProxyProtocol"]
            .iter()
            .any(|key| truthy(&handler[*key]))
}

fn truthy(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(v) => *v,
        serde_json::Value::String(v) => !v.is_empty(),
        serde_json::Value::Number(v) => v.as_f64() != Some(0.0),
        serde_json::Value::Array(v) => !v.is_empty(),
        serde_json::Value::Object(v) => !v.is_empty(),
    }
}

struct Output {
    code: i32,
    stdout: String,
    stderr: String,
    /// Both streams were UTF-8 (`expose_cli.run_tailscale`'s `unreadable`
    /// flag is the opposite); the text above is decoded lossily either way.
    utf8: bool,
}

async fn capture(command: &[OsString], input: Option<&str>) -> Output {
    let mut process = tokio::process::Command::new(&command[0]);
    process
        .args(&command[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true);
    let result = async {
        let mut child = process.spawn()?;
        let stdin = child.stdin.take();
        let feed = async {
            if let Some(mut stdin) = stdin {
                let _ = stdin
                    .write_all(&super::super::super::text_bytes(input.unwrap_or("")))
                    .await;
            }
        };
        let (_, output) = tokio::join!(feed, child.wait_with_output());
        output
    };
    match tokio::time::timeout(Duration::from_secs(60), result).await {
        Ok(Ok(output)) => Output {
            code: resolution::exit_code(output.status),
            stdout: text(&output.stdout),
            stderr: text(&output.stderr),
            utf8: std::str::from_utf8(&output.stdout).is_ok()
                && std::str::from_utf8(&output.stderr).is_ok(),
        },
        other => Output {
            code: 127,
            stdout: String::new(),
            stderr: match other {
                Err(_) => "TimeoutExpired",
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                    "FileNotFoundError"
                }
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    "PermissionError"
                }
                _ => "OSError",
            }
            .into(),
            utf8: true,
        },
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

async fn psql(sql: &str) -> Output {
    let mut command: Vec<OsString> = ["docker", "exec", "-i", POSTGRES, "sh", "-c", PSQL]
        .into_iter()
        .map(Into::into)
        .collect();
    command[0] = docker();
    capture(&command, Some(&format!("{sql}\n"))).await
}

/// `_forward`: only options an image at invite version 2 (#1154) parses;
/// anything new here breaks every invite through it.
fn forward(args: &Args, url: Option<String>) -> Vec<OsString> {
    let mut out: Vec<String> = Vec::new();
    if args.list {
        out.push("--list".into());
    } else if let Some(name) = &args.revoke {
        out.extend(["--revoke".into(), name.clone(), "--yes".into()]);
    } else {
        out.push(args.name.clone().unwrap_or_default());
        if let Some(tier) = &args.tier {
            out.extend(["--tier".into(), tier.clone()]);
        }
        if let Some(board) = args.board {
            out.push(if board { "--board" } else { "--no-board" }.into());
        }
        out.extend([
            "--expires".into(),
            format!("{}s", args.expires.unwrap_or(900)),
        ]);
        // v59: whose machine, in `_forward`'s place, so the container's
        // invite records it (never dropped: an omission would make someone
        // else's machine the owner's).
        if let Some(owned) = args.owned {
            out.push(if owned { "--mine" } else { "--someone-else" }.into());
        }
        if args.replace {
            out.push("--replace".into());
        }
        out.extend([
            "--url".into(),
            url.unwrap_or_else(|| URL_PLACEHOLDER.into()),
        ]);
    }
    if let Some(bank) = &args.bank
        && !bank.is_empty()
    {
        out.extend(["--bank".into(), bank.clone()]);
    }
    if args.json {
        out.push("--json".into());
    }
    out.into_iter().map(Into::into).collect()
}

pub(super) async fn run(args: &Args, report: &mut Report, port: u32) -> Result<u8, Refusal> {
    if std::env::var_os("PSEUDOLIFE_DAEMON_EXEC").is_some_and(|v| !v.is_empty()) {
        return Ok(report.fail(
            EXIT_REFUSED,
            "no database found inside the daemon container: set PSEUDOLIFE_MCP_DATABASE_URL",
        ));
    }
    let docker = docker();
    if let Err(missing) = resolution::running(&docker).await {
        if missing != resolution::Missing::NoContainer {
            return Ok(report.fail(EXIT_REFUSED, &missing.say("")));
        }
        if args.list || args.revoke.is_some() {
            return through_postgres(args, report).await;
        }
        // No daemon container answers: a lite bank here is refused plainly.
        if let Some(bank) = crate::cli::retired::find_lite_bank(None) {
            return Ok(report.fail(
                EXIT_REFUSED,
                &crate::cli::retired::found_lite_refusal(&bank, "invite"),
            ));
        }
        return Ok(report.fail(EXIT_REFUSED, "the pseudolife-mcp-daemon container is not running: start the daemon (an invite needs it to report its bank), then re-run"));
    }
    let rust = resolution::inspect(&resolution::container_engine_inspect(&docker))
        .await
        .is_some_and(|o| o.status.success() && text(&o.stdout).trim() == "rust");
    let mut check = resolution::container_exec_for_engine(
        &docker,
        false,
        "invite",
        &["--version-check".into()],
        rust,
    );
    check.remove(2); // A version probe has no stdin or TTY.
    let checked = capture(&check, None).await;
    // `_image_version`: the highest N over lines that are exactly
    // `pseudolife-mcp invite <N>`; 2 (v59) takes --someone-else and --mine.
    let version = (checked.code == 0)
        .then(|| image_version(&checked.stdout))
        .flatten();
    let Some(version) = version else {
        // The container is asked again: Docker or the container may have gone
        // since, which says nothing about its image.
        let message = match resolution::running(&docker).await {
            Err(missing) => missing.say(
                "no database here (PSEUDOLIFE_MCP_DATABASE_URL is unset) and no pseudolife-mcp-daemon container: run this on the daemon's host",
            ),
            // Docker's own refusal, or none in time: the image was not asked.
            Ok(()) if checked.stderr == "TimeoutExpired" || checked.stderr.contains("Error response from daemon") => {
                "the pseudolife-mcp-daemon container did not run the check, as while an update replaces it: re-run this in a moment".into()
            }
            Ok(()) => "the daemon's image predates `invite`: update the daemon first (pseudolife-mcp update), then re-run".into(),
        };
        return Ok(report.fail(EXIT_REFUSED, &message));
    };
    if args.owned.is_some() && version < 2 {
        return Ok(report.fail(EXIT_REFUSED, "the daemon's image predates --someone-else and --mine: update the daemon to schema 59 (pseudolife-mcp update), then re-run. Nothing was changed"));
    }
    let url = match args.url.clone().filter(|u| !u.is_empty()) {
        Some(url) => Some(url),
        None if args.name.is_some() => exposed_url(port).await?,
        None => None,
    };
    if let Some(note) = crate::cli::retired::containers_bank("invite") {
        crate::stderrln!("{note}");
    }
    let command =
        resolution::container_exec_for_engine(&docker, false, "invite", &forward(args, url), rust);
    let output = capture(&command, None).await;
    let _ = std::io::stdout().write_all(&super::super::super::text_bytes(&output.stdout));
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().write_all(&super::super::super::text_bytes(&output.stderr));
    let _ = std::io::stderr().flush();
    Ok(match output.code {
        0 | 1 | 2 | 4 => output.code as u8,
        _ => EXIT_FAILED,
    })
}

fn revoke_sql(name: &str) -> String {
    // The caller has checked the principal-name grammar; no quote can occur.
    format!(
        "UPDATE public.principals SET revoked_at = COALESCE(revoked_at, EXTRACT(EPOCH FROM clock_timestamp())::double precision), code_hash = NULL, code_expires_at = NULL, paired_code_hash = NULL WHERE principal = '{name}' RETURNING principal;"
    )
}

fn by_hand(report: &mut Report, why: &str, sql: &str) -> u8 {
    report.fail(EXIT_FAILED, &format!("{why}. With the Postgres container running, the same change by hand is: docker exec -i {POSTGRES} psql -U pseudolife -d pseudolife_memory -c \"{sql}\""))
}

/// Whether the bank's PostgreSQL container runs, so that a command said to
/// work on its bank does.
async fn postgres_runs() -> bool {
    let mut probe = resolution::container_inspect(&docker());
    if let Some(name) = probe.last_mut() {
        *name = POSTGRES.into();
    }
    resolution::inspect(&probe)
        .await
        .is_some_and(|o| o.status.success() && text(&o.stdout).trim() == "true")
}

async fn through_postgres(args: &Args, report: &mut Report) -> Result<u8, Refusal> {
    if let Some(note) = crate::cli::retired::containers_bank("invite")
        && postgres_runs().await
    {
        crate::stderrln!("{note}");
    }
    let mut sql = if args.list {
        LIST.into()
    } else {
        revoke_sql(args.revoke.as_deref().unwrap_or(""))
    };
    if let Some(expected) = args.bank.as_ref().filter(|v| !v.is_empty()) {
        let output = psql(include_str!("bank_sql.sql")).await;
        if output.code != 0 {
            return Ok(by_hand(
                report,
                &format!("psql in {POSTGRES} failed (exit {})", output.code),
                &sql,
            ));
        }
        let value = output.stdout.trim();
        let bank = if value.is_empty() {
            None
        } else {
            Some(super::super::sha256_hex(value)[..16].to_owned())
        };
        if let Some(refusal) = bank_refusal(bank.as_deref(), &J::Str(expected.clone()), "--bank") {
            return Ok(report.fail_units(EXIT_REFUSED, refusal));
        }
    }
    if args.list {
        let probe = psql(include_str!("activity_sql.sql")).await;
        if probe.code != 0 {
            return Ok(by_hand(
                report,
                &format!("psql in {POSTGRES} failed (exit {})", probe.code),
                &sql,
            ));
        }
        if probe.stdout.trim().lines().last() != Some("t") {
            sql = OLD_LIST.into();
        }
    }
    let output = psql(&sql).await;
    if output.code != 0 {
        return Ok(by_hand(
            report,
            &format!("psql in {POSTGRES} failed (exit {})", output.code),
            &sql,
        ));
    }
    if args.list {
        let listed = output
            .stdout
            .trim()
            .lines()
            .last()
            .and_then(|s| decode_list(s).ok());
        let Some((rows, rejected)) = listed else {
            return Ok(by_hand(
                report,
                "psql answered something that is not the list",
                &sql,
            ));
        };
        return list_report(report, &rows, &rejected);
    }
    let name = args.revoke.as_deref().unwrap_or("");
    if !output.stdout.trim().lines().any(|line| line == name) {
        return Ok(report.fail(
            EXIT_REFUSED,
            &format!("no stored principal is named {name}"),
        ));
    }
    report.set("principal", J::Str(name.into()));
    report.set("state", J::Str("revoked".into()));
    report.say(&format!(
        "{name}: revoked; the daemon stops accepting its token within 10 seconds of starting again"
    ));
    Ok(report.finish(EXIT_OK))
}

/// `_image_version`: the highest `N` over the lines of `invite
/// --version-check` that are exactly `pseudolife-mcp invite <N>`. Universal
/// newlines first, as the oracle's `text=True` run reads them (`\r\n`, then
/// a lone `\r`, become `\n`), then lines split on `\n` only; `N` ASCII
/// digits that fit a `u64` (leading zeros allowed).
fn image_version(stdout: &str) -> Option<u64> {
    stdout
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .filter_map(|line| line.strip_prefix("pseudolife-mcp invite "))
        .filter(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
        .filter_map(|digits| digits.parse::<u64>().ok())
        .max()
}

/// `describe_rows(..., not_owner=None)` over psql's JSON: a row is 12
/// columns, or 13 with v59's `owned` (null for an environment row). The
/// stopped daemon's `coordination.not_owner_principals` is in its volume,
/// not this host's config, and may name any row: only a row invited as
/// someone else's has a known owner.
fn decode_list(text: &str) -> Result<(Vec<invite_db::Listed>, Vec<invite_db::Rejected>), Refusal> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|_| LIST_ERROR)?;
    let mut rows = Vec::new();
    for row in value["principals"].as_array().ok_or(LIST_ERROR)? {
        let row = row
            .as_array()
            .filter(|r| r.len() == 12 || r.len() == 13)
            .ok_or(LIST_ERROR)?;
        let time = |i: usize| -> Result<Option<f64>, Refusal> {
            if row[i].is_null() {
                Ok(None)
            } else {
                row[i].as_f64().map(Some).ok_or(LIST_ERROR)
            }
        };
        let stored = row[11].as_bool().ok_or(LIST_ERROR)?;
        let paired = stored && row[3].as_bool().ok_or(LIST_ERROR)?;
        let pending = stored && row[4].as_bool().ok_or(LIST_ERROR)?;
        let expires = time(5)?;
        let revoked = time(8)?;
        let state = if !stored {
            "environment"
        } else if revoked.is_some() {
            "revoked"
        } else if pending && expires.is_some_and(|e| e > row[9].as_f64().unwrap_or(f64::INFINITY)) {
            "pending"
        } else if pending {
            "expired"
        } else if paired {
            "paired"
        } else {
            "unpaired"
        };
        rows.push(invite_db::Listed {
            principal: row[0].as_str().ok_or(LIST_ERROR)?.into(),
            state,
            paired,
            pending,
            tier: if stored {
                row[1].as_str().map(Into::into)
            } else {
                None
            },
            board: if stored {
                Some(row[2].as_bool().ok_or(LIST_ERROR)?)
            } else {
                None
            },
            code_expires_at: if stored { expires } else { None },
            created_at: if stored { time(6)? } else { None },
            paired_at: if stored { time(7)? } else { None },
            revoked_at: if stored { revoked } else { None },
            last_seen_at: time(10)?,
            owner: (stored && row.get(12).and_then(serde_json::Value::as_bool) == Some(false))
                .then_some(false),
        });
    }
    rows.sort_by(|a, b| a.principal.cmp(&b.principal));
    let mut rejected = Vec::new();
    for row in value["rejected"].as_array().ok_or(LIST_ERROR)? {
        let row = row.as_array().filter(|r| r.len() == 4).ok_or(LIST_ERROR)?;
        rejected.push(invite_db::Rejected {
            hash_prefix: row[0].as_str().ok_or(LIST_ERROR)?.into(),
            rejections: row[1].as_i64().ok_or(LIST_ERROR)?,
            first_seen_at: row[2].as_f64().ok_or(LIST_ERROR)?,
            last_seen_at: row[3].as_f64().ok_or(LIST_ERROR)?,
        });
    }
    Ok((rows, rejected))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_refusal_tailscale_lookup_names_path_and_url() {
        let error = tailscale_binary(Err(())).unwrap_err();
        assert!(format!("{error:?}").contains("PATH"));
        assert!(tailscale_binary(Ok(None)).is_ok());
        assert!(tailscale_binary(Ok(Some("/usr/bin/tailscale".into()))).is_ok());
    }

    #[test]
    fn native_refusal_list_decode_names_the_response() {
        for text in [
            "fixture-private-secret",
            "{}",
            r#"{"principals":[[]],"rejected":[]}"#,
            r#"{"principals":[],"rejected":[[]]}"#,
        ] {
            let error = match decode_list(text) {
                Err(error) => error,
                Ok(_) => panic!("invalid list accepted"),
            };
            let diagnostic = format!("{error:?}");
            assert!(diagnostic.contains("list"));
            assert!(!diagnostic.contains("fixture-private-secret"));
        }
        assert!(decode_list(r#"{"principals":[],"rejected":[]}"#).is_ok());
    }

    #[test]
    fn stopped_daemon_rows_keep_state_and_environment_semantics() {
        let (rows, rejected) = decode_list(r#"{"principals":[["z",null,null,false,false,null,null,null,null,100,99,false],["a","core",true,false,true,101,50,null,null,100,null,true]],"rejected":[["01234567",3,90,99]]}"#).unwrap();
        assert_eq!(rows[0].principal, "a");
        assert_eq!(rows[0].state, "pending");
        assert_eq!(rows[1].state, "environment");
        assert_eq!(rows[1].board, None);
        assert_eq!(rejected[0].rejections, 3);
        assert!(decode_list(r#"{"principals":[[]],"rejected":[]}"#).is_err());
        // The stopped daemon's config may list either as someone else's.
        assert_eq!(rows[0].owner, None);
        assert_eq!(rows[1].owner, None);
    }

    #[test]
    fn the_image_version_is_the_highest_exact_version_line() {
        for (stdout, version) in [
            (
                "pseudolife-mcp invite 1\npseudolife-mcp invite 2\n",
                Some(2),
            ),
            (
                "pseudolife-mcp invite 1\r\npseudolife-mcp invite 2\r\n",
                Some(2),
            ),
            (
                "pseudolife-mcp invite 2\npseudolife-mcp invite 1\n",
                Some(2),
            ),
            ("a banner\npseudolife-mcp invite 3\n", Some(3)),
            ("pseudolife-mcp invite 1\n", Some(1)),
            (
                "pseudolife-mcp invite 1\npseudolife-mcp invite 2x\n",
                Some(1),
            ),
            (
                "pseudolife-mcp invite 1\n pseudolife-mcp invite 2\n",
                Some(1),
            ),
            ("pseudolife-mcp invite \n", None),
            ("pseudolife-mcp invite 2 extra\n", None),
            ("", None),
        ] {
            assert_eq!(image_version(stdout), version, "{stdout:?}");
        }
    }

    /// The parity cases `tests/test_invite_cli.py` runs through the
    /// oracle's `_image_version`: both read the probe alike.
    #[test]
    fn the_image_version_reads_as_the_oracle_does() {
        let zeros = format!("pseudolife-mcp invite {}2\n", "0".repeat(5000));
        let huge = format!(
            "pseudolife-mcp invite 1\npseudolife-mcp invite {}\n",
            "1".repeat(25)
        );
        for (stdout, version) in [
            // Universal newlines: a lone \r ends a line, as \r\n and \n do.
            ("pseudolife-mcp invite 1\rpseudolife-mcp invite 2", Some(2)),
            (
                "pseudolife-mcp invite 1\rpseudolife-mcp invite 2\n",
                Some(2),
            ),
            (
                "pseudolife-mcp invite 1\n\rpseudolife-mcp invite 2\n",
                Some(2),
            ),
            ("pseudolife-mcp invite 2\r", Some(2)),
            ("pseudolife-mcp invite 2\r\r\n", Some(2)),
            (
                "pseudolife-mcp invite 1\r\rpseudolife-mcp invite 3\r\n",
                Some(3),
            ),
            ("pseudolife-mcp invite 2 \r\n", None),
            ("pseudolife-mcp invite 2", Some(2)),
            // A number past u64 is ignored; leading zeros are not.
            (huge.as_str(), Some(1)),
            (
                "pseudolife-mcp invite 18446744073709551615\n",
                Some(u64::MAX),
            ),
            ("pseudolife-mcp invite 18446744073709551616\n", None),
            (zeros.as_str(), Some(2)),
            ("pseudolife-mcp invite 0\n", Some(0)),
            ("", None),
            ("\n", None),
            // Decimal digits other than ASCII are not a version.
            ("pseudolife-mcp invite \u{0662}\n", None),
            (
                "pseudolife-mcp invite 1\npseudolife-mcp invite \u{ff12}\n",
                Some(1),
            ),
            // Other Unicode line breaks split nothing.
            (
                "pseudolife-mcp invite 1\u{2028}pseudolife-mcp invite 2\n",
                None,
            ),
        ] {
            assert_eq!(image_version(stdout), version, "{stdout:?}");
        }
    }

    #[test]
    fn the_container_invite_carries_whose_machine_it_is() {
        let base = |owned| Args {
            name: Some("laptop".into()),
            owned,
            ..Args::default()
        };
        let argv = |args: &Args| -> Vec<String> {
            forward(args, Some("https://example.com".into()))
                .into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let mine = argv(&base(Some(true)));
        let theirs = argv(&base(Some(false)));
        assert!(
            mine.contains(&"--mine".to_owned()) && !mine.contains(&"--someone-else".to_owned())
        );
        assert!(
            theirs.contains(&"--someone-else".to_owned()) && !theirs.contains(&"--mine".to_owned())
        );
        // Python's order: after --expires, before --replace and --url.
        let at = |v: &[String], s: &str| v.iter().position(|a| a == s).unwrap();
        assert!(at(&theirs, "--expires") < at(&theirs, "--someone-else"));
        assert!(at(&theirs, "--someone-else") < at(&theirs, "--url"));
        let neither = argv(&base(None));
        assert!(
            !neither
                .iter()
                .any(|a| a == "--mine" || a == "--someone-else")
        );
    }

    /// The options an image built from #1154 alone parses: its
    /// `invite_cli._parser` (`git show
    /// origin/feat/console-owner-scope:pseudolife_memory/invite_cli.py`),
    /// a fixed allowlist taken from that branch, each with whether it takes
    /// a value. That image already answers `pseudolife-mcp invite 2`, and
    /// its argparse refuses anything else as unrecognized.
    const BASE_OPTIONS: [(&str, bool); 15] = [
        ("--tier", true),
        ("--board", false),
        ("--no-board", false),
        ("--expires", true),
        ("--someone-else", false),
        ("--mine", false),
        ("--replace", false),
        ("--url", true),
        ("--port", true),
        ("--bank", true),
        ("--list", false),
        ("--revoke", true),
        ("--yes", false),
        ("--json", false),
        ("--version-check", false),
    ];

    #[test]
    fn an_image_from_1154_parses_what_the_host_forwards() {
        let invites = [
            Args {
                name: Some("laptop".into()),
                ..Args::default()
            },
            Args {
                name: Some("laptop".into()),
                json: true,
                ..Args::default()
            },
            Args {
                name: Some("laptop".into()),
                tier: Some("core".into()),
                board: Some(false),
                owned: Some(false),
                replace: true,
                bank: Some("abc".into()),
                json: true,
                ..Args::default()
            },
            Args {
                name: Some("laptop".into()),
                board: Some(true),
                owned: Some(true),
                expires: Some(7200),
                ..Args::default()
            },
            Args {
                list: true,
                json: true,
                ..Args::default()
            },
            Args {
                revoke: Some("laptop".into()),
                ..Args::default()
            },
        ];
        let strings = |args: &Args| -> Vec<String> {
            forward(args, Some("u".into()))
                .into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        for args in &invites {
            let argv = strings(args);
            let mut items = argv.iter();
            while let Some(item) = items.next() {
                if !item.starts_with('-') {
                    continue;
                }
                let known = BASE_OPTIONS.iter().find(|(option, _)| option == item);
                assert!(
                    known.is_some(),
                    "an image from #1154 refuses {item} in {argv:?}"
                );
                if known.is_some_and(|(_, value)| *value) {
                    items.next();
                }
            }
        }
        // A plain invite forwards exactly what v0.21.0's host CLI did.
        assert_eq!(
            strings(&invites[0]),
            ["laptop", "--expires", "900s", "--url", "u"]
        );
    }

    #[test]
    fn stopped_daemon_rows_carry_v59_ownership() {
        let (rows, _) = decode_list(r#"{"principals":[["guest",null,true,true,false,null,1,2,null,100,null,true,false],["env",null,null,false,false,null,null,null,null,100,9,false,null],["mine",null,true,true,false,null,1,2,null,100,null,true,true]],"rejected":[]}"#).unwrap();
        let owner: Vec<(&str, Option<bool>)> = rows
            .iter()
            .map(|r| (r.principal.as_str(), r.owner))
            .collect();
        assert_eq!(
            owner,
            [("env", None), ("guest", Some(false)), ("mine", None)]
        );
    }

    #[test]
    fn tailscale_answers_expose_cannot_read_give_no_url() {
        let output = |stdout: &str, utf8: bool| Output {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
            utf8,
        };
        let nest = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(tailscale_json(&output(r#"{"BackendState": "Running"}"#, true)).is_some());
        assert!(tailscale_json(&output(&nest(100), true)).is_some());
        // serde_json reads 101 to 127 levels; expose_cli refuses them.
        assert!(tailscale_json(&output(&nest(101), true)).is_none());
        assert!(tailscale_json(&output(&nest(120), true)).is_none());
        assert!(tailscale_json(&output(r#"{"BackendState": "Running"}"#, false)).is_none());
        assert!(tailscale_json(&output("{oops", true)).is_none());
    }

    #[test]
    fn an_unsafe_tailscale_lookup_refuses() {
        assert!(tailscale_binary(Err(())).is_err());
        assert_eq!(tailscale_binary(Ok(None)).ok(), Some(None));
        assert_eq!(
            tailscale_binary(Ok(Some("C:/t/tailscale.exe".into()))).ok(),
            Some(Some(PathBuf::from("C:/t/tailscale.exe")))
        );
    }

    #[test]
    fn exposed_url_requires_our_private_background_forward() {
        use serde_json::json;
        let mut config = json!({"TCP": {"8765": {"TCPForward": "127.0.0.1:8765", "HTTPS": false}}});
        assert!(ours(&config, 8765));
        config["AllowFunnel"] = json!({"example.com:8765": true});
        assert!(!ours(&config, 8765));
        config["AllowFunnel"] = json!({});
        config["Foreground"] = json!({"other": {"AllowFunnel": {"example.com:8765": true}}});
        assert!(!ours(&config, 8765));
        config["Foreground"] = json!({});
        config["TCP"]["8765"]["HTTPS"] = json!(true);
        assert!(!ours(&config, 8765));
    }
}
