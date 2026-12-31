//! `uninstall` as a whole, in a process of its own on a home folder of its
//! own: what an install wrote goes, the user's files are as they were before
//! the install, and a run that ends after any single step leaves a computer
//! that works and that the next run finishes.
use super::*;
use crate::cli::installer::codex_hooks::definitions::launcher_definitions;
use std::collections::BTreeMap;

const ARGUMENTS: &str = "PSEUDOLIFE_UNIT_TEST_UNINSTALL";
const BLOCK: &str = include_str!("../../../../../examples/CLAUDE.memory.md");

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Files = BTreeMap<String, String>;

impl Home {
    /// A computer with settings of its user's own.
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pl-uninstall-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        let path = std::fs::canonicalize(path).unwrap();
        let home = Self(crate::cli::connect::paths::strip_verbatim(path));
        home.write(".claude.json", CLAUDE);
        home.write(".claude/settings.json", SETTINGS);
        home.write(".claude/CLAUDE.md", "# Mine\n\n- a rule\n");
        home.write(
            ".claude/plugins/installed_plugins.json",
            "{\"version\": 2, \"plugins\": {\"mine@mine\": []}}",
        );
        home.write(".codex/config.toml", CODEX);
        home.write(".codex/hooks.json", &hooks(&[]));
        home.write(".codex/AGENTS.md", "Be kind.\n");
        home.write(
            ".gemini/settings.json",
            "{\"mcpServers\": {}, \"theme\": \"x\"}",
        );
        home.write(
            ".config/systemd/user/mine.service",
            "[Service]\nExecStart=/bin/true\n",
        );
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn change(&self, name: &str, from: &str, to: &str) {
        let text = self.read(name);
        assert!(text.contains(from), "{name}: {text}");
        self.write(name, &text.replacen(from, to, 1));
    }

    fn layout(&self) -> Layout {
        runtime::layout_from(|name| match name {
            "HOME" | "USERPROFILE" => Some(self.0.clone()),
            "LOCALAPPDATA" => Some(self.path("AppData/Local")),
            _ => None,
        })
        .unwrap()
    }

    /// What an install for every app adds.
    fn install(&self) {
        let layout = self.layout();
        let binary = self.path("downloaded");
        let head: &[u8] = if cfg!(windows) {
            b"MZ"
        } else if cfg!(target_os = "macos") {
            b"\xcf\xfa\xed\xfe"
        } else {
            b"\x7fELF"
        };
        for version in ["0.1.0", "0.2.0"] {
            std::fs::write(&binary, [head, version.as_bytes()].concat()).unwrap();
            runtime::install_binary(&layout, version, version, None, &binary).unwrap();
        }
        std::fs::remove_file(binary).unwrap();
        runtime::registrations::expose_launcher(&layout);
        let program = serde_json::json!(layout.launcher).to_string();
        let entry = format!(
            "{{\"type\": \"stdio\", \"command\": {program}, \"args\": [], \"env\": {{\"PSEUDOLIFE_MCP_DAEMON_URL\": \"http://bank.example.com:8787/mcp\"}}}}"
        );
        self.change(
            ".claude.json",
            "\"other\": {\"command\": \"o\"}",
            &format!("\"other\": {{\"command\": \"o\"}},\n    \"pseudolife-memory\": {entry}"),
        );
        self.change(
            ".claude.json",
            "\"mcpServers\": {}",
            &format!("\"mcpServers\": {{\"pseudolife-memory\": {entry}}}"),
        );
        self.change(
            ".claude/settings.json",
            "\"env\": {",
            "\"env\": {\n    \"PSEUDOLIFE_MCP_DAEMON_URL\": \"http://bank.example.com:8787/mcp\",",
        );
        self.change(
            ".claude/settings.json",
            "\"enabledPlugins\": {",
            "\"enabledPlugins\": {\"pseudolife-memory@pseudolife-mcp\": true, ",
        );
        self.change(
            ".claude/plugins/installed_plugins.json",
            "\"plugins\": {",
            "\"plugins\": {\"pseudolife-memory@pseudolife-mcp\": [], ",
        );
        self.write(
            ".claude/plugins/cache/pseudolife-mcp/pseudolife-memory/x",
            "x",
        );
        self.change(
            ".gemini/settings.json",
            "\"mcpServers\": {}",
            &format!("\"mcpServers\": {{\"pseudolife-memory\": {entry}}}"),
        );
        let block = BLOCK.replace("\r\n", "\n");
        self.write(
            ".claude/CLAUDE.md",
            &format!("{}{block}", self.read(".claude/CLAUDE.md")),
        );
        self.write(
            ".codex/AGENTS.md",
            &format!("{}\n\n{block}", self.read(".codex/AGENTS.md")),
        );
        let codex = self.path(".codex");
        let definitions = launcher_definitions(&codex);
        let start = definitions.values().next().unwrap().clone();
        self.write(".codex/hooks.json", &hooks(&[start]));
        let hook = format!("{}:session_start:1:0", codex.join("hooks.json").display());
        let hook = serde_json::json!(hook);
        self.write(
            ".codex/config.toml",
            &format!(
                "{CODEX}\n[mcp_servers.pseudolife-memory]\ncommand = {program}\nrequired = true\nstartup_timeout_sec = 240.0\n\n[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_MCP_DAEMON_URL = \"http://bank.example.com:8787/mcp\"\n\n[hooks.state.{hook}]\ntrusted_hash = \"sha256:a\"\n"
            ),
        );
        self.write(".codex/pseudolife/token", "secret");
        self.write(".codex/pseudolife/hooks/run.sh", "#!/bin/sh\n");
        self.write(".pseudolife-mcp/claude-code.token", "secret");
        self.write(".pseudolife-mcp/digests/a", "");
        self.write(".pseudolife-mcp/extractor-shims.env", "A=1\n");
        if cfg!(target_os = "linux") {
            let us = layout.launcher.display();
            let units = ".config/systemd/user";
            self.write(
                &format!("{units}/my-extractor.service"),
                &format!("[Service]\nExecStart=\"{us}\" \"extractor-shim\" \"claude\" \"--env-file\" \"/e\"\n"),
            );
            self.write(
                &format!("{units}/pseudolife-client-update.service"),
                &format!("[Service]\nExecStart=\"{us}\" \"update\" \"--unattended\" \"--daemon-url\" \"http://bank.example.com:8787\"\n"),
            );
            self.write(
                &format!("{units}/pseudolife-client-update.timer"),
                "[Timer]\nOnCalendar=*-*-* 04:30:00\n",
            );
            #[cfg(unix)]
            {
                let wants = self.path(&format!("{units}/default.target.wants"));
                std::fs::create_dir_all(&wants).unwrap();
                std::os::unix::fs::symlink(
                    self.path(&format!("{units}/my-extractor.service")),
                    wants.join("my-extractor.service"),
                )
                .unwrap();
            }
        }
    }

    /// Every file and link, by its name below the home folder.
    fn files(&self) -> Files {
        fn walk(top: &Path, folder: &Path, found: &mut Files) {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                let kind = entry.file_type().unwrap();
                if kind.is_dir() {
                    walk(top, &path, found);
                } else {
                    let name = path.strip_prefix(top).unwrap().to_string_lossy();
                    let data = if kind.is_symlink() {
                        "a link".to_owned()
                    } else {
                        String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default())
                            .into_owned()
                    };
                    found.insert(name.replace('\\', "/"), data);
                }
            }
        }
        let mut found = Files::new();
        walk(&self.0, &self.0, &mut found);
        // The stand-in for `systemctl` and its record, and what PowerShell
        // itself keeps in the folder for programs' data.
        found.retain(|name, _| {
            !name.starts_with("stand-in/") && !name.starts_with("AppData/Local/Microsoft/")
        });
        found
    }

    /// `uninstall` in a process of its own, which ends at step `stop`.
    fn run_until(&self, stop: Option<u32>, arguments: &[&str]) -> (i32, String) {
        let tools = self.path("stand-in");
        std::fs::create_dir_all(tools.join("systemd/private")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let program = tools.join("systemctl");
            let log = tools.join("log");
            let script = format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display());
            // A test can have written one that does more.
            if !program.exists() {
                std::fs::write(&program, script).unwrap();
            }
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::iter::once(tools.clone()).chain(std::env::split_paths(&path));
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "cli::uninstall::whole_tests::an_uninstall_that_these_tests_run",
            ])
            .env(ARGUMENTS, format!("\n{}", arguments.join("\n")))
            .env("PATH", std::env::join_paths(path).unwrap())
            // Only a test that writes the stand-in has Docker.
            .env("PSEUDOLIFE_DOCKER", tools.join("docker"))
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("APPDATA", self.path("AppData/Roaming"))
            .env("LOCALAPPDATA", self.path("AppData/Local"))
            .env("XDG_CONFIG_HOME", self.path(".config"))
            .env("XDG_DATA_HOME", self.path(".local/share"))
            .env("XDG_CACHE_HOME", self.path(".cache"))
            .env("XDG_RUNTIME_DIR", &tools)
            .env("CODEX_HOME", self.path(".codex"))
            .current_dir(&self.0)
            .stdin(std::process::Stdio::null());
        for name in [
            "CLAUDE_CONFIG_DIR",
            "PSEUDOLIFE_MCP_DATA_DIR",
            "PSEUDOLIFE_SHIM_RUNTIMES",
            "PSEUDOLIFE_SHIM_LAUNCHER",
            "PSEUDOLIFE_SHIM_USER_BIN",
            "PSEUDOLIFE_MCP_DAEMON_URL",
            crate::fault::STOP_AT,
        ] {
            child.env_remove(name);
        }
        if let Some(stop) = stop {
            child.env(crate::fault::STOP_AT, stop.to_string());
        }
        let output = child.output().unwrap();
        let text = [output.stdout, output.stderr].concat();
        let text = String::from_utf8_lossy(&text).replace("\r\n", "\n");
        (output.status.code().unwrap(), text)
    }

    fn run(&self, arguments: &[&str]) -> (i32, String) {
        self.run_until(None, arguments)
    }
}

const CLAUDE: &str = "{\n  \"numStartups\": 3,\n  \"mcpServers\": {\n    \"other\": {\"command\": \"o\"}\n  },\n  \"projects\": {\"/w\": {\"mcpServers\": {}, \"seen\":  true}}\n}\n";
const SETTINGS: &str = "{\n  \"env\": {\n    \"A\": \"1\"\n  },\n  \"enabledPlugins\": {\"mine@me\": true},\n  \"model\":   \"opus\"\n}\n";
const CODEX: &str = "# mine\nmodel = \"x\"\n\n[mcp_servers.other]\ncommand = \"o\"\n";

/// A `hooks.json` with a hook of the user's before `ours`.
fn hooks(ours: &[serde_json::Value]) -> String {
    let ours: String = ours
        .iter()
        .map(|hook| {
            let mut hook = hook.clone();
            hook["type"] = "command".into();
            format!(", {{\"hooks\": [{hook}]}}")
        })
        .collect();
    format!(
        "{{\"hooks\": {{\"SessionStart\": [{{\"hooks\": [{{\"type\": \"command\", \"command\": \"mine\"}}]}}{ours}]}}}}"
    )
}

/// The child of `run_until`; run with the other tests it does nothing.
#[test]
fn an_uninstall_that_these_tests_run() {
    let Ok(arguments) = std::env::var(ARGUMENTS) else {
        return;
    };
    let arguments = arguments
        .split('\n')
        .filter(|word| !word.is_empty())
        .map(OsString::from)
        .collect();
    std::process::exit(run(arguments).into());
}

#[test]
fn an_uninstall_leaves_the_users_files_as_they_were() {
    let home = Home::new();
    let before = home.files();
    home.install();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.files(), before, "{text}");
    for gone in [".pseudolife-mcp", ".codex/pseudolife"] {
        assert!(!home.path(gone).exists(), "{gone}");
    }
    assert!(!home.layout().root.exists() && !home.layout().launcher.exists());
    if cfg!(target_os = "linux") {
        let log = home.read("stand-in/log");
        assert!(log.contains("disable --now my-extractor.service"), "{log}");
        assert!(
            log.contains("disable --now pseudolife-client-update.timer"),
            "{log}"
        );
    }
    // The second run says one line and changes nothing.
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("Pseudolife is not installed here; nothing was changed.\n"),
        "{text}"
    );
    assert_eq!(home.files(), before);
}

/// Codex opens no session while a server it requires cannot start, and ours
/// cannot start without its login.
#[cfg(unix)]
#[test]
fn a_step_that_fails_leaves_everything_that_the_app_still_needs() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let before = home.files();
    home.install();
    let codex = home.path(".codex");
    let writable = |mode| {
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    writable(0o500);
    if std::fs::write(codex.join("probe"), "").is_ok() {
        // An administrator writes everywhere.
        return;
    }
    let (code, text) = home.run(&["--yes"]);
    writable(0o700);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("stopped at Codex, its settings in ~/.codex/config.toml"),
        "{text}"
    );
    assert!(home.read(".codex/config.toml").contains("required = true"));
    assert!(home.path(".pseudolife-mcp/claude-code.token").exists());
    assert!(home.layout().launcher.exists());
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.files(), before, "{text}");
}

/// Setup makes `hooks.json` where Codex has none.
#[test]
fn a_hooks_file_with_nothing_but_our_hooks_goes() {
    let home = Home::new();
    std::fs::remove_file(home.path(".codex/hooks.json")).unwrap();
    let before = home.files();
    home.install();
    let ours = home.read(".codex/hooks.json");
    let ours = ours.replace(
        "{\"hooks\": [{\"type\": \"command\", \"command\": \"mine\"}]}, ",
        "",
    );
    assert!(!ours.contains("mine"), "{ours}");
    home.write(".codex/hooks.json", &ours);
    let config = home.read(".codex/config.toml");
    home.write(
        ".codex/config.toml",
        &config.replace("session_start:1:0", "session_start:0:0"),
    );
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.files(), before, "{text}");
}

/// One row of the kill table; false when the run has no step `stop`.
fn stopped_at(stop: u32, before: &Files) -> bool {
    let home = Home::new();
    home.install();
    let (code, text) = home.run_until(Some(stop), &["--yes"]);
    if code == 0 {
        return false;
    }
    assert_eq!(code, crate::fault::STOPPED, "stop {stop}: {text}");
    // While an app starts the program, the program is there.
    let layout = home.layout();
    let starts = layout.launcher.exists();
    for file in [
        ".codex/config.toml",
        ".claude.json",
        ".gemini/settings.json",
    ] {
        if home.read(file).contains("pseudolife-memory") {
            assert!(starts, "stop {stop}: {file}");
        }
    }
    if starts {
        assert!(runtime::current_runtime(&layout).is_some(), "stop {stop}");
    } else {
        // The user has no command any more to finish it with. What is left
        // is of no use: the program's folder, the way to it, and locks.
        let base = layout.root.parent().unwrap();
        let base = base.strip_prefix(&home.0).unwrap().to_string_lossy();
        let base = format!("{}/", base.replace('\\', "/"));
        for name in home
            .files()
            .keys()
            .filter(|name| !before.contains_key(*name))
        {
            assert!(
                name.starts_with(&base)
                    || name == ".local/bin/pseudolife-mcp"
                    || name.starts_with(".pseudolife-mcp/update.lock"),
                "stop {stop}: {name}"
            );
        }
    }
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "stop {stop}: {text}");
    let mut left = home.files();
    // Between the exchange of a file and the removal of its earlier copy,
    // that copy is left; the next run names it.
    left.retain(|name, _| {
        let copy = name.contains(".client-native-") || name.contains(".bak-pseudolife-");
        assert!(
            !copy || text.contains("earlier copies"),
            "stop {stop}: {text}"
        );
        !copy
    });
    assert_eq!(&left, before, "stop {stop}: {text}");
    true
}

#[test]
fn a_run_that_stops_after_any_step_works_and_is_finished_by_the_next() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let before = Home::new().files();
    let next = AtomicU32::new(1);
    let steps = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while stopped_at(next.fetch_add(1, Ordering::SeqCst), &before) {
                    steps.fetch_add(1, Ordering::SeqCst);
                }
            });
        }
    });
    let steps = steps.into_inner();
    assert!(steps > 20, "only {steps} steps");
}

#[test]
fn looking_and_asking_nobody_change_nothing() {
    let home = Home::new();
    home.install();
    let before = home.files();
    let (code, plan) = home.run(&["--dry-run"]);
    assert_eq!(code, 0, "{plan}");
    for named in [
        "Will be removed",
        "config.toml",
        ".claude.json",
        "Nothing was changed",
    ] {
        assert!(plan.contains(named), "{named}: {plan}");
    }
    let (code, text) = home.run(&[]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("uninstall --yes\n"), "{text}");
    let (_, text) = home.run(&["--clients-only"]);
    assert!(text.contains("uninstall --yes --clients-only\n"), "{text}");
    assert_eq!(home.files(), before);
}

/// `lines` run in the stand-in for the program `name`, as its `call`th call.
#[cfg(unix)]
fn stand_in(home: &Home, name: &str, call: u32, lines: &str) {
    use std::os::unix::fs::PermissionsExt;
    let calls = home.path("stand-in").join(format!("{name}-calls"));
    home.write(
        &format!("stand-in/{name}"),
        &format!(
            "#!/bin/sh\necho x >> '{0}'\nif [ $(wc -l < '{0}') -eq {call} ]; then\n{lines}\nfi\n",
            calls.display()
        ),
    );
    let program = home.path("stand-in").join(name);
    std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A question can wait for an hour, and another window finishes a setup
/// meanwhile: what was not on the list is not removed, and neither is what a
/// new entry needs.
#[cfg(unix)]
#[test]
fn what_changed_after_the_list_was_shown_changes_nothing() {
    let home = Home::new();
    home.install();
    home.write("late.toml", &home.read(".codex/config.toml"));
    home.write(".codex/config.toml", CODEX);
    // Docker is asked once for each look, before the apps are read.
    let set_up = format!(
        "cp '{}' '{}'",
        home.path("late.toml").display(),
        home.path(".codex/config.toml").display()
    );
    stand_in(&home, "docker", 2, &set_up);
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("changed since that list was made"), "{text}");
    assert!(home.read(".codex/config.toml").contains("required = true"));
    assert!(home.layout().launcher.exists());
    assert!(home.path(".pseudolife-mcp/claude-code.token").exists());
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.read(".codex/config.toml"), CODEX);

    // One more entry of ours in a file that is on the list.
    let home = Home::new();
    home.install();
    let both = home.read(".claude.json");
    let later = both.replace("\"/w\": {", "\"/v\": {\"mcpServers\": {}}, \"/w\": {");
    let ours = serde_json::from_str::<serde_json::Value>(&both).unwrap();
    let ours = ours["mcpServers"]["pseudolife-memory"].to_string();
    let later = later.replacen(
        "\"mcpServers\": {}",
        &format!("\"mcpServers\": {{\"pseudolife-memory\": {ours}}}"),
        1,
    );
    home.write("late.json", &later);
    let set_up = format!(
        "cp '{}' '{}'",
        home.path("late.json").display(),
        home.path(".claude.json").display()
    );
    stand_in(&home, "docker", 2, &set_up);
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("its 2 entries in ~/.claude.json"), "{text}");
    assert_eq!(home.read(".claude.json"), later);
}

/// Codex's own `mcp add` waits for no lock of ours.
#[cfg(target_os = "linux")]
#[test]
fn a_codex_that_needs_the_program_again_keeps_it() {
    let home = Home::new();
    home.install();
    let program = serde_json::json!(home.layout().launcher);
    home.write(
        "late.toml",
        &format!("[mcp_servers.pseudolife-memory]\ncommand = {program}\nrequired = true\n"),
    );
    let other = home.path(".codex-work");
    let set_up = format!(
        "mkdir -p '{0}' && cp '{1}' '{0}/config.toml'",
        other.display(),
        home.path("late.toml").display()
    );
    stand_in(&home, "systemctl", 1, &set_up);
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("the program could not be removed: ")
            && text.contains(".codex-work requires"),
        "{text}"
    );
    let layout = home.layout();
    assert!(layout.launcher.exists() && runtime::current_runtime(&layout).is_some());
    std::fs::remove_dir_all(other).unwrap();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(!layout.launcher.exists());
}

/// Backups and copies of a bank can be in the folder that an open session
/// still writes to, so nobody is told to delete it.
#[cfg(target_os = "linux")]
#[test]
fn an_open_session_is_named_without_a_folder_to_delete() {
    let home = Home::new();
    home.install();
    home.write(".pseudolife-mcp/backups/b.sql", "a bank");
    let session = home.layout().root.join("session");
    std::fs::copy("/bin/sleep", &session).unwrap();
    let mut open = std::process::Command::new(&session)
        .arg("60")
        .spawn()
        .unwrap();
    let (code, text) = home.run(&["--yes"]);
    open.kill().unwrap();
    open.wait().unwrap();
    assert_eq!(code, 0, "{text}");
    let (_, after) = text.split_once("Pseudolife is removed").unwrap();
    assert!(
        after.contains("1 program(s) of Pseudolife still run"),
        "{text}"
    );
    assert!(
        !after.contains("delete") && !after.contains(".pseudolife-mcp"),
        "{text}"
    );
}

/// Windows replaces a file with two renames; what a run that was stopped
/// between them left is not called a copy to delete, whatever file it was.
#[test]
fn a_change_that_was_stopped_half_way_stops_it_first() {
    let home = Home::new();
    home.install();
    let rules = home.read(".claude/CLAUDE.md");
    home.write(".claude/.client-native-backup-1/previous", &rules);
    // A finished run's copy stops nothing.
    let (code, text) = home.run(&["--dry-run"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("earlier copies"), "{text}");
    std::fs::remove_file(home.path(".claude/CLAUDE.md")).unwrap();
    let folder = home.path(".claude");
    let copy = folder.join(".client-native-backup-1");
    for waits in [
        folder.join(".client-native-pending-1"),
        copy.join("pending"),
    ] {
        std::fs::write(&waits, "# Mine\n").unwrap();
        let before = home.files();
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 2, "{text}");
        let named = format!(
            "in {} was stopped half-way. {} is that file as it was before.",
            folder.display(),
            copy.join("previous").display()
        );
        assert!(text.contains(&named), "{named}: {text}");
        let named = format!("Then delete {} and run", waits.display());
        assert!(text.contains(&named), "{named}: {text}");
        assert_eq!(home.files(), before);
        std::fs::remove_file(waits).unwrap();
    }
    // As the message says.
    std::fs::rename(copy.join("previous"), home.path(".claude/CLAUDE.md")).unwrap();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.read(".claude/CLAUDE.md"), "# Mine\n\n- a rule\n");
}

/// Setup keeps the newest three copies of a settings file. The one that this
/// command makes for a moment takes none of them away.
#[test]
fn every_earlier_copy_of_the_settings_stays() {
    let home = Home::new();
    home.install();
    let settings = home.path(".claude/settings.json");
    let now = home.read(".claude/settings.json");
    let copies: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|was| {
            home.write(".claude/settings.json", was);
            let copy =
                runtime::registrations::write_config(&settings, was.as_bytes(), now.as_bytes());
            (copy.unwrap(), was)
        })
        .collect();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.read(".claude/settings.json"), SETTINGS);
    for (copy, was) in &copies {
        assert_eq!(std::fs::read_to_string(copy).unwrap(), *was, "{text}");
    }
    assert!(text.contains(".claude (3)"), "{text}");
}

/// Who keeps their settings elsewhere, behind a link, has the copies there.
#[cfg(unix)]
#[test]
fn copies_beside_a_linked_file_are_named() {
    let home = Home::new();
    home.install();
    home.write("dotfiles/claude.json", &home.read(".claude/settings.json"));
    home.write("dotfiles/settings.bak-pseudolife-1", "old");
    let settings = home.path(".claude/settings.json");
    std::fs::remove_file(&settings).unwrap();
    std::os::unix::fs::symlink(home.path("dotfiles/claude.json"), &settings).unwrap();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("~/dotfiles (1)"), "{text}");
    assert_eq!(home.read("dotfiles/claude.json"), SETTINGS);
    assert!(settings.is_symlink());
}

/// A service or timer with something of the user's on it stays as a whole.
#[cfg(target_os = "linux")]
#[test]
fn a_job_that_the_user_built_on_stays_whole_and_is_named() {
    use std::os::unix::fs::symlink;
    let units = ".config/systemd/user";
    let timer = format!("{units}/pseudolife-client-update.timer");
    let wants = format!("{units}/timers.target.wants/pseudolife-client-update.timer");
    let own = |home: &Home, name: &str| -> Files {
        home.files()
            .into_iter()
            .filter(|(file, _)| file.starts_with(units) && file.contains(name))
            .collect()
    };
    for (named, name, text) in [
        (
            "pseudolife-client-update.timer starts another service",
            timer.clone(),
            "[Timer]\nOnCalendar=daily\nUnit=mine.service\n",
        ),
        (
            "pseudolife-client-update.timer.d/mine.conf is an addition of yours",
            format!("{timer}.d/mine.conf"),
            "[Timer]\nUnit=mine.service\n",
        ),
    ] {
        let home = Home::new();
        home.install();
        std::fs::create_dir_all(home.path(&wants).parent().unwrap()).unwrap();
        symlink(home.path(&timer), home.path(&wants)).unwrap();
        home.write(&name, text);
        let before = own(&home, "pseudolife-client-update");
        let (code, said) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{said}");
        assert!(said.contains(named), "{named}: {said}");
        assert!(
            said.contains(
                "disable --now pseudolife-client-update.timer pseudolife-client-update.service"
            ),
            "{said}"
        );
        assert_eq!(own(&home, "pseudolife-client-update"), before, "{said}");
        assert!(home.path(&wants).is_symlink());
        let log = home.read("stand-in/log");
        assert!(!log.contains("pseudolife-client-update"), "{log}");
        assert!(own(&home, "my-extractor").is_empty(), "{said}");
    }
    // A link of the user's that leads nowhere has nothing to do with us.
    let home = Home::new();
    for (to, link) in [
        ("/mnt/away/notes.service", "notes.service"),
        (
            "/mnt/away/notes.service",
            "default.target.wants/notes.service",
        ),
    ] {
        let link = home.path(units).join(link);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(to, link).unwrap();
    }
    home.write(
        &format!("{units}/notes.timer"),
        "[Timer]\nOnCalendar=daily\n",
    );
    let before = home.files();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("is not installed here"), "{text}");
    assert_eq!(home.files(), before);
    home.install();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.files(), before, "{text}");
}

#[test]
fn what_the_user_changed_stays_and_is_named() {
    let home = Home::new();
    home.install();
    home.change(
        ".claude.json",
        "\"args\": [], ",
        "\"args\": [], \"timeout\": 9, ",
    );
    home.change(
        ".codex/config.toml",
        "required = true\n",
        "required = true\ncwd = \"/w\"\n",
    );
    home.change(".claude/CLAUDE.md", "memory", "Memory!");
    home.write(".pseudolife-mcp/backups/b.sql", "a bank");
    home.write(".pseudolife-mcp/notes.txt", "mine");
    // A project's own entry that Codex can do without.
    let program = serde_json::json!(home.layout().launcher);
    home.write(
        "work/.codex/config.toml",
        &format!("[mcp_servers.pseudolife-memory]\ncommand = {program}\n"),
    );
    let folder = serde_json::json!(home.path("work"));
    let config = home.read(".codex/config.toml");
    home.write(
        ".codex/config.toml",
        &format!("{config}\n[projects.{folder}]\ntrust_level = \"trusted\"\n"),
    );
    let before = home.files();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    let after = home.files();
    for name in [
        ".claude/CLAUDE.md",
        ".pseudolife-mcp/backups/b.sql",
        ".pseudolife-mcp/notes.txt",
        "work/.codex/config.toml",
    ] {
        assert_eq!(after[name], before[name], "{name}");
    }
    for named in [
        "\"timeout\"",
        "\"cwd\"",
        "CLAUDE.md",
        "backups",
        "notes.txt",
        "line(s) 1-2 (Codex says",
    ] {
        assert!(text.contains(named), "{named}: {text}");
    }
    assert!(home.read(".claude.json").contains("\"timeout\": 9"));
    // Codex would not start with it any more, so this one setting goes.
    let codex = home.read(".codex/config.toml");
    assert!(
        codex.contains("cwd = \"/w\"") && !codex.contains("required"),
        "{codex}"
    );
}

#[test]
fn a_project_that_codex_could_not_open_any_more_stops_it_first() {
    let home = Home::new();
    home.install();
    let mut trusted = String::new();
    for project in ["one", "two"] {
        home.write(
            &format!("{project}/.codex/config.toml"),
            "model = \"y\"\n\n[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_AGENT_LABEL = \"p\"\n",
        );
        let folder = serde_json::json!(home.path(project));
        trusted.push_str(&format!(
            "\n[projects.{folder}]\ntrust_level = \"trusted\"\n"
        ));
    }
    let config = home.read(".codex/config.toml");
    home.write(".codex/config.toml", &format!("{config}{trusted}"));
    let before = home.files();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    for project in ["one", "two"] {
        let file = home.path(project).join(".codex").join("config.toml");
        assert!(text.contains(&file.display().to_string()), "{text}");
    }
    assert!(text.contains("line(s) 3-4"), "{text}");
    assert_eq!(home.files(), before);
}

#[test]
fn a_computer_with_a_bank_of_its_own_is_refused_or_keeps_it() {
    let home = Home::new();
    home.install();
    let record = ".pseudolife-mcp/update-engine/docker-compose.release-accepted.json";
    home.write(record, "{}");
    let before = home.files();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("--clients-only") && text.contains("install-and-move.md"),
        "{text}"
    );
    assert_eq!(home.files(), before);
    // What stays in Docker is named, whatever Docker says.
    #[cfg(unix)]
    for (docker, refused, stays) in [
        (
            "printf 'pseudolife-mcp-daemon\\t\\t\\nmine\\t\\t\\n'",
            "runs a memory bank of its own",
            "the container(s) pseudolife-mcp-daemon, their",
        ),
        (
            "echo 'cannot connect'; exit 1",
            "of its own, and Docker does not answer (cannot connect). Start Docker",
            "(Docker does not answer: cannot connect)",
        ),
    ] {
        use std::os::unix::fs::PermissionsExt;
        home.write("stand-in/docker", &format!("#!/bin/sh\n{docker}\n"));
        let program = home.path("stand-in/docker");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 2, "{text}");
        assert!(text.contains(refused), "{text}");
        let runs = docker.starts_with("printf");
        assert_eq!(text.contains("pseudolife-mcp expose off"), runs, "{text}");
        let (code, text) = home.run(&["--dry-run", "--clients-only"]);
        assert_eq!(code, 0, "{text}");
        assert!(text.contains(stays), "{text}");
        // The backup and the forward need the program that goes.
        let backup = "pseudolife-mcp backup --keep-days 36500";
        assert_eq!(text.contains(backup), runs, "{text}");
        assert_eq!(text.contains("pseudolife-mcp backup"), runs, "{text}");
        assert_eq!(text.contains("pseudolife-mcp expose off"), runs, "{text}");
        assert_eq!(home.files(), before);
    }
    // An app's address alone proves nothing: it can be an SSH tunnel's.
    #[cfg(unix)]
    {
        let elsewhere = Home::new();
        elsewhere.install();
        elsewhere.change(".claude.json", "bank.example.com", "127.0.0.1");
        let docker = home.path("stand-in/docker");
        std::fs::create_dir_all(elsewhere.path("stand-in")).unwrap();
        std::fs::copy(docker, elsewhere.path("stand-in/docker")).unwrap();
        let (code, text) = elsewhere.run(&["--yes"]);
        assert_eq!(code, 2, "{text}");
        assert!(
            text.contains("cannot tell whether the bank runs here") && text.contains("SSH tunnel"),
            "{text}"
        );
    }
    let (code, text) = home.run(&["--yes", "--clients-only"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.read(record), "{}");
    assert!(!home.layout().launcher.exists());
}

/// What a project adds counts over what is left of the user's entry, and who
/// trusts the home folder has their own settings there.
#[test]
fn a_projects_settings_count_as_codex_will_see_them() {
    let home = Home::new();
    home.install();
    let trust = |name: &str| {
        // As Codex writes a folder, without a separator at its end.
        let folder: PathBuf = home.path(name).components().collect();
        let folder = serde_json::json!(folder);
        let config = home.read(".codex/config.toml");
        home.write(
            ".codex/config.toml",
            &format!("{config}\n[projects.{folder}]\ntrust_level = \"trusted\"\n"),
        );
    };
    trust("");
    let (code, text) = home.run(&["--dry-run"]);
    assert_eq!(code, 0, "{text}");
    // The user's changed entry stays, and with it this line would keep
    // Codex from starting.
    home.change(
        ".codex/config.toml",
        "required = true\n",
        "required = true\ncwd = \"/w\"\n",
    );
    let project = "work/.codex/config.toml";
    home.write(
        project,
        "[mcp_servers.pseudolife-memory]\nrequired = true\n",
    );
    trust("work");
    let before = home.files();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("requires Pseudolife's program. Delete line(s) 1-2"),
        "{text}"
    );
    assert_eq!(home.files(), before);
    // Without it, what the project adds changes nothing.
    home.write(
        project,
        "[mcp_servers.pseudolife-memory]\nstartup_timeout_sec = 9\n",
    );
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
}

/// One run changes one profile of an app; the others are named, and one that
/// Codex could not open any more stops it. Also without a default Codex home,
/// and as long as any part of ours is in the other one.
#[test]
fn another_profile_that_uses_us_is_named() {
    let home = Home::new();
    home.install();
    let program = serde_json::json!(home.layout().launcher);
    home.write(
        ".claude-work/.claude.json",
        &format!("{{\"mcpServers\": {{\"pseudolife-memory\": {{\"command\": {program}}}}}}}"),
    );
    home.write(
        ".claude-hooks/settings.json",
        "{\"env\": {\"PSEUDOLIFE_MCP_TOKEN_FILE\": \"x\"}}",
    );
    home.write(".claude-other/.claude.json", "{\"mcpServers\": {}}");
    let entry = format!("[mcp_servers.pseudolife-memory]\ncommand = {program}\n");
    home.write(
        ".codex-work/config.toml",
        &format!("{entry}required = true\n"),
    );
    std::fs::rename(home.path(".codex"), home.path("elsewhere")).unwrap();
    let before = home.files();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains(".codex-work requires Pseudolife's program") && text.contains(GUIDE),
        "{text}"
    );
    assert_eq!(home.files(), before);
    std::fs::rename(home.path("elsewhere"), home.path(".codex")).unwrap();
    // What `codex mcp remove` alone leaves.
    home.write(".codex-work/config.toml", "");
    home.write(".codex-work/pseudolife/token", "secret");
    home.write(".codex-other/config.toml", "model = \"mine\"\n");
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    for named in [".codex-work", ".claude-work", ".claude-hooks"] {
        let named = format!("{named}, which uses Pseudolife, too");
        assert!(text.contains(&named), "{named}: {text}");
    }
    for other in [".claude-other", ".codex-other"] {
        assert!(!text.contains(other), "{other}: {text}");
    }
    assert_eq!(home.read(".codex-work/pseudolife/token"), "secret");
}

/// An app that saves its file while it goes loses nothing.
#[test]
fn a_file_that_changed_meanwhile_keeps_what_it_holds() {
    let home = Home::new();
    home.write("a", "what the app saved");
    let file = home.path("a");
    assert!(apps::remove_unchanged(&file, b"what we read").is_err());
    assert_eq!(home.read("a"), "what the app saved");
    apps::remove_unchanged(&file, b"what the app saved").unwrap();
    assert!(!file.exists());
    assert!(!home.files().keys().any(|name| name.starts_with("a.")));
}

/// Until the launcher is gone, the same command is the way on. After that
/// there is none, so the run does the rest and names what it could not do.
#[cfg(unix)]
#[test]
fn a_program_that_cannot_be_removed_leaves_a_command_or_says_what_to_delete() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    home.install();
    let layout = home.layout();
    let writable = |folder: &Path, mode| {
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let bin = layout.launcher.parent().unwrap();
    writable(bin, 0o500);
    if std::fs::write(bin.join("probe"), "").is_ok() {
        // An administrator writes everywhere.
        return;
    }
    let (code, text) = home.run(&["--yes"]);
    writable(bin, 0o700);
    assert_eq!(code, 1, "{text}");
    assert!(text.contains("the program still works"), "{text}");
    let current = runtime::current_runtime(&layout).expect("a version to start");
    let link = home.path(".local/bin/pseudolife-mcp");
    assert!(layout.launcher.exists() && link.exists());

    writable(&current.path, 0o500);
    let (code, text) = home.run(&["--yes"]);
    writable(&current.path, 0o700);
    assert_eq!(code, 1, "{text}");
    let folder = format!("what is left of it yourself: {}\n", layout.root.display());
    assert!(
        text.contains("Pseudolife no longer runs on this computer") && text.contains(&folder),
        "{text}"
    );
    assert!(!layout.launcher.exists() && link.symlink_metadata().is_err());

    // The link cannot go: it is named, and nothing else is.
    let home = Home::new();
    home.install();
    let link = home.path(".local/bin/pseudolife-mcp");
    let commands = link.parent().unwrap();
    writable(commands, 0o500);
    let (code, text) = home.run(&["--yes"]);
    writable(commands, 0o700);
    assert_eq!(code, 1, "{text}");
    let named = format!("what is left of it yourself: {}\n", link.display());
    assert!(text.contains(&named), "{text}");
    assert!(!home.layout().launcher.exists() && !home.layout().root.exists());
}
