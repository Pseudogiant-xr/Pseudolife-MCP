//! Container forwarding; all named files belong to the invoking host.
use super::{
    args::{Export, Head, Stats},
    stats,
};
use crate::pg::resolution;
use std::{ffi::OsString, fs::File, process::Stdio};

fn runtime() -> Option<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()
}
fn add(args: &mut Vec<OsString>, flag: &str, value: Option<impl ToString>) {
    if let Some(value) = value {
        args.extend([flag.into(), value.to_string().into()]);
    }
}
fn no_bank(missing: resolution::Missing) -> u8 {
    stats::error(missing.say(
        "no bank found: set PSEUDOLIFE_MCP_DATABASE_URL to the bank's database URL (Docker tier: start the daemon, or run `docker exec -it pseudolife-mcp-daemon pseudolife-mcp board-audit ...` on its host)",
    ))
}
/// An explicit unsupported database setting must never select another bank.
fn local_answer() -> Option<u8> {
    if std::env::var_os("PSEUDOLIFE_MCP_DATABASE_URL").is_some_and(|v| !v.is_empty()) {
        return Some(super::bank::dsn_refusal());
    }
    let bank = crate::cli::retired::find_lite_bank(None)?;
    Some(stats::error(crate::cli::retired::found_lite_refusal(
        &bank,
        "board-audit",
    )))
}
fn forward(arguments: Vec<OsString>, stdout: Option<Stdio>) -> u8 {
    if let Some(code) = local_answer() {
        return code;
    }
    let Some(runtime) = runtime() else {
        return super::failed();
    };
    let note = crate::cli::retired::containers_bank("board-audit");
    runtime
        .block_on(resolution::run_in_daemon(
            "board-audit",
            &arguments,
            None,
            stdout,
            note.as_deref(),
        ))
        .map_or_else(no_bank, |code| code as u8)
}
pub(super) fn verify(head: Option<&Head>) -> u8 {
    let mut args = vec!["verify".into()];
    add(
        &mut args,
        "--expect-head",
        head.map(|(seq, hash)| format!("{seq}:{hash}")),
    );
    forward(args, None)
}
pub(super) fn redact(message_id: &str, reason: &str) -> u8 {
    let mut args = vec!["redact".into()];
    add(&mut args, "--message-id", Some(message_id));
    add(&mut args, "--reason", Some(reason));
    forward(args, None)
}
pub(super) fn export(export: &Export) -> u8 {
    if let Some(code) = local_answer() {
        return code;
    }
    let mut args = vec!["export".into()];
    add(&mut args, "--project", export.project.as_deref());
    add(&mut args, "--task", export.task.as_deref());
    add(&mut args, "--agent", export.agent.as_deref());
    add(
        &mut args,
        "--since",
        export.since.map(crate::pytext::float_repr),
    );
    add(
        &mut args,
        "--until",
        export.until.map(crate::pytext::float_repr),
    );
    let Some(out) = &export.out else {
        return forward(args, None);
    };
    let staged = match super::output::Staged::create(std::path::Path::new(out)) {
        Ok(f) => f,
        Err(e) => return super::output::failure("staging", &e),
    };
    let code = match staged.file().try_clone() {
        Ok(f) => forward(args, Some(Stdio::from(f))),
        Err(_) => super::failed(),
    };
    if code != 0 {
        return code;
    }
    staged
        .publish()
        .map_or_else(|e| super::output::failure("publication", &e), |()| 0)
}
pub(super) fn stats(stats: &Stats) -> u8 {
    if let Some(code) = local_answer() {
        return code;
    }
    let Some(runtime) = runtime() else {
        return super::failed();
    };
    runtime.block_on(async {
        let (docker, rust) = match resolution::daemon().await { Ok(found) => found, Err(missing) => return no_bank(missing) };
        let mut args = vec!["stats".into()];
        add(&mut args,"--since",stats.since.map(crate::pytext::float_repr));
        add(&mut args,"--until",stats.until.map(crate::pytext::float_repr));
        let durations = File::open(stats::durations_path(stats)).ok();
        if durations.is_some() { add(&mut args,"--durations",Some("/dev/stdin")); }
        let invocation = resolution::container_exec_for_engine(&docker,false,"board-audit",&args,rust);
        crate::stderrln!("pseudolife-mcp board-audit: no bank in this shell; running it inside the pseudolife-mcp-daemon container");
        if let Some(note) = crate::cli::retired::containers_bank("board-audit") { crate::stderrln!("{note}"); }
        let child = tokio::process::Command::new(&invocation[0]).args(&invocation[1..])
            .stdin(durations.map(Stdio::from).unwrap_or_else(Stdio::inherit))
            .stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true).spawn();
        let output = match child {
            Ok(child) => child.wait_with_output().await,
            Err(error) => Err(error),
        };
        match output {
            Err(error) => no_bank(resolution::Missing::Silent(error.to_string())),
            Ok(output) if !output.status.success() => resolution::exit_code(output.status) as u8,
            Ok(output) => stats::emit(stats,String::from_utf8_lossy(&output.stdout).as_bytes()),
        }
    })
}
