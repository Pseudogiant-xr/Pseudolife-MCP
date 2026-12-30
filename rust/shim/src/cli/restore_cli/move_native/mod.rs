//! `pseudolife-mcp move`, natively: move this host's Docker bank to another
//! host's, or (`--dry-run`) check both hosts without changing anything and
//! print the plan.
//!
//! The source is this host's Docker bank (the installer's container names);
//! the target is another host's, reached over key-based ssh, where the
//! native client's hidden `move-target` helper checks its bank with the
//! same code ([`probe`]) and runs the transaction's target operations
//! ([`ops`]). The transaction and its rollback are [`engine`]; a dry run
//! takes no update lock, creates no move record and writes no file on
//! either host.
mod argv;
mod carry;
mod command;
mod engine;
#[cfg(test)]
mod engine_tests;
mod exposure;
mod ops;
pub(super) mod probe;
pub(in crate::cli) mod protocol;
mod record;
pub(super) mod remote;
mod source;
pub(in crate::cli) mod target;
#[cfg(test)]
mod tests;

use std::{
    ffi::OsString,
    io::{self, Write},
    time::Duration,
};

use serde_json::{Value, json};

use self::{
    argv::Request,
    probe::Facts,
    remote::Remote,
    target::{Ask, FRAME, PROTOCOL, Reply},
};
use super::docker::{self, Docker};

/// Printed by the remote script when no native client is installed.
const NO_CLIENT: &str = "PSEUDOLIFE-MOVE-NO-CLIENT";
const NOTHING: &str = "Nothing was changed";
const PROBE_TIME: Duration = Duration::from_secs(300);

/// The remote script: the native client's stable launcher, its user-bin
/// link, then PATH; the first that is executable runs the helper.
pub(super) fn script(protocol: u32) -> String {
    format!(
        r#"for c in "${{XDG_DATA_HOME:-$HOME/.local/share}}/pseudolife-mcp/bin/pseudolife-mcp" "$HOME/.local/bin/pseudolife-mcp" "$(command -v pseudolife-mcp 2>/dev/null)"; do if [ -n "$c" ] && [ -x "$c" ]; then exec "$c" move-target {protocol}; fi; done; echo {NO_CLIENT}; exit 3"#
    )
}

/// The docker program: `PSEUDOLIFE_DOCKER` as restore reads it, else
/// `docker` on an absolute PATH entry (`program_lookup`), never the current
/// directory or a relative entry.
pub(super) fn docker_program() -> Result<std::path::PathBuf, String> {
    let named = std::env::var_os("PSEUDOLIFE_DOCKER").is_some_and(|v| !v.is_empty());
    if named {
        return docker::program()
            .map_err(|why| why.trim_end_matches(". Nothing was restored").to_owned());
    }
    crate::cli::program_lookup::find_program_path("docker").ok_or_else(|| {
        "Docker was not found: no docker program is on PATH (only absolute PATH entries are searched); install Docker, or set PSEUDOLIFE_DOCKER to the docker program's full path, then retry".to_owned()
    })
}

/// The hosts a dry run reads.
trait World {
    type D: Docker;
    type R: Remote;
    fn docker(&mut self) -> Result<&mut Self::D, String>;
    fn remote(&mut self) -> Result<&mut Self::R, String>;
    /// `GET <url>` of this host's own daemon (plain HTTP on its binding).
    fn local_health(&mut self, url: &str) -> Option<Value>;
    /// `GET <url>` from this host, http or https, no redirects.
    fn reach(&mut self, url: &str) -> Result<Value, String>;
}

/// What a dry run found.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    target_pins: Option<carry::TargetPins>,
    pub to: String,
    pub target_url: String,
    pub expose_port: Option<u16>,
    pub source: Facts,
    pub target: Reply,
    pub checked_carry: bool,
    pub carry_executable: bool,
    /// Whether --target-url answered with the target's own fingerprint. A
    /// fresh target has none, and its URL is matched by release and schema
    /// only.
    pub url_tied: bool,
}

fn mib(bytes: u64) -> String {
    format!("{} MiB", bytes.div_ceil(1024 * 1024))
}

fn sized(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "size unknown".to_owned(), mib)
}

/// The move gates a daemon with a file in `/data` (`move.json` on the target,
/// `moved.json` on the source), which stops a start only when the daemon's
/// `PSEUDOLIFE_MCP_DATA_DIR` is that volume, as the installer's images set it.
pub(super) fn gate_refusal(host: &str, facts: &Facts) -> Option<String> {
    (facts.data_dir != "/data").then(|| {
        format!(
            "the {host} daemon {} has PSEUDOLIFE_MCP_DATA_DIR {:?}, not /data, so the move's gate could not keep it from starting; run it as the installer's compose does (the data directory is /data), then retry",
            facts.daemon, facts.data_dir
        )
    })
}

/// The source's own checks.
fn source_refusal(facts: &Facts) -> Option<String> {
    if let Some(why) = gate_refusal("source", facts) {
        return Some(why);
    }
    if !probe::container_id(&facts.daemon_id) {
        return Some("the source daemon has no immutable Docker container ID; restore access to the source Docker stack and retry move --dry-run".into());
    }
    if !probe::container_id(&facts.pg_id) {
        return Some("the source PostgreSQL has no immutable Docker container ID; restore access to the source Docker stack and retry move --dry-run".into());
    }
    if facts.compose_project != facts.pg_compose_project {
        return Some("the source daemon and PostgreSQL belong to different Compose projects; restore the matching source stack and retry move --dry-run".into());
    }
    if !source::valid_database(&facts.db) {
        return Some(format!(
            "the source database is named {:?}, which the move's fence cannot name safely; move needs a plain lower-case name (letters, digits, underscores), so rename it, then retry",
            facts.db
        ));
    }
    if !facts.running {
        return Some(format!(
            "the source daemon {} is not running; move moves a running bank, so start it (docker compose start in its install directory), then retry",
            facts.daemon
        ));
    }
    if facts.health_url.is_empty() {
        return Some(format!(
            "the source daemon {} publishes no health port, so move cannot read its bank's identity; publish its port 8765 as the installer's compose does (or run it on the host network), then retry",
            facts.daemon
        ));
    }
    if facts.status != "ok" || facts.ready == Some(false) {
        return Some(format!(
            "the source daemon is not healthy and ready at {}/health (status {:?}, ready {:?}); wait for it or check docker logs {}, then retry",
            facts.health_url, facts.status, facts.ready, facts.daemon
        ));
    }
    let Some(bank) = &facts.bank else {
        return Some(format!(
            "the source daemon reports no bank fingerprint yet; wait until its /health shows one (or check docker logs {}), then retry",
            facts.daemon
        ));
    };
    if facts.schema.is_none_or(|s| s <= 0) {
        return Some(
            "the source daemon reports no schema version; check its /health, then retry".to_owned(),
        );
    }
    if facts.meta_fingerprint.as_deref() != Some(bank.as_str()) {
        return Some(format!(
            "the source daemon's fingerprint does not match the bank in {}; check that {} serves that database, then retry",
            facts.pg, facts.daemon
        ));
    }
    if facts.db_bytes.is_none() || facts.data_kb.is_none() {
        return Some(format!(
            "cannot measure the source bank's size (pg_database_size in {} or du of /data in {}), so the room the move needs on the target is unknown; check docker logs {} and {}, then retry",
            facts.pg, facts.daemon, facts.pg, facts.daemon
        ));
    }
    if facts.pg_version.is_none() {
        return Some(format!(
            "cannot read the source PostgreSQL's version in {}; check docker logs {}, then retry",
            facts.pg, facts.pg
        ));
    }
    None
}

/// The last non-empty line of `bytes`, for a message.
fn last_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("nothing")
        .to_owned()
}

const CARRY_CHECK_UNAVAILABLE: &str = "the target client cannot check carried identities; update the target client to the same native release, then retry move --dry-run";

fn check_carry<W: World>(
    world: &mut W,
    request: &Request,
    source: &Facts,
    pins: Option<carry::TargetPins>,
) -> Result<Option<[u8; 32]>, String> {
    if request.no_keep_tokens {
        return Ok(None);
    }
    let populated = carry::source(world.docker()?, source)?;
    let check = protocol::Request {
        protocol: protocol::PROTOCOL,
        move_id: String::new(),
        work_dir: String::new(),
        rollback: false,
        pins,
        op: protocol::Op::CarryCheck {
            populated,
            files: request.target_files.clone(),
        },
    };
    let mut body =
        serde_json::to_vec(&check).map_err(|_| "cannot prepare the move's identity check")?;
    body.push(b'\n');
    let ran = world.remote()?.run(
        &request.to,
        &remote::sh(&script(protocol::PROTOCOL)),
        &body,
        PROBE_TIME,
    );
    let reply = String::from_utf8_lossy(&ran.stdout);
    let answer = reply
        .lines()
        .find_map(|line| line.strip_prefix(FRAME))
        .and_then(|json| serde_json::from_str::<protocol::Answer>(json).ok())
        .filter(|answer| answer.protocol == protocol::PROTOCOL);
    match answer {
        Some(answer) if answer.ok => Ok(answer.carry_deployment),
        Some(answer) if !answer.error.trim().is_empty() => Err(answer.error),
        Some(_) => Err(CARRY_CHECK_UNAVAILABLE.into()),
        _ if ran.lost() => Err("SSH lost the target during the identity check; restore SSH access and retry move --dry-run".into()),
        _ => Err(CARRY_CHECK_UNAVAILABLE.into()),
    }
}

/// Check both hosts; the plan, or the first reason a move cannot go ahead.
fn preflight<W: World>(world: &mut W, request: &Request) -> Result<Plan, String> {
    let mut target_url = request.target_url.clone().unwrap_or_default();
    let wants_exposure = request.expose_target && request.target_url.is_none();
    if request.resume_expose_port.is_some() && !wants_exposure {
        return Err(
            "this move manages a target forward; resume with --expose-target and omit --target-url"
                .into(),
        );
    }
    let docker = world.docker()?;
    let mut source = probe::gather(docker).map_err(|why| format!("the source: {why}"))?;
    if source.running
        && !source.health_url.is_empty()
        && let Some(answer) = world.local_health(&format!("{}/health", source.health_url))
    {
        probe::apply_health(&mut source, &answer);
    }
    if let Some(why) = source_refusal(&source) {
        return Err(why);
    }
    // Both are known: an unmeasured size refuses above. The restore that
    // will use these files keeps 8 GiB free beyond what it stages
    // (`bank::MIN_FREE`), so the target needs that much more here.
    const RESTORE_FLOOR: u64 = 8 << 30;
    let need = source
        .db_bytes
        .unwrap_or_default()
        .saturating_add(source.data_kb.unwrap_or_default().saturating_mul(1024))
        .saturating_add(RESTORE_FLOOR);
    let ask = Ask {
        protocol: PROTOCOL,
        expose: wants_exposure,
        source_schema: source.schema.unwrap_or_default(),
        source_pg_version: source.pg_version.unwrap_or_default(),
        source_bank: source.bank.clone().unwrap_or_default(),
        work_dir: request.target_work_dir.clone().unwrap_or_default(),
        need_bytes: need,
        resume_move: request.resume_move.clone(),
        carry: !request.no_keep_tokens,
    };
    // Protocol 2's `check`: the same checks protocol 1 answers, from a
    // helper that can also run the move, so an older target is refused here.
    let ask = protocol::Request {
        protocol: protocol::PROTOCOL,
        move_id: String::new(),
        work_dir: ask.work_dir.clone(),
        rollback: false,
        pins: None,
        op: protocol::Op::Check { ask },
    };
    let mut body = serde_json::to_vec(&ask).map_err(|e| e.to_string())?;
    body.push(b'\n');
    let to = request.to.clone();
    let ran = world.remote()?.run(
        &to,
        &remote::sh(&script(protocol::PROTOCOL)),
        &body,
        PROBE_TIME,
    );
    // A reply the helper printed is its answer even if ssh then failed (a
    // helper killed after printing): the frame is read first.
    let stdout = String::from_utf8_lossy(&ran.stdout).into_owned();
    let framed = stdout.lines().find_map(|line| line.strip_prefix(FRAME));
    if framed.is_none() && ran.lost() {
        return Err(remote::lost(&to, &ran));
    }
    let Some(framed) = framed else {
        if stdout.lines().any(|line| line.trim() == NO_CLIENT) {
            return Err(format!(
                "{to} has no native pseudolife-mcp client (move looks for its stable launcher, ~/.local/bin and PATH); install it there with the installer (ops/install.sh from a clone of the repository), then retry"
            ));
        }
        return Err(format!(
            "the pseudolife-mcp on {to} has no native move helper (it answered: {}); update it there with pseudolife-mcp update (or install the native client with the installer), then retry",
            // An error goes to stderr; stdout may hold only a login banner.
            last_line(
                if !ran.stderr.iter().all(u8::is_ascii_whitespace) || ran.stdout.is_empty() {
                    &ran.stderr
                } else {
                    &ran.stdout
                },
            )
        ));
    };
    let unreadable = || {
        format!(
            "the native move helper on {to} answered something this client cannot read; update both clients (pseudolife-mcp update) so they match, then retry"
        )
    };
    let answer: protocol::Answer = serde_json::from_str(framed).map_err(|_| unreadable())?;
    let skew = |version: &str, protocol: u32| {
        format!(
            "the client on {to} ({version}) speaks move protocol {protocol}, and this one ({}) speaks {}; update the older one (pseudolife-mcp update) so both match, then retry",
            env!("CARGO_PKG_VERSION"),
            protocol::PROTOCOL
        )
    };
    let reply = match answer.check {
        Some(reply) if answer.protocol == protocol::PROTOCOL => reply,
        _ if answer.protocol != protocol::PROTOCOL && answer.protocol > PROTOCOL => {
            return Err(skew(&answer.version, answer.protocol));
        }
        _ if !answer.error.is_empty() => return Err(answer.error),
        _ => {
            // A helper that speaks only protocol 1 answers 2 with its own
            // refusal, which names the update.
            let old: Reply = serde_json::from_str(framed).map_err(|_| unreadable())?;
            if !old.refusals.is_empty() {
                return Err(old.refusals.join("; "));
            }
            return Err(unreadable());
        }
    };
    if reply.protocol != PROTOCOL {
        return Err(skew(&reply.version, reply.protocol));
    }
    if !request.no_keep_tokens {
        match reply.supports_carry {
            Some(true) => {}
            Some(false) => return Err("checking carried identities requires a Linux Docker target; pass --no-keep-tokens to check a move using the target's bearer settings".into()),
            None => return Err(CARRY_CHECK_UNAVAILABLE.into()),
        }
        if !request.target_files.is_empty() && reply.supports_carry_files != Some(true) {
            return Err("the target client does not support explicit Compose and environment files; update it to the same native client release and retry".into());
        }
    }
    if !reply.refusals.is_empty() {
        return Err(reply.refusals.join("; "));
    }
    let Some(target) = &reply.facts else {
        return Err(format!(
            "the native move helper on {to} sent no facts about its bank; update both clients so they match, then retry"
        ));
    };
    let mut target_pins = carry::TargetPins::from_facts(target);
    let mut expose_port = None;
    if wants_exposure {
        let status = reply.exposure.as_ref()
            .ok_or("the target helper did not report its exposure; update both clients or pass --target-url")?;
        if status.port != exposure::port(&target.health_url)? || target_pins.is_none() {
            return Err("the selected target deployment could not be verified for exposure; check its Docker stack and local binding or pass --target-url".into());
        }
        if let Some(port) = request.resume_expose_port
            && status.port != port
        {
            return Err(format!(
                "this move manages exposure on port {port}; restore the target's recorded loopback port before resuming"
            ));
        }
        if let Some(url) = &status.url {
            if !exposure::valid_url(url, status.port) {
                return Err("the target helper reported an invalid tailnet URL; check its exposure or pass --target-url".into());
            }
            target_url = url.clone();
        } else {
            expose_port = Some(status.port);
        }
        // An observed forward may belong to this move's earlier attempt.
        // Let the target reconcile its receipt before reusing that URL.
        expose_port = request.resume_expose_port.or(expose_port);
    }
    let can_carry = !request.no_keep_tokens
        && reply.supports_carry_execution == Some(true)
        && target_pins.is_some()
        && carry::loopback(&target.health_url);
    if !request.no_keep_tokens && !request.dry_run && !can_carry {
        return Err(if reply.supports_carry_execution != Some(true) {
            "the target client only supports carried-identity preflight; update the target client to an execution-capable release or pass --no-keep-tokens".into()
        } else if target_pins.is_none() {
            "the target has no immutable Docker container IDs for one Compose project; update the target client and check its Docker stack".into()
        } else {
            "the target has no loopback daemon endpoint for carried-bearer verification; configure a loopback or wildcard binding, or pass --no-keep-tokens".into()
        });
    }
    // A resumed move's target is stopped behind its gate: its URL answers
    // only once the move starts it, and the move checks it then (before the
    // commit point).
    let resuming = !request.resume_move.is_empty();
    let url_tied = if resuming || expose_port.is_some() {
        false
    } else {
        let health = format!("{}/health", argv::base(&target_url));
        let answer = world.reach(&health).map_err(|why| {
        format!(
            "--target-url {target_url} does not answer from this host ({why}); name the URL clients will use to reach the target's daemon, check that it is exposed there, then retry"
        )
    })?;
        let reached = answer.get("bank").and_then(Value::as_str);
        if reached != target.bank.as_deref() {
            return Err(format!(
                "--target-url {target_url} reaches a daemon whose bank ({}) is not the target's ({}); name the URL of {to}'s daemon, then retry",
                reached.unwrap_or("none"),
                target.bank.as_deref().unwrap_or("none")
            ));
        }
        // A fresh target has no fingerprint to match: the daemon reached must
        // at least answer as the target's does (its version and schema).
        if target.bank.is_none() {
            let version = answer
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let schema = answer.get("schema").and_then(Value::as_i64);
            if version != target.version || schema != target.schema {
                return Err(format!(
                    "--target-url {target_url} reaches a daemon (version {version:?}, schema {schema:?}) that does not answer as {to}'s does (version {:?}, schema {:?}); name the URL of {to}'s daemon, then retry",
                    target.version, target.schema
                ));
            }
        }
        target.bank.is_some()
    };
    let deployment = check_carry(world, request, &source, target_pins.clone())?;
    if can_carry && !request.dry_run && deployment.is_none() {
        return Err("the target client did not verify its installed deployment for execution; update the client or pass --no-keep-tokens".into());
    }
    if let Some(pins) = &mut target_pins {
        pins.deployment_digest = deployment;
    }
    if resuming {
        resume_check(world, request, target_pins.clone())?;
    }
    Ok(Plan {
        to,
        target_url,
        expose_port,
        checked_carry: !request.no_keep_tokens,
        target_pins,
        carry_executable: can_carry && deployment.is_some(),
        source,
        target: reply,
        url_tied,
    })
}

fn carry_result(plan: &Plan) -> &'static str {
    if plan.carry_executable {
        "Carried bearer settings were verified."
    } else if plan.target.supports_carry_execution == Some(true) {
        if plan
            .target
            .facts
            .as_ref()
            .and_then(carry::TargetPins::from_facts)
            .is_none()
        {
            "Carried bearer settings were verified. Execution needs immutable target Docker container IDs. Update the target client and check its Docker stack."
        } else if plan
            .target_pins
            .as_ref()
            .is_none_or(|pins| pins.deployment_digest.is_none())
        {
            "Carried bearer settings were verified. Update the target client to verify its installed deployment for execution, or pass --no-keep-tokens."
        } else {
            "Carried bearer settings were verified. The target needs a loopback or wildcard daemon binding to apply them safely. To move with its existing credentials, remove --dry-run and add --no-keep-tokens."
        }
    } else {
        "Carried bearer settings were verified. The target client only supports preflight for carrying. To move with its existing credentials, remove --dry-run and add --no-keep-tokens."
    }
}

/// The plan as text.
fn render(plan: &Plan, dry_run: bool) -> String {
    let s = &plan.source;
    let t = plan.target.facts.clone().unwrap_or_default();
    let unknown = "unknown".to_owned();
    let mut out = String::new();
    out.push_str(if dry_run {
        "Move plan (dry run): both hosts checked; nothing was changed on either.\n"
    } else {
        "Move plan: both hosts checked; nothing is changed until you confirm.\n"
    });
    out.push_str(&format!(
        "  source: this host, {} (image {}), bank {}, schema {}, PostgreSQL {}; database {} ({}), /data ({})\n",
        s.daemon,
        s.image,
        s.bank.as_ref().unwrap_or(&unknown),
        s.schema.map_or_else(|| unknown.clone(), |v| v.to_string()),
        s.pg_version.map_or_else(|| unknown.clone(), |v| v.to_string()),
        s.db,
        sized(s.db_bytes),
        sized(s.data_kb.map(|kb| kb.saturating_mul(1024))),
    ));
    out.push_str(&format!(
        "  target: {}, {} (image {}), an empty bank {}, schema {}, PostgreSQL {}; native client {}\n",
        plan.to,
        t.daemon,
        t.image,
        t.bank
            .as_ref()
            .map_or_else(|| "(no identity yet: a fresh install)".to_owned(), Clone::clone),
        t.schema.map_or_else(|| unknown.clone(), |v| v.to_string()),
        t.pg_version.map_or_else(|| unknown.clone(), |v| v.to_string()),
        plan.target.version,
    ));
    if plan.expose_port.is_some() {
        out.push_str(
            "  clients will use: the selected target's tailnet URL after its daemon starts\n",
        );
    } else if plan.url_tied {
        out.push_str(&format!("  clients will use: {}\n", plan.target_url));
    } else {
        out.push_str(&format!(
            "  clients will use: {} (it answers as the target's daemon does, by release and schema; the target's fresh bank has no identity yet, so this URL is not tied to {}: check it reaches that host)\n",
            plan.target_url, plan.to
        ));
    }
    out.push_str(&format!(
        "  files on the target: under {} ({} free)\n",
        plan.target.work_dir,
        sized(plan.target.free_bytes)
    ));
    if plan.checked_carry && !plan.carry_executable {
        out.push_str(carry_result(plan));
        out.push('\n');
        return out;
    }
    out.push_str(if dry_run {
        "The move would, in this order:\n"
    } else {
        "The move will, in this order:\n"
    });
    let steps = steps(plan);
    for (n, step) in steps.iter().enumerate() {
        out.push_str(&format!("  {}. {step}\n", n + 1));
    }
    out.push_str("A failure or an interrupt before the commit point rolls back: the target is proved stopped and gated before the source's fence lifts and its daemon starts, so two daemons never serve one bank; if the target cannot be proved so, the source stays stopped and the move says what to run next.\n");
    if dry_run {
        out.push_str(
            "This run only checked both hosts: run it without --dry-run to move the bank.\n",
        );
    }
    out
}

/// The steps a move would take, as the plan prints them.
fn steps(plan: &Plan) -> Vec<String> {
    if plan.checked_carry && !plan.carry_executable {
        return Vec::new();
    }
    let t = plan.target.facts.clone().unwrap_or_default();
    let endpoint = if plan.expose_port.is_some() {
        "the target's tailnet URL"
    } else {
        &plan.target_url
    };
    let timer = match plan.target.update_timer.as_str() {
        "enabled" => "pause the target's unattended update (enabled now) and restore it at the end"
            .to_owned(),
        "not-found" => "leave the target's unattended update alone (it has none)".to_owned(),
        other => format!("leave the target's unattended update as it is ({other})"),
    };
    let policy = if t.restart_policy.is_empty() || t.restart_policy == "no" {
        format!(
            "leave the target daemon's restart policy as it is ({:?})",
            t.restart_policy
        )
    } else {
        format!(
            "set the target daemon's restart policy to no for the move (it is {}) and restore it at the end",
            t.restart_policy
        )
    };
    let source_policy = if plan.source.restart_policy.is_empty()
        || plan.source.restart_policy == "no"
    {
        None
    } else {
        Some(format!(
            "set the source daemon's restart policy to no (it is {}), so no Docker restart or reboot starts it during the move",
            plan.source.restart_policy
        ))
    };
    let mut steps = vec![
        "claim the target for this move (refused while another move holds it)".to_owned(),
        timer,
        policy,
        "pause this host's unattended update, if enabled".to_owned(),
    ];
    steps.extend(source_policy);
    steps.extend([
        format!("stop the source daemon {} (docker stop -t 120; never removed)", plan.source.daemon),
        format!(
            "make {} read-only for new sessions, take a final backup of it from the stopped source, then fence that database (ALLOW_CONNECTIONS false)",
            plan.source.db
        ),
        format!(
            "copy the dump, the state archive and a manifest to {} on the target and check their SHA-256",
            plan.target.work_dir
        ),
        "stop the target daemon, check its bank is still empty, and archive its own state".to_owned(),
        "gate the target (/data/move.json), restore it from those files, and check the restored bank's identity and row counts".to_owned(),
        if plan.checked_carry {
            "apply the carried bearer settings and check the rendered Compose configuration before starting the target daemon".to_owned()
        } else {
            "keep the target's own tokens (--no-keep-tokens)".to_owned()
        },
        if plan.expose_port.is_some() {
            "lift the gate, start the target, create its tailnet forward, and verify that URL serves the moved bank".to_owned()
        } else { format!(
            "lift the gate, start the target once, and wait until {} serves the moved bank",
            plan.target_url
        ) },
        "write /data/moved.json into the stopped source: the commit point, after which the move is not rolled back".to_owned(),
        format!(
            "re-point this machine's clients to {}{}",
            endpoint,
            if plan.checked_carry { " with their carried credentials" } else { " (a client holding this host's token needs one of the target's: the report names the command)" }
        ),
    ]);
    steps
}

/// The plan as one JSON document.
fn document(plan: &Plan) -> Value {
    let mut value = json!({
        "dry_run": true,
        "changed": false,
        "to": plan.to,
        "target_url": plan.target_url,
        "will_expose_target": plan.expose_port.is_some(),
        "target_url_tied": plan.url_tied,
        "executable": !plan.checked_carry || plan.carry_executable,
        "source": plan.source,
        "target": plan.target,
        "steps": steps(plan),
    });
    if plan.checked_carry {
        value["carried_identities"] = json!(carry_result(plan));
    }
    value
}

/// The real hosts.
struct Real {
    docker: Result<docker::Real, String>,
    ssh: Result<remote::Ssh, String>,
}

impl World for Real {
    type D = docker::Real;
    type R = remote::Ssh;
    fn docker(&mut self) -> Result<&mut docker::Real, String> {
        self.docker.as_mut().map_err(|why| why.clone())
    }
    fn remote(&mut self) -> Result<&mut remote::Ssh, String> {
        self.ssh.as_mut().map_err(|why| why.clone())
    }
    fn local_health(&mut self, url: &str) -> Option<Value> {
        super::http_json(url, Duration::from_secs(5))
    }
    fn reach(&mut self, url: &str) -> Result<Value, String> {
        get_json(url)
    }
}

/// `GET <url>` from this host, http or https, no redirects, as JSON.
pub(super) fn get_json(url: &str) -> Result<Value, String> {
    {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(async {
            let client = crate::http_client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .map_err(|e| e.to_string())?;
            let response = client.get(url).send().await.map_err(|e| e.to_string())?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("it answered HTTP {}", status.as_u16()));
            }
            response
                .json::<Value>()
                .await
                .map_err(|_| "its answer is not JSON".to_owned())
        })
    }
}

fn say(stdout: bool, text: &str) -> bool {
    let bytes = crate::cli::text_bytes(text);
    if stdout {
        let mut out = io::stdout().lock();
        out.write_all(&bytes).and_then(|()| out.flush()).is_ok()
    } else {
        io::stderr().lock().write_all(&bytes).is_ok()
    }
}

/// Before a resume changes anything: the target's gated bank must still be
/// as the move's last rollback left it (gated, with no write since), or the
/// resume would replace writes that exist nowhere else.
fn resume_check<W: World>(
    world: &mut W,
    request: &Request,
    pins: Option<carry::TargetPins>,
) -> Result<(), String> {
    let mut tables: Vec<String> = request
        .resume_baseline
        .as_ref()
        .map(|b| b.user_counts.keys().cloned().collect())
        .unwrap_or_default();
    tables.sort();
    let ask = protocol::Request {
        protocol: protocol::PROTOCOL,
        move_id: request.resume_move.clone(),
        work_dir: request.target_work_dir.clone().unwrap_or_default(),
        rollback: false,
        pins,
        op: protocol::Op::State { tables },
    };
    let mut body = serde_json::to_vec(&ask).map_err(|e| e.to_string())?;
    body.push(b'\n');
    let to = request.to.clone();
    let ran = world.remote()?.run(
        &to,
        &remote::sh(&script(protocol::PROTOCOL)),
        &body,
        PROBE_TIME,
    );
    let stdout = String::from_utf8_lossy(&ran.stdout).into_owned();
    let Some(framed) = stdout.lines().find_map(|line| line.strip_prefix(FRAME)) else {
        return Err(remote::lost(&to, &ran));
    };
    let answer: protocol::Answer = serde_json::from_str(framed).map_err(|_| {
        format!("the native move helper on {to} answered something this client cannot read; update both clients (pseudolife-mcp update) so they match, then retry")
    })?;
    let state = answer.state.ok_or_else(|| {
        format!(
            "the move helper on {to} did not say what its bank holds: {}",
            answer.error
        )
    })?;
    let writes = engine::since_baseline(request.resume_baseline.as_ref(), &state);
    if writes.is_empty() {
        return Ok(());
    }
    Err(format!(
        "move {id} is not resumed: {to}'s gated bank may have taken writes since the move's last rollback ({}), and a resume would replace them. Give {to} back its own bank, keeping that bank in a backup there, with pseudolife-mcp move --release-target {id}; then run a new move",
        writes.join("; "),
        id = request.resume_move
    ))
}

/// `move --rollback <id>` or `move --release-target <id>`: `None` for any
/// other argv.
pub(in crate::cli) fn run_rollback(arguments: &[OsString]) -> Option<u8> {
    let rollback = argv::parse_rollback(arguments)?;
    Some(if rollback.release {
        command::release(&rollback)
    } else {
        command::rollback(&rollback)
    })
}

/// Run the transaction for the arguments the preflight leaf passed on.
/// Unsupported syntax returns `None` for the native usage refusal.
pub(in crate::cli) fn run(arguments: &[OsString]) -> Option<u8> {
    let mut request = argv::parse(arguments)?;
    if let Some(why) = argv::refusal(&request) {
        say(false, &format!("move: {why}\n"));
        return Some(2);
    }
    // What this host's records say comes first: a move that died without
    // its rollback left the source stopped, which the preflight would only
    // call "not running".
    // The newest record, when it is a committed move: a later preflight's
    // refusal is then read in its light (the source is gated and fenced).
    let mut moved: Option<record::Record> = None;
    if let Some(home) = command::home() {
        let mut store = record::Files::under_home(&home);
        let records = match command::records(&mut store) {
            Ok(records) => records,
            Err(why) => {
                return Some(finish(
                    &request,
                    Err(format!(
                        "{why}; a move record this client cannot read could be an unfinished move, so fix or move that file aside, then retry"
                    )),
                ));
            }
        };
        moved = records.first().filter(|r| r.committed).cloned();
        if let Some(open) = records.iter().find(|r| command::unfinished(r)) {
            return Some(finish(&request, Err(command::unfinished_refusal(open))));
        }
        if let Some(why) = command::held_refusal(&records, &request.to, request.resume) {
            return Some(finish(&request, Err(why)));
        }
        if request.resume {
            match command::resumable(&records, &request.to) {
                Some(earlier) => {
                    // The move's files on the target are where it put them:
                    // a resume uses that folder, never another.
                    match &request.target_work_dir {
                        Some(dir) if *dir != earlier.work_dir => {
                            return Some(finish(
                                &request,
                                Err(format!(
                                    "move {} keeps its files on {} in {}; resume it without --target-work-dir (or with that one)",
                                    earlier.move_id,
                                    request.to,
                                    if earlier.work_dir.is_empty() {
                                        "~/.pseudolife-mcp/moves"
                                    } else {
                                        &earlier.work_dir
                                    }
                                )),
                            ));
                        }
                        _ => {}
                    }
                    request.target_work_dir =
                        (!earlier.work_dir.is_empty()).then(|| earlier.work_dir.clone());
                    request.resume_move = earlier.move_id.clone();
                    request.resume_expose_port = earlier.expose_port;
                    if earlier.carried_identities && request.no_keep_tokens {
                        return Some(finish(&request, Err("the previous attempt carried bearer settings; resume it without --no-keep-tokens".into())));
                    }
                    if let Err(why) = request.target_files.resume_from(&earlier.target_files) {
                        return Some(finish(&request, Err(why)));
                    }
                    request.no_keep_tokens |= !earlier.carried_identities;
                    request.resume_baseline = earlier.gated_baseline.clone();
                    request.resume_target_was_running = earlier.target_was_running;
                }
                None => {
                    // The newest move to that target that explains the
                    // refusal: one parked there, or one given up.
                    let newest = records.iter().find(|r| r.target == request.to);
                    let parked = newest.filter(|r| {
                        !r.committed
                            && r.phase == record::Phase::RolledBack
                            && r.flags.target_restored
                            && (r.parked_writes.is_some() || r.unresolved.is_some())
                    });
                    // Given up on this host: final, whatever the target holds.
                    if let Some(given_up) =
                        newest.filter(|r| !r.committed && r.phase == record::Phase::GivenUp)
                    {
                        return Some(finish(
                            &request,
                            Err(format!(
                                "move {} to {} is not resumed: {}",
                                given_up.move_id,
                                given_up.target,
                                engine::given_up_line(given_up, None)
                            )),
                        ));
                    }
                    if let Some(parked) = parked {
                        let why = match (&parked.parked_writes, &parked.unresolved) {
                            (Some(tables), _) => format!(
                                "its target's gated bank took writes that are not in this host's bank ({tables}), and a resume would replace them"
                            ),
                            (None, cause) => format!(
                                "{}, and a resume would replace it unseen",
                                cause.clone().unwrap_or_default()
                            ),
                        };
                        return Some(finish(
                            &request,
                            Err(format!(
                                "move {} to {} is not resumed: {why}. Give {} back its own bank, keeping that bank in a backup there, with pseudolife-mcp move --release-target {}; then run a new move",
                                parked.move_id, parked.target, parked.target, parked.move_id
                            )),
                        ));
                    }
                    return Some(finish(
                        &request,
                        Err(format!(
                            "this host's records hold no move to {} to resume (one rolled back after its restore ran there); run the move without --resume",
                            request.to
                        )),
                    ));
                }
            }
        }
    }
    // ssh first: a missing one is named before Docker is asked anything.
    let ssh = match remote::Ssh::find() {
        Ok(ssh) => ssh,
        Err(why) => return Some(finish(&request, Err(why))),
    };
    let mut world = Real {
        docker: docker_program().map(|program| docker::Real {
            program,
            interruptible: false,
        }),
        ssh: Ok(ssh),
    };
    let outcome = preflight(&mut world, &request).map_err(|why| match &moved {
        Some(done) => format!(
            "this host's bank moved to {} with move {} ({}): its daemon stays stopped behind /data/moved.json and its database is fenced, so there is nothing here to move (the check said: {why})",
            done.target, done.move_id, done.target_url
        ),
        None => why,
    });
    match (outcome, world.docker, world.ssh) {
        (Ok(plan), Ok(docker), Ok(ssh)) if !request.dry_run => {
            Some(command::transaction(&request, &plan, docker, ssh))
        }
        (outcome, _, _) => Some(finish(&request, outcome)),
    }
}

/// Print a preflight's outcome; the exit code.
fn finish(request: &Request, outcome: Result<Plan, String>) -> u8 {
    match outcome {
        // Under --json the outcome is one JSON document on stdout either way.
        Err(why) if request.json => {
            let report = json!({
                "dry_run": request.dry_run,
                "changed": false,
                "error": format!("{why}. {NOTHING}"),
            });
            say(true, &format!("{report}\n"));
            4
        }
        Err(why) => {
            say(false, &format!("move: {why}. {NOTHING}\n"));
            4
        }
        Ok(plan) => {
            let text = if request.json {
                format!("{}\n", document(&plan))
            } else {
                render(&plan, true)
            };
            if say(true, &text) { 0 } else { 120 }
        }
    }
}
