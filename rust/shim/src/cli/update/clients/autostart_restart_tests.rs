//! The autostart step's restart of a native extractor shim after an update.
//! The restart itself is injected: no test here touches a real registration.
use super::Output;
use super::autostart::{Query, Restarts, check_autostart};
use crate::extractor_shim::restart::{self, NativeRegistration, Outcome};
use crate::runtime::{self, Layout};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
};

/// A client home with one installed runtime behind its stable launcher.
struct Client {
    path: PathBuf,
    layout: Layout,
    current: runtime::Runtime,
}

impl Client {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("autostart-restart-{}", uuid::Uuid::new_v4()));
        crate::board::state::private_dir(&path).unwrap();
        let layout = Layout {
            root: path.join("runtimes"),
            launcher: path.join("bin").join(runtime::BINARY),
            user_bin: None,
            user_path: false,
        };
        fs::create_dir_all(path.join("bin")).unwrap();
        fs::write(&layout.launcher, b"launcher").unwrap();
        let binary = path.join("fixture-runtime");
        #[cfg(windows)]
        let mut bytes = b"MZ".to_vec();
        #[cfg(target_os = "linux")]
        let mut bytes = b"\x7fELF".to_vec();
        #[cfg(target_os = "macos")]
        let mut bytes = b"\xcf\xfa\xed\xfe".to_vec();
        bytes.extend_from_slice(b"9.9.9");
        fs::write(&binary, bytes).unwrap();
        let current = {
            let _lock = runtime::UpdateLock::acquire(&layout).unwrap();
            runtime::install_binary(&layout, "9.9.9", "pseudolife-mcp==9.9.9", None, &binary)
                .unwrap()
        };
        Self {
            path,
            layout,
            current,
        }
    }

    /// The unit `install-autostart` writes for `kind`, running `launcher`.
    fn unit(&self, kind: &str, launcher: &Path) -> Vec<u8> {
        let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let env = self.path.join("extractor-shims.env");
        format!(
            "# {}\n[Unit]\nDescription=Native {kind} extractor CLI shim\n\n[Service]\nExecStart={} {} {} {} {}\nRestart=on-failure\n",
            self.path.join("unit").display(),
            quote(&launcher.display().to_string()),
            quote("extractor-shim"),
            quote(kind),
            quote("--env-file"),
            quote(&env.display().to_string()),
        )
        .into_bytes()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// The name the step restarts `kind`'s default registration under.
fn name(kind: &str) -> &'static str {
    restart::default_name(kind)
}

struct Run {
    report: serde_json::Value,
    requests: Vec<(String, String, PathBuf, PathBuf)>,
}

/// The step over `claude`'s registration `text` (none for codex), with the
/// restart answering `outcome`.
fn step(client: &Client, text: Option<Vec<u8>>, outcome: Result<Outcome, restart::Failure>) -> Run {
    let requests = RefCell::new(Vec::new());
    let outcome = RefCell::new(Some(outcome));
    let query = |kind: &str, _: &str, _: &str| match (&text, kind) {
        (Some(text), "claude") => Query::Found(Output {
            code: 0,
            bytes: text.clone(),
        }),
        _ => Query::Absent,
    };
    let restart_fn = |request: &restart::Request| {
        requests.borrow_mut().push((
            request.kind.to_owned(),
            request.name.to_owned(),
            request.registration.launcher.clone(),
            request.expected.to_owned(),
        ));
        outcome
            .borrow_mut()
            .take()
            .expect("the step restarts each registration once")
    };
    let address = |_: &NativeRegistration| Some(("127.0.0.1".to_owned(), 8082));
    let restarts = Restarts {
        layout: &client.layout,
        restart: &restart_fn,
        address: &address,
    };
    let report = check_autostart(
        &query,
        Some(&client.layout.launcher),
        &client.layout.launcher,
        Some(&restarts),
    );
    Run {
        report,
        requests: requests.into_inner(),
    }
}

fn detail(run: &Run) -> &str {
    run.report["detail"].as_str().unwrap()
}

#[test]
fn a_registration_on_an_older_runtime_is_restarted_onto_the_launchers_current_one() {
    let client = Client::new();
    let text = client.unit("claude", &client.layout.launcher);
    let run = step(
        &client,
        Some(text),
        Ok(Outcome::Restarted {
            pid: 4242,
            status: 200,
        }),
    );
    assert_eq!(run.report["state"], "restarted", "{}", run.report);
    assert_eq!(
        run.requests,
        vec![(
            "claude".to_owned(),
            name("claude").to_owned(),
            PathBuf::from(client.layout.launcher.display().to_string()),
            client.current.executable(),
        )]
    );
    assert_eq!(
        detail(&run),
        format!(
            "claude: restarted extractor shim '{}' on runtime 9.9.9; it answers on 127.0.0.1:8082 (pid 4242)",
            name("claude")
        )
    );
}

#[test]
fn a_shim_already_on_the_current_runtime_is_reported_in_one_line() {
    let client = Client::new();
    let text = client.unit("claude", &client.layout.launcher);
    let run = step(&client, Some(text), Ok(Outcome::Current));
    assert_eq!(run.report["state"], "current", "{}", run.report);
    assert_eq!(
        detail(&run),
        format!(
            "claude: extractor shim '{}' already runs runtime 9.9.9",
            name("claude")
        )
    );
}

#[test]
fn a_stopped_registration_is_left_alone() {
    let client = Client::new();
    let text = client.unit("claude", &client.layout.launcher);
    let run = step(&client, Some(text), Ok(Outcome::NotRunning));
    assert_eq!(run.report["state"], "current", "{}", run.report);
    assert!(
        detail(&run).contains("is not running, so it was left alone"),
        "{}",
        detail(&run)
    );
}

#[test]
fn no_registration_restarts_nothing() {
    let client = Client::new();
    let run = step(&client, None, Ok(Outcome::Current));
    assert!(run.requests.is_empty());
    assert_eq!(run.report["state"], "none", "{}", run.report);
}

#[test]
fn a_failed_restart_fails_the_step_with_its_cause_and_the_retry() {
    let client = Client::new();
    let text = client.unit("claude", &client.layout.launcher);
    let run = step(
        &client,
        Some(text),
        Err("the restarted shim did not answer on port 8082 within 90 seconds".into()),
    );
    assert_eq!(run.report["state"], "failed", "{}", run.report);
    let detail = detail(&run);
    assert!(
        detail.contains("could not restart extractor shim")
            && detail.contains("did not answer on port 8082")
            && detail.contains("once that is fixed, run ")
            && detail.ends_with(&restart::retry_command(
                &client.layout.launcher,
                "claude",
                name("claude")
            )),
        "{detail}"
    );
}

#[test]
fn a_registration_pinned_to_a_numbered_runtime_is_reported_not_restarted() {
    let client = Client::new();
    let pinned = client.current.executable();
    let text = client.unit("claude", &pinned);
    let run = step(&client, Some(text), Ok(Outcome::Current));
    assert!(
        run.requests.is_empty(),
        "a pinned registration was restarted"
    );
    assert_eq!(run.report["state"], "stale", "{}", run.report);
    let detail = detail(&run);
    assert!(
        detail.contains("runs the numbered runtime")
            && detail.contains(&pinned.display().to_string()),
        "{detail}"
    );
    // On Windows the settings file's own rerun line (`config::rerun_command`),
    // elsewhere the shell's quoting of the same words.
    let launcher = client.layout.launcher.display().to_string();
    let env = client
        .path
        .join("extractor-shims.env")
        .display()
        .to_string();
    let command = if cfg!(windows) {
        format!(
            "& '{launcher}' extractor-shim install-autostart claude --env-file '{env}' --native-exe '{launcher}'"
        )
    } else {
        restart::quoted_command(&[
            launcher.clone(),
            "extractor-shim".into(),
            "install-autostart".into(),
            "claude".into(),
            "--env-file".into(),
            env,
            "--native-exe".into(),
            launcher,
        ])
    };
    assert!(detail.ends_with(&command), "{detail}\n{command}");
}

#[test]
fn a_pinned_registration_whose_runtime_was_removed_says_it_cannot_start() {
    let client = Client::new();
    let gone = client
        .layout
        .root
        .join("000099")
        .join(client.current.executable().file_name().unwrap());
    let run = step(
        &client,
        Some(client.unit("claude", &gone)),
        Ok(Outcome::Current),
    );
    assert!(
        run.requests.is_empty(),
        "a pinned registration was restarted"
    );
    assert_eq!(run.report["state"], "stale", "{}", run.report);
    let detail = detail(&run);
    assert!(
        detail.contains("is no longer installed, so it will not start again until you run")
            && detail.contains(&gone.display().to_string()),
        "{detail}"
    );
}

#[test]
fn a_launcher_this_client_did_not_install_is_left_alone() {
    let client = Client::new();
    let text = client.unit(
        "claude",
        &client.path.join("checkout/target/release/pseudolife-mcp"),
    );
    let run = step(&client, Some(text), Ok(Outcome::Current));
    assert!(run.requests.is_empty(), "a foreign launcher was restarted");
    assert_eq!(run.report["state"], "current", "{}", run.report);
}

#[test]
fn an_unreadable_registration_fails_instead_of_reading_as_none() {
    let client = Client::new();
    let query = |kind: &str, _: &str, _: &str| {
        if kind == "claude" {
            Query::Unreadable("Failed to connect to bus".into())
        } else {
            Query::Absent
        }
    };
    let restart_fn = |_: &restart::Request| -> Result<Outcome, restart::Failure> {
        panic!("nothing is restarted without a registration")
    };
    let address = |_: &NativeRegistration| None;
    let restarts = Restarts {
        layout: &client.layout,
        restart: &restart_fn,
        address: &address,
    };
    let report = check_autostart(
        &query,
        Some(&client.layout.launcher),
        &client.layout.launcher,
        Some(&restarts),
    );
    assert_eq!(report["state"], "failed", "{report}");
    let detail = report["detail"].as_str().unwrap();
    assert!(
        detail.contains("Failed to connect to bus")
            && detail.ends_with(&restart::retry_command(
                &client.layout.launcher,
                "claude",
                name("claude")
            )),
        "{detail}"
    );
}

#[test]
fn without_restarts_a_native_registration_is_only_reported() {
    let client = Client::new();
    let text = client.unit("claude", &client.layout.launcher);
    let query = |kind: &str, _: &str, _: &str| {
        if kind == "claude" {
            Query::Found(Output {
                code: 0,
                bytes: text.clone(),
            })
        } else {
            Query::Absent
        }
    };
    let report = check_autostart(&query, None, &client.layout.launcher, None);
    assert_eq!(report["state"], "current", "{report}");
}

/// Each registration `runs_launcher` asks about, keyed by default name.
fn registered<'a>(
    units: &'a [(&'a str, Vec<u8>)],
) -> impl Fn(&str) -> Result<Option<String>, String> + 'a {
    move |name| {
        Ok(units
            .iter()
            .find(|(kind, _)| restart::default_name(kind) == name)
            .map(|(_, unit)| String::from_utf8(unit.clone()).unwrap()))
    }
}

#[test]
fn an_extractor_autostart_on_the_launcher_is_a_reason_to_install_the_runtime() {
    let client = Client::new();
    for kind in ["claude", "codex"] {
        let units = [(kind, client.unit(kind, &client.layout.launcher))];
        assert!(
            restart::runs_launcher(&client.layout, &registered(&units)).unwrap(),
            "{kind}"
        );
    }
}

#[test]
fn no_extractor_autostart_on_the_launcher_is_no_reason_to_install() {
    let client = Client::new();
    // Nothing registered.
    assert!(!restart::runs_launcher(&client.layout, &registered(&[])).unwrap());
    // A registration pinned to a numbered runtime is reported, not a reason.
    let pinned = [(
        "claude",
        client.unit("claude", &client.current.executable()),
    )];
    assert!(!restart::runs_launcher(&client.layout, &registered(&pinned)).unwrap());
    // Another installation's launcher.
    let foreign = [(
        "codex",
        client.unit("codex", &client.path.join("other").join(runtime::BINARY)),
    )];
    assert!(!restart::runs_launcher(&client.layout, &registered(&foreign)).unwrap());
    // A codex unit under the claude name is not a claude registration.
    let crossed = client.unit("codex", &client.layout.launcher);
    let swapped = move |name: &str| {
        Ok((name == restart::default_name("claude"))
            .then(|| String::from_utf8(crossed.clone()).unwrap()))
    };
    assert!(!restart::runs_launcher(&client.layout, &swapped).unwrap());
}

#[test]
fn a_shim_left_alone_on_an_older_runtime_is_stale_not_failed() {
    let client = Client::new();
    for outcome in [Outcome::Unowned { pid: 5150 }, Outcome::Disabled] {
        let text = client.unit("claude", &client.layout.launcher);
        let run = step(&client, Some(text), Ok(outcome));
        assert_eq!(run.report["state"], "stale", "{}", run.report);
        assert_eq!(run.requests.len(), 1);
    }
}

#[test]
fn a_restart_that_left_the_shim_down_names_the_command_that_starts_it() {
    let client = Client::new();
    let text = client.unit("claude", &client.layout.launcher);
    let run = step(
        &client,
        Some(text),
        Err(restart::Failure {
            cause: "port 8082 stayed in use".into(),
            down: true,
        }),
    );
    assert_eq!(run.report["state"], "failed", "{}", run.report);
    let detail = detail(&run);
    assert!(
        detail.ends_with(&format!(
            "start it with {}",
            restart::start_command(restart::default_name("claude"))
        )),
        "{detail}"
    );
}

#[test]
fn an_unanswered_question_is_not_read_as_no_autostart() {
    let client = Client::new();
    let unreadable = |name: &str| -> Result<Option<String>, String> {
        if name == restart::default_name("claude") {
            Err("schtasks /Query exited 124: timed out".into())
        } else {
            Ok(None)
        }
    };
    assert_eq!(
        restart::runs_launcher(&client.layout, &unreadable),
        Err("schtasks /Query exited 124: timed out".into())
    );
    // A positive answer for the other kind still decides.
    let units = [("codex", client.unit("codex", &client.layout.launcher))];
    let found = registered(&units);
    let mixed = |name: &str| {
        if name == restart::default_name("claude") {
            Err("timed out".into())
        } else {
            found(name)
        }
    };
    assert_eq!(restart::runs_launcher(&client.layout, &mixed), Ok(true));
}
