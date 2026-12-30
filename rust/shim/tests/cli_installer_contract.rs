//! `pseudolife-mcp installer migrate-registrations`: the installers' move of
//! Python client registrations to the native launcher, in a private home.
mod common;
mod native_binary_fixture;
use pseudolife_stdio::runtime::{self, BINARY, Layout, UpdateLock};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("installer-contract-{}", uuid::Uuid::new_v4()));
        pseudolife_stdio::board::state::private_dir(&path).unwrap();
        fs::create_dir_all(path.join("claude")).unwrap();
        fs::create_dir_all(path.join("codex")).unwrap();
        Self(path)
    }
    fn layout(&self) -> Layout {
        Layout {
            root: self.0.join("runtimes"),
            launcher: self.0.join("bin").join(BINARY),
            user_bin: None,
            user_path: false,
        }
    }
    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
    /// The same run with `input` on stdin, as the installers pipe connect's plan.
    fn run_with_input(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"));
        command.env_clear();
        for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let layout = self.layout();
        command
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("LOCALAPPDATA", self.0.join("Local"))
            .env("APPDATA", self.0.join("Roaming"))
            .env("CODEX_HOME", self.0.join("codex"))
            .env("CLAUDE_CONFIG_DIR", self.0.join("claude"))
            .env("PATH", self.0.join("empty-path"))
            .env("PSEUDOLIFE_SHIM_RUNTIMES", layout.root)
            .env("PSEUDOLIFE_SHIM_LAUNCHER", layout.launcher)
            .env("PSEUDOLIFE_MCP_DAEMON_URL", "http://127.0.0.1:1")
            .envs(common::docker::environment(&self.0))
            .arg("installer")
            .args(args)
            .current_dir(&self.0);
        command
    }
    fn install_native(&self) {
        let layout = self.layout();
        let candidate = native_binary_fixture::installable(
            Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")),
            &self.0,
        );
        let _lock = UpdateLock::acquire(&layout).unwrap();
        runtime::install_binary(&layout, "1.0.0", "pseudolife-mcp==1.0.0", None, &candidate)
            .unwrap();
    }
    /// A venv as pipx or the Python runtime installer leaves it; `editable`
    /// adds the PEP 660 marker a `pip install -e` writes.
    fn venv(&self, name: &str, editable: bool) -> PathBuf {
        let root = self.0.join(name);
        let (scripts, site) = if cfg!(windows) {
            (root.join("Scripts"), root.join("Lib").join("site-packages"))
        } else {
            (root.join("bin"), root.join("lib/python3.12/site-packages"))
        };
        fs::create_dir_all(&scripts).unwrap();
        fs::create_dir_all(site.join("pseudolife_mcp-0.23.1.dist-info")).unwrap();
        fs::write(root.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
        if editable {
            fs::write(
                site.join("__editable__.pseudolife_mcp-0.23.1.pth"),
                "/src\n",
            )
            .unwrap();
        }
        let command = scripts.join(BINARY);
        fs::write(&command, b"python console script").unwrap();
        command
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn claude_config(command: &Path) -> Value {
    json!({"mcpServers": {"pseudolife-memory": {
        "type": "stdio", "command": command, "args": [],
        "env": {"PSEUDOLIFE_MCP_NO_SPAWN": "1", "PSEUDOLIFE_WRITER_ID": "claude-code"},
    }}, "other": {"kept": true}})
}

fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "not JSON: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// The installers' one probe of a staged release (ops/install-native.sh,
/// NATIVE_INSTALLER_PROTOCOL): exactly this line on stdout, exit 0, and no
/// other output; anything after the flag is a usage error.
#[test]
fn the_capability_probe_names_the_installer_protocol_and_nothing_else() {
    // The level is the one the source declares; the Python tests hold it
    // equal to the installers' NATIVE_INSTALLER_PROTOCOL.
    let level = include_str!("../src/cli/installer/mod.rs")
        .lines()
        .find_map(|line| line.strip_prefix("pub const INSTALLER_PROTOCOL: u32 = "))
        .and_then(|rest| rest.strip_suffix(';'))
        .expect("mod.rs declares INSTALLER_PROTOCOL");
    let home = Home::new();
    let output = home.run(&["--capability"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("pseudolife-mcp installer-protocol {level}\n")
    );
    assert!(output.stderr.is_empty(), "{output:?}");
    let extra = home.run(&["--capability", "--json"]);
    assert_eq!(extra.status.code(), Some(2), "{extra:?}");
    assert!(extra.stdout.is_empty());
}

#[test]
fn refuses_without_the_native_client_and_changes_nothing() {
    let home = Home::new();
    let pipx = home.venv("pipx-venv", false);
    let file = home.0.join("claude").join(".claude.json");
    let before = serde_json::to_vec_pretty(&claude_config(&pipx)).unwrap();
    fs::write(&file, &before).unwrap();
    let output = home.run(&["migrate-registrations", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    let report = report(&output);
    assert_eq!(report["state"], "failed");
    assert!(
        report["detail"]
            .as_str()
            .unwrap()
            .contains("nothing was changed"),
        "{report}"
    );
    assert_eq!(fs::read(&file).unwrap(), before);
    assert!(
        !home.layout().root.exists(),
        "a refusal created the runtimes directory"
    );
}

#[test]
fn refuses_when_the_launcher_is_not_the_native_binary() {
    let home = Home::new();
    home.install_native();
    // A Python updater rewrote the stable launcher; the native runtime stayed.
    fs::write(&home.layout().launcher, b"python launcher").unwrap();
    let pipx = home.venv("pipx-venv", false);
    let file = home.0.join("claude").join(".claude.json");
    let before = serde_json::to_vec_pretty(&claude_config(&pipx)).unwrap();
    fs::write(&file, &before).unwrap();
    let output = home.run(&["migrate-registrations", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(report(&output)["state"], "failed");
    assert_eq!(fs::read(&file).unwrap(), before);
}

#[test]
fn a_held_update_lock_refuses_and_changes_nothing() {
    let home = Home::new();
    home.install_native();
    let pipx = home.venv("pipx-venv", false);
    let file = home.0.join("claude").join(".claude.json");
    let before = serde_json::to_vec_pretty(&claude_config(&pipx)).unwrap();
    fs::write(&file, &before).unwrap();
    let held = UpdateLock::acquire(&home.layout()).unwrap();
    let output = home.run(&["migrate-registrations", "--json"]);
    drop(held);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(report(&output)["state"], "failed");
    assert_eq!(fs::read(&file).unwrap(), before);
}

#[test]
fn a_self_spawning_registration_is_left_alone() {
    let home = Home::new();
    home.install_native();
    let pipx = home.venv("pipx-venv", false);
    let file = home.0.join("claude").join(".claude.json");
    // No PSEUDOLIFE_MCP_NO_SPAWN: this client starts its own daemon.
    let config = json!({"mcpServers": {"pseudolife-memory": {"command": pipx, "args": []}}});
    let before = serde_json::to_vec_pretty(&config).unwrap();
    fs::write(&file, &before).unwrap();
    let output = home.run(&["migrate-registrations", "--json"]);
    let moved = report(&output);
    assert_eq!(output.status.code(), Some(0), "{moved}");
    assert_eq!(moved["left"][0]["state"], "spawning", "{moved}");
    assert_eq!(moved["registrations"], json!([]), "{moved}");
    assert_eq!(fs::read(&file).unwrap(), before);
}

/// Another bank is no reason to touch an entry, and neither is a
/// `pseudolife-mcp` that is no longer on disk. For the bank of this run the
/// report gives the two commands that make a new entry; for any other address
/// it says what to correct, and names no command that removes the entry.
#[test]
fn an_entry_whose_launcher_is_gone_is_left_and_the_report_says_how_to_replace_it() {
    const HERE: &str = "http://127.0.0.1:8765";
    const FAR: &str = "https://bank.example.com:443";
    const FAR6: &str = "https://[2001:db8::1]:443";
    const ALSO: &str = "If its `cwd` or its login file (`PSEUDOLIFE_MCP_TOKEN_FILE`) is gone too, correct that as well";
    let home = Home::new();
    home.install_native();
    let gone = home.0.join("old-place").join(BINARY);
    let run_file = home.0.join("far bank").join("run.token");
    let run_file = run_file.to_str().unwrap();
    let run = |client: &str, env: Value, more: &[&str]| {
        let (file, text) = match client {
            "codex" => {
                // A JSON string is a TOML one.
                let command = json!(gone);
                let mut text = format!(
                    "[mcp_servers.pseudolife-memory]\ncommand = {command}\ncwd = \"own\"\n\n[mcp_servers.pseudolife-memory.env]\n"
                );
                for (key, value) in env.as_object().unwrap() {
                    text.push_str(&format!("{key} = {value}\n"));
                }
                (home.0.join("codex/config.toml"), text)
            }
            _ => {
                let file = if client == "gemini" {
                    ".gemini/settings.json"
                } else {
                    "claude/.claude.json"
                };
                let entry = json!({"command": gone, "timeout": 7, "cwd": "own", "env": env});
                let text = json!({"mcpServers": {"pseudolife-memory": entry}}).to_string();
                (home.0.join(file), text)
            }
        };
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, &text).unwrap();
        let mut arguments = vec!["migrate-registrations", "--client", client, "--json"];
        arguments.extend(more);
        let output = home.run(&arguments);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        let report = report(&output);
        assert_eq!(report["registrations"], json!([]), "{report}");
        assert_eq!(report["old_unregistered"], json!([]), "{report}");
        assert_eq!(report["left"][0]["state"], "gone", "{report}");
        let detail = report["left"][0]["detail"].as_str().unwrap().to_owned();
        assert!(
            detail.contains(&format!("{} is no longer on disk", gone.display()))
                && detail.contains("was left as it is")
                && !detail.contains("synthetic"),
            "{detail}"
        );
        detail
    };
    let sh = ["--installer", "sh", "--daemon-url", HERE];
    let ps1 = ["--installer", "ps1", "--daemon-url", HERE];
    let far_run = ["--daemon-url", FAR, "--token-file", run_file];
    common::docker::stand_in(&home.0, 8765, None);
    // The bank of this run, named or not: two commands. The second one gives
    // an own token file only for a bank on another computer.
    for (client, name, remove) in [
        (
            "claude-code",
            "claude",
            "claude mcp remove --scope user pseudolife-memory",
        ),
        ("codex", "codex", "codex mcp remove pseudolife-memory"),
        (
            "gemini",
            "gemini",
            "gemini mcp remove -s user pseudolife-memory",
        ),
    ] {
        for (bank, run_of, again) in [
            (HERE, sh.to_vec(), format!("ops/install.sh --client {name}")),
            (
                HERE,
                ps1.to_vec(),
                format!(r"ops\install.ps1 -Client {name}"),
            ),
            (
                FAR,
                [&["--installer", "sh"], &far_run[..]].concat(),
                format!(
                    "ops/install.sh --client {name} --client-only --daemon-url {FAR} --token-file '{run_file}'"
                ),
            ),
            (
                FAR,
                [&["--installer", "ps1"], &far_run[..]].concat(),
                format!(
                    r"ops\install.ps1 -Client {name} -ClientOnly -DaemonUrl {FAR} -TokenFile '{run_file}'"
                ),
            ),
        ] {
            for env in [json!({}), json!({"PSEUDOLIFE_MCP_DAEMON_URL": bank})] {
                let named = env != json!({});
                let detail = run(client, env, &run_of);
                assert!(
                    detail.contains(&format!("run `{remove}`, then `{again}`."))
                        && detail.contains("removes your own settings"),
                    "{detail}"
                );
                assert_eq!(
                    detail.contains(&format!("names the bank at {bank}")),
                    named,
                    "{detail}"
                );
            }
        }
        // zsh takes the brackets of an IPv6 address for a pattern.
        for (installer, again) in [
            (
                "sh",
                format!(
                    "ops/install.sh --client {name} --client-only --daemon-url '{FAR6}' --token-file '{run_file}'"
                ),
            ),
            (
                "ps1",
                format!(
                    r"ops\install.ps1 -Client {name} -ClientOnly -DaemonUrl '{FAR6}' -TokenFile '{run_file}'"
                ),
            ),
        ] {
            let detail = run(
                client,
                json!({"PSEUDOLIFE_MCP_DAEMON_URL": FAR6}),
                &[
                    "--installer",
                    installer,
                    "--daemon-url",
                    FAR6,
                    "--token-file",
                    run_file,
                ],
            );
            assert!(
                detail.contains(&format!("run `{remove}`, then `{again}`.")),
                "{detail}"
            );
        }
        // Any other address: no command that removes the entry, because the
        // installer may refuse the one that would make it again.
        let launcher = json!(home.layout().launcher).to_string();
        for (env, run_of, address) in [
            (
                json!({"PSEUDOLIFE_MCP_DAEMON_URL": "https://bank.example.com", "PSEUDOLIFE_MCP_TOKEN": "synthetic"}),
                &sh[..],
                FAR,
            ),
            (
                json!({"PSEUDOLIFE_MCP_DAEMON_URL": "http://localhost:8765"}),
                &sh[..],
                "http://localhost:8765",
            ),
            (
                json!({"PSEUDOLIFE_MCP_DAEMON_URL": HERE}),
                &far_run[..],
                HERE,
            ),
            // A rerun without this address would go to the default one.
            (
                json!({"PSEUDOLIFE_MCP_DAEMON_URL": "http://localhost:8765"}),
                &["--daemon-url", "http://localhost:8765"][..],
                "http://localhost:8765",
            ),
            (
                json!({"PSEUDOLIFE_MCP_DAEMON_URL": "https://me:synthetic@bank.example.com"}),
                &sh[..],
                "cannot be read",
            ),
        ] {
            let detail = run(client, env, run_of);
            assert!(
                detail.contains(address)
                    && detail.contains(&format!(
                        "set `command` in that entry to {launcher}. {ALSO}; the rest can stay."
                    )),
                "{detail}"
            );
            assert!(
                !detail.contains(" mcp remove") && !detail.contains("ops/install.sh"),
                "{detail}"
            );
        }
    }
    // The installer gives an app this computer's token only at the address at
    // which Docker publishes the daemon, so it would refuse the second command
    // here. A bank on another computer is not asked about.
    common::docker::stand_in(&home.0, 8766, None);
    for client in ["claude-code", "codex", "gemini"] {
        for (env, bank) in [
            (
                json!({"PSEUDOLIFE_MCP_DAEMON_URL": HERE}),
                "names the bank at http://127.0.0.1:8765",
            ),
            (json!({}), "names no bank"),
        ] {
            let detail = run(client, env, &sh);
            assert!(
                detail.contains(bank)
                    && detail.contains("set `command` in that entry to ")
                    && detail.ends_with(&format!("{ALSO}.")),
                "{detail}"
            );
            assert!(
                !detail.contains(" mcp remove") && !detail.contains("ops/install.sh"),
                "{detail}"
            );
        }
        let far = json!({"PSEUDOLIFE_MCP_DAEMON_URL": FAR});
        assert!(run(client, far, &far_run).contains(" mcp remove "));
    }
}

/// Near misses: the launcher itself, also with a folder of the user's own,
/// another program that is gone, and a `pseudolife-mcp` that is there but that
/// nothing here installed, on Windows also written without its `.exe`.
#[test]
fn an_entry_that_is_not_gone_is_left_without_that_advice() {
    let home = Home::new();
    home.install_native();
    let file = home.0.join(".gemini").join("settings.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let foreign = home.0.join("own").join(BINARY);
    fs::create_dir_all(foreign.parent().unwrap()).unwrap();
    fs::write(&foreign, "own bridge").unwrap();
    for (command, state) in [
        (home.layout().launcher, "current"),
        (home.0.join("old-place").join("bridge"), "unmanaged"),
        #[cfg(windows)]
        (foreign.with_extension(""), "unknown"),
        (foreign, "unknown"),
    ] {
        let entry =
            json!({"command": command, "cwd": "own", "env": {"PSEUDOLIFE_MCP_NO_SPAWN": "1"}});
        let text = json!({"mcpServers": {"pseudolife-memory": entry}}).to_string();
        fs::write(&file, &text).unwrap();
        let output = home.run(&["migrate-registrations", "--client", "gemini", "--json"]);
        let report = report(&output);
        let row = if state == "current" {
            &report["registrations"][0]
        } else {
            &report["left"][0]
        };
        assert_eq!(row["state"], state, "{report}");
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }
}

#[test]
fn a_gemini_file_with_comments_is_read_and_never_rewritten() {
    let home = Home::new();
    home.install_native();
    let layout = home.layout();
    // GEMINI_CLI_HOME takes the place of the home folder.
    let folder = home.0.join("gemini-home").join(".gemini");
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("settings.json");
    let run = |command: &Path| {
        let text = format!(
            "{{\n  // mine\n  \"mcpServers\": {{\"pseudolife-memory\": {{\"command\": {}, \"env\": {{\"PSEUDOLIFE_MCP_NO_SPAWN\": \"1\"}}}}}}\n}}\n",
            serde_json::to_string(command).unwrap()
        );
        fs::write(&file, &text).unwrap();
        let output = home
            .command(&["migrate-registrations", "--client", "gemini", "--json"])
            .env("GEMINI_CLI_HOME", home.0.join("gemini-home"))
            .output()
            .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        report(&output)
    };
    let current = run(&layout.launcher);
    assert_eq!(current["registrations"][0]["state"], "current", "{current}");
    let old = run(&layout.root.join("000001").join(BINARY));
    assert_eq!(old["registrations"][0]["state"], "failed", "{old}");
    let detail = old["registrations"][0]["detail"].as_str().unwrap();
    assert!(detail.contains("has comments"), "{detail}");
    assert!(
        detail.contains(&layout.launcher.display().to_string()),
        "{detail}"
    );
}

#[test]
fn moves_python_registrations_keeps_editable_ones_and_names_the_old_client() {
    let home = Home::new();
    home.install_native();
    let layout = home.layout();
    // The old Python client the runtime installer made, beside the native one.
    let old_runtime = layout.root.join("000000");
    fs::create_dir_all(&old_runtime).unwrap();
    fs::write(old_runtime.join("pyvenv.cfg"), "home = /usr/bin\n").unwrap();
    let pipx = home.venv("pipx-venv", false);
    let editable = home.venv("checkout-venv", true);
    let claude = home.0.join("claude").join(".claude.json");
    fs::write(
        &claude,
        serde_json::to_vec_pretty(&claude_config(&pipx)).unwrap(),
    )
    .unwrap();
    let gemini_dir = home.0.join(".gemini");
    fs::create_dir_all(&gemini_dir).unwrap();
    let gemini = gemini_dir.join("settings.json");
    let gemini_before = serde_json::to_vec_pretty(&claude_config(&editable)).unwrap();
    fs::write(&gemini, &gemini_before).unwrap();
    let codex = home.0.join("codex").join("config.toml");
    fs::write(
        &codex,
        format!(
            "model = \"x\"\n\n[mcp_servers.pseudolife-memory]\ncommand = {}\nargs = []\nenv = {{ PSEUDOLIFE_MCP_NO_SPAWN = \"1\" }}\n",
            serde_json::to_string(&pipx).unwrap()
        ),
    )
    .unwrap();

    let output = home.run(&["migrate-registrations", "--json"]);
    let first = report(&output);
    assert_eq!(output.status.code(), Some(0), "{first}");
    let states: Vec<(String, String)> = first["registrations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["client"].as_str().unwrap().into(),
                r["state"].as_str().unwrap().into(),
            )
        })
        .collect();
    assert!(
        states.contains(&("claude-code".into(), "migrated".into())),
        "{first}"
    );
    assert!(
        states.contains(&("codex".into(), "migrated".into())),
        "{first}"
    );
    assert_eq!(first["left"][0]["client"], "gemini", "{first}");
    assert_eq!(first["left"][0]["state"], "editable", "{first}");
    let unregistered: Vec<&str> = first["old_unregistered"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert_eq!(unregistered.len(), 2, "{first}");
    assert!(
        unregistered.iter().any(|p| p.ends_with("000000")),
        "{first}"
    );
    assert!(
        unregistered
            .iter()
            .any(|p| Path::new(p) == pipx.parent().unwrap().parent().unwrap()),
        "{first}"
    );
    assert_eq!(first["old_in_use"], json!([]), "{first}");
    let moved: Value = serde_json::from_slice(&fs::read(&claude).unwrap()).unwrap();
    let entry = &moved["mcpServers"]["pseudolife-memory"];
    assert!(runtime::same_path(
        Path::new(entry["command"].as_str().unwrap()),
        &layout.launcher
    ));
    assert_eq!(entry["env"]["PSEUDOLIFE_WRITER_ID"], "claude-code");
    assert_eq!(moved["other"]["kept"], true);
    let codex_text = fs::read_to_string(&codex).unwrap();
    assert!(codex_text.starts_with("model = \"x\""), "{codex_text}");
    assert!(
        codex_text.contains(&serde_json::to_string(&layout.launcher).unwrap()),
        "{codex_text}"
    );
    assert_eq!(fs::read(&gemini).unwrap(), gemini_before);
    for row in first["registrations"].as_array().unwrap() {
        assert!(
            Path::new(row["backup"].as_str().unwrap()).is_file(),
            "{row}"
        );
    }

    // A rerun changes nothing and says so in one line.
    let text = home.run(&[
        "migrate-registrations",
        "--client",
        "claude-code",
        "--client",
        "codex",
    ]);
    assert_eq!(text.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&text.stdout).trim(),
        format!(
            "claude-code, codex already run the native client; nothing changed (the old Python client is still on disk, unregistered: {})",
            layout.root.join("000000").display()
        )
    );
    // Unfiltered, the editable Gemini registration joins the same line.
    let all = home.run(&["migrate-registrations"]);
    let all = String::from_utf8_lossy(&all.stdout);
    assert_eq!(all.trim().lines().count(), 1, "{all}");
    assert!(all.contains("gemini still runs"), "{all}");
}

#[test]
fn a_shared_python_install_still_in_use_is_never_called_unregistered() {
    let home = Home::new();
    home.install_native();
    let pipx = home.venv("pipx-venv", false);
    let claude = home.0.join("claude").join(".claude.json");
    let claude_before = serde_json::to_vec_pretty(&claude_config(&pipx)).unwrap();
    fs::write(&claude, &claude_before).unwrap();
    fs::write(
        home.0.join("codex").join("config.toml"),
        format!(
            "[mcp_servers.pseudolife-memory]
command = {}
env = {{ PSEUDOLIFE_MCP_NO_SPAWN = \"1\" }}
",
            serde_json::to_string(&pipx).unwrap()
        ),
    )
    .unwrap();
    let output = home.run(&["migrate-registrations", "--client", "codex", "--json"]);
    let moved = report(&output);
    assert_eq!(output.status.code(), Some(0), "{moved}");
    assert_eq!(moved["registrations"][0]["state"], "migrated", "{moved}");
    assert_eq!(moved["old_unregistered"], json!([]), "{moved}");
    assert_eq!(
        Path::new(moved["old_in_use"][0].as_str().unwrap()),
        pipx.parent().unwrap().parent().unwrap(),
        "{moved}"
    );
    assert_eq!(fs::read(&claude).unwrap(), claude_before);
}

#[test]
fn an_unreadable_unselected_client_does_not_block_the_selected_one() {
    let home = Home::new();
    home.install_native();
    let pipx = home.venv("pipx-venv", false);
    fs::write(home.0.join("claude").join(".claude.json"), b"{ not json").unwrap();
    fs::write(
        home.0.join("codex").join("config.toml"),
        format!(
            "[mcp_servers.pseudolife-memory]
command = {}
env = {{ PSEUDOLIFE_MCP_NO_SPAWN = \"1\" }}
",
            serde_json::to_string(&pipx).unwrap()
        ),
    )
    .unwrap();
    let output = home.run(&["migrate-registrations", "--client", "codex", "--json"]);
    let moved = report(&output);
    assert_eq!(output.status.code(), Some(0), "{moved}");
    assert_eq!(moved["registrations"][0]["state"], "migrated", "{moved}");
    // The broken Claude file means nobody can confirm the old install is unused.
    assert_eq!(moved["old_unconfirmed"], true, "{moved}");
    assert_eq!(moved["old_unregistered"], json!([]), "{moved}");
}

#[test]
fn usage_errors_exit_two_before_reading_anything() {
    let home = Home::new();
    for args in [
        &["migrate-registrations", "--client", "claude"][..],
        &["migrate-registrations", "--bogus"],
        &["unknown-step"],
        &[],
    ] {
        let output = home.run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

/// Issue #1908: the installers' `connect-report codex-only` probe through the
/// real dispatch. A plan whose only changes are Codex rows answers
/// `codex-only`; a change of any other client, the environment or an
/// unattended-update schedule answers an empty line.
#[test]
fn the_codex_only_probe_answers_through_the_installer_dispatch() {
    let home = Home::new();
    let row = |client: &str, place: &str, state: &str| json!({"client": client, "place": place, "state": state});
    let codex = [
        row("codex", "registration", "change"),
        row("codex", "connection", "change"),
        row("gemini", "registration", "current"),
    ];
    let probe = |rows: Vec<Value>| {
        let plan = json!({"exit": 0, "rows": rows}).to_string();
        let output = home.run_with_input(&["connect-report", "codex-only"], &plan);
        assert_eq!(output.status.code(), Some(0), "{plan}");
        assert!(output.stderr.is_empty(), "{plan}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(probe(codex.to_vec()), "codex-only\n");
    for other in [
        row("gemini", "registration", "change"),
        row("environment", "user", "change"),
        row("unattended-update", "client-schedule", "change"),
    ] {
        let mut rows = codex.to_vec();
        rows.push(other.clone());
        assert_eq!(probe(rows), "\n", "{other}");
    }
}

/// Issue #1908: `installer codex-token-copy` through the real dispatch, on
/// the two answers that start no Codex app-server. A Codex home without
/// config.toml holds no registration (and is not created); a configured home
/// with no Codex CLI to ask is unknown, exit 1, so the installers apply
/// connect's plan as before.
#[test]
fn the_token_copy_step_answers_without_starting_codex() {
    let home = Home::new();
    let token = home.0.join("token");
    let args = [
        "codex-token-copy",
        "--daemon-url",
        "http://10.0.0.9:8765",
        "--token-file",
        token.to_str().unwrap(),
    ];
    let codex = home.0.join("codex");
    let output = home.run(&args);
    let result = report(&output);
    assert_eq!(output.status.code(), Some(0), "{result}");
    assert_eq!(result["state"], "unregistered", "{result}");
    assert_eq!(fs::read_dir(&codex).unwrap().count(), 0, "{result}");

    // No codex on PATH (an empty folder), no CODEX_CLI_PATH, an empty LOCALAPPDATA.
    fs::write(codex.join("config.toml"), "model = \"fixture\"\n").unwrap();
    let output = home.run(&args);
    let result = report(&output);
    assert_eq!(output.status.code(), Some(1), "{result}");
    assert_eq!(result["state"], "unknown", "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("Codex CLI is unavailable"),
        "{result}"
    );
    assert_eq!(
        fs::read_to_string(codex.join("config.toml")).unwrap(),
        "model = \"fixture\"\n"
    );
}

#[test]
fn expose_links_the_launcher_once_and_reruns_quietly() {
    let home = Home::new();
    home.install_native();
    let bin = home.0.join("user-bin");
    let run = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"));
        command.env_clear();
        for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let layout = home.layout();
        command
            .env("HOME", &home.0)
            .env("USERPROFILE", &home.0)
            .env("PATH", home.0.join("empty-path"))
            .env("PSEUDOLIFE_SHIM_RUNTIMES", layout.root)
            .env("PSEUDOLIFE_SHIM_LAUNCHER", layout.launcher)
            .env("PSEUDOLIFE_SHIM_USER_BIN", &bin)
            .args(["installer", "expose", "--json"])
            .output()
            .unwrap()
    };
    let first = run();
    let first_report = report(&first);
    assert_eq!(first.status.code(), Some(0), "{first_report}");
    let second = report(&run());
    if cfg!(unix) {
        assert_eq!(first_report["state"], "linked", "{first_report}");
        assert_eq!(second["state"], "current", "{second}");
    } else {
        assert_ne!(first_report["state"], "failed", "{first_report}");
    }
}

#[cfg(unix)]
#[test]
fn expose_moves_the_old_python_entry_aside_and_leaves_a_foreign_one() {
    for (content, moved) in [
        (
            "#!/usr/bin/python3\nimport sys\nfrom pseudolife_memory.cli import main\nsys.exit(main())\n",
            true,
        ),
        ("#!/bin/sh\necho another tool\n", false),
    ] {
        let home = Home::new();
        home.install_native();
        let bin = home.0.join("user-bin");
        fs::create_dir_all(&bin).unwrap();
        let entry = bin.join(BINARY);
        fs::write(&entry, content).unwrap();
        let layout = home.layout();
        let mut command = Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"));
        command
            .env_clear()
            .env("HOME", &home.0)
            .env("PATH", &bin)
            .env("PSEUDOLIFE_SHIM_RUNTIMES", layout.root)
            .env("PSEUDOLIFE_SHIM_LAUNCHER", &layout.launcher)
            .env("PSEUDOLIFE_SHIM_USER_BIN", &bin)
            .args(["installer", "expose", "--json"]);
        let output = command.output().unwrap();
        let result = report(&output);
        assert_eq!(output.status.code(), Some(0), "{result}");
        let asides: Vec<_> = fs::read_dir(&bin)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".python-"))
            .collect();
        if moved {
            assert_eq!(result["state"], "replaced", "{result}");
            assert_eq!(asides.len(), 1, "{result}");
            assert_eq!(fs::read_to_string(asides[0].path()).unwrap(), content);
            assert_eq!(
                fs::canonicalize(&entry).unwrap(),
                fs::canonicalize(&layout.launcher).unwrap()
            );
        } else {
            assert_eq!(result["state"], "left", "{result}");
            assert!(asides.is_empty(), "{result}");
            assert_eq!(fs::read_to_string(&entry).unwrap(), content);
        }
    }
}

#[cfg(unix)]
#[test]
fn expose_keeps_the_old_entry_while_a_self_spawning_registration_runs_it() {
    let home = Home::new();
    home.install_native();
    let bin = home.0.join("user-bin");
    fs::create_dir_all(&bin).unwrap();
    let entry = bin.join(BINARY);
    let content = "#!/usr/bin/python3\nfrom pseudolife_memory.cli import main\nmain()\n";
    fs::write(&entry, content).unwrap();
    // No PSEUDOLIFE_MCP_NO_SPAWN: this client starts its own daemon through the entry.
    fs::write(
        home.0.join("claude").join(".claude.json"),
        serde_json::to_vec(
            &json!({"mcpServers": {"pseudolife-memory": {"command": entry, "args": []}}}),
        )
        .unwrap(),
    )
    .unwrap();
    let layout = home.layout();
    let output = Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"))
        .env_clear()
        .env("HOME", &home.0)
        .env("CLAUDE_CONFIG_DIR", home.0.join("claude"))
        .env("CODEX_HOME", home.0.join("codex"))
        .env("PATH", &bin)
        .env("PSEUDOLIFE_SHIM_RUNTIMES", layout.root)
        .env("PSEUDOLIFE_SHIM_LAUNCHER", &layout.launcher)
        .env("PSEUDOLIFE_SHIM_USER_BIN", &bin)
        .args(["installer", "expose", "--json"])
        .output()
        .unwrap();
    let result = report(&output);
    assert_eq!(output.status.code(), Some(0), "{result}");
    assert_eq!(result["state"], "left", "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("claude-code registration still runs it"),
        "{result}"
    );
    assert_eq!(fs::read_to_string(&entry).unwrap(), content);
}

/// A registration that names the bare command reaches the old entry through
/// PATH, not through the installer's working directory.
#[cfg(unix)]
#[test]
fn expose_keeps_the_old_entry_a_bare_command_reaches_through_path() {
    let home = Home::new();
    home.install_native();
    let bin = home.0.join("user-bin");
    fs::create_dir_all(&bin).unwrap();
    let entry = bin.join(BINARY);
    let content = "#!/usr/bin/python3\nfrom pseudolife_memory.cli import main\nmain()\n";
    fs::write(&entry, content).unwrap();
    // Self-spawning (no PSEUDOLIFE_MCP_NO_SPAWN), so the move leaves it alone.
    fs::write(
        home.0.join("claude").join(".claude.json"),
        serde_json::to_vec(
            &json!({"mcpServers": {"pseudolife-memory": {"command": BINARY, "args": []}}}),
        )
        .unwrap(),
    )
    .unwrap();
    let layout = home.layout();
    let output = Command::new(env!("CARGO_BIN_EXE_pseudolife-stdio"))
        .env_clear()
        .env("HOME", &home.0)
        .env("CLAUDE_CONFIG_DIR", home.0.join("claude"))
        .env("CODEX_HOME", home.0.join("codex"))
        .env("PATH", &bin)
        .env("PSEUDOLIFE_SHIM_RUNTIMES", layout.root)
        .env("PSEUDOLIFE_SHIM_LAUNCHER", &layout.launcher)
        .env("PSEUDOLIFE_SHIM_USER_BIN", &bin)
        // Not the user bin: a relative lookup would miss the entry.
        .current_dir(&home.0)
        .args(["installer", "expose", "--json"])
        .output()
        .unwrap();
    let result = report(&output);
    assert_eq!(output.status.code(), Some(0), "{result}");
    assert_eq!(result["state"], "left", "{result}");
    assert!(
        result["detail"]
            .as_str()
            .unwrap()
            .contains("claude-code registration still runs it"),
        "{result}"
    );
    assert_eq!(fs::read_to_string(&entry).unwrap(), content);
}

/// A `docker` whose `inspect` prints the daemon container's labels from
/// `FAKE_LABELS` (or, when that file is absent, says there is no such
/// container) and fails every other call (exit 3), logging each call.
fn labels_docker(home: &Home) -> PathBuf {
    #[cfg(windows)]
    let (name, script) = (
        "labels-docker.cmd",
        "@echo off\r\n>>\"%FAKE_CALLS%\" echo %*\r\nif not \"%~1\"==\"inspect\" exit /b 3\r\nif not exist \"%FAKE_LABELS%\" (echo Error: No such object: pseudolife-mcp-daemon 1>&2& exit /b 1)\r\ntype \"%FAKE_LABELS%\"\r\nexit /b 0\r\n",
    );
    #[cfg(unix)]
    let (name, script) = (
        "labels-docker",
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FAKE_CALLS\"\n[ \"$1\" = inspect ] || exit 3\n[ -f \"$FAKE_LABELS\" ] || { echo 'Error: No such object: pseudolife-mcp-daemon' >&2; exit 1; }\n# Builtins only: the test's PATH names no program.\nIFS= read -r line < \"$FAKE_LABELS\"\nprintf '%s\\n' \"$line\"\n",
    );
    let bin = home.0.join("fake-bin");
    fs::create_dir_all(&bin).unwrap();
    let path = bin.join(name);
    #[cfg(windows)]
    fs::write(&path, script).unwrap();
    // A shell writes it, so no descriptor of this process names the file
    // when it runs (ETXTBSY).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(
            Command::new("/bin/sh")
                .args(["-c", "printf '%s' \"$2\" > \"$1\"", "sh"])
                .arg(&path)
                .arg(script)
                .status()
                .unwrap()
                .success()
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    path
}

/// #1968: stage 4b asks `engine foreign` before its bearer refusal, so it
/// refuses another release's unfinished Rust container with exactly the
/// refusal `prepare` gives it, passes everything else, and only inspects.
#[test]
fn engine_foreign_refuses_only_another_releases_unfinished_rust_daemon() {
    let home = Home::new();
    let repo = home.0.join("repo");
    fs::create_dir_all(repo.join("rust/shim")).unwrap();
    fs::write(
        repo.join("rust/shim/Cargo.toml"),
        "[package]\nname = \"pseudolife-stdio\"\nversion = \"0.23.0\"\n",
    )
    .unwrap();
    let docker = labels_docker(&home);
    let labels = home.0.join("labels.json");
    let calls = home.0.join("calls.txt");
    let refusal = |release: &str| {
        format!(
            "The running Rust daemon {release} has no accepted selection, and this checkout installs 0.23.0; the installer will not replace it. Remove the container (docker rm -f pseudolife-mcp-daemon; the bank volumes stay) and rerun. Nothing was started.\n"
        )
    };
    let cases: [(Option<Value>, Option<String>); 5] = [
        (
            Some(
                json!({"org.pseudolife.engine": "rust", "org.pseudolife.activation": "a",
                        "org.pseudolife.release": "0.24.0"}),
            ),
            Some(refusal("0.24.0")),
        ),
        (
            Some(json!({"org.pseudolife.engine": "rust", "org.pseudolife.activation": "a"})),
            Some(refusal("of unknown release")),
        ),
        // This checkout's own unfinished install is redone, not refused.
        (
            Some(
                json!({"org.pseudolife.engine": "rust", "org.pseudolife.activation": "a",
                        "org.pseudolife.release": "0.23.0"}),
            ),
            None,
        ),
        (Some(json!({"org.pseudolife.engine": "python"})), None),
        (None, None),
    ];
    for (found, expected) in cases {
        match &found {
            Some(value) => fs::write(&labels, value.to_string()).unwrap(),
            None => {
                let _ = fs::remove_file(&labels);
            }
        }
        let _ = fs::remove_file(&calls);
        let output = home
            .command(&["engine", "foreign", "--repo", repo.to_str().unwrap()])
            .env("PSEUDOLIFE_DOCKER", &docker)
            .env("PSEUDOLIFE_MCP_DATA_DIR", home.0.join("data"))
            .env("FAKE_LABELS", &labels)
            .env("FAKE_CALLS", &calls)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.stdout, b"", "{found:?}");
        match &expected {
            Some(text) => {
                assert_eq!(output.status.code(), Some(1), "{found:?}: {stderr}");
                assert_eq!(stderr, *text, "{found:?}");
            }
            None => {
                assert_eq!(output.status.code(), Some(0), "{found:?}: {stderr}");
                assert_eq!(stderr, "", "{found:?}");
            }
        }
        let logged = fs::read_to_string(&calls).unwrap();
        assert!(
            !logged.is_empty() && logged.lines().all(|line| line.starts_with("inspect")),
            "{found:?}: {logged}"
        );
        assert!(
            !home.0.join("data").exists(),
            "{found:?}: nothing is written"
        );
    }
    let output = home.run(&["engine", "foreign"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stderr, b"foreign needs --repo.\n");
}
