//! `uninstall` as a whole, in a process of its own on a home folder of its
//! own: what an install wrote goes, the user's files are as they were before
//! the install, and a run that ends after any single step leaves a computer
//! that works and that the next run finishes.
use super::*;
use crate::cli::installer::codex_hooks::definitions::launcher_definitions;
use std::collections::BTreeMap;

const ARGUMENTS: &str = "PSEUDOLIFE_UNIT_TEST_UNINSTALL";
/// Set to anything: see [`windows_is_not_asked`].
const WINDOWS: &str = "PSEUDOLIFE_UNIT_TEST_WINDOWS";
const BLOCK: &str = include_str!("../../../../../examples/CLAUDE.memory.md");

/// Held while a stand-in is written and while a process starts: Linux does not
/// run a script that a process just starting still has open for writing.
static STARTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn starts() -> std::sync::MutexGuard<'static, ()> {
    STARTS.lock().unwrap_or_else(|failed| failed.into_inner())
}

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
        self.install_at(&self.layout());
    }

    /// The same with the program at a place of the user's choice.
    fn install_at(&self, layout: &Layout) {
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
            runtime::install_binary(layout, version, version, None, &binary).unwrap();
        }
        std::fs::remove_file(binary).unwrap();
        runtime::registrations::expose_launcher(layout);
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
            self.write(
                &format!("{units}/pseudolife-backup.service"),
                &format!("[Service]\nType=oneshot\nExecStart=\"{us}\" \"backup\" \"--due\"\n"),
            );
            self.write(
                &format!("{units}/pseudolife-backup.timer"),
                "[Timer]\nOnCalendar=hourly\n",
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
        self.run_with(None, stop, arguments)
    }

    /// The same with `PSEUDOLIFE_MCP_DATA_DIR` set to `data`.
    fn run_with(
        &self,
        data: Option<&Path>,
        stop: Option<u32>,
        arguments: &[&str],
    ) -> (i32, String) {
        let data = data.map(|data| ("PSEUDOLIFE_MCP_DATA_DIR", data));
        self.run_in(data.as_slice(), stop, arguments)
    }

    /// The same with `variables` set.
    fn run_in(
        &self,
        variables: &[(&str, &Path)],
        stop: Option<u32>,
        arguments: &[&str],
    ) -> (i32, String) {
        let tools = self.path("stand-in");
        let one_at_a_time = starts();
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
            // Always, so that no test reaches a real one.
            let program = tools.join("tailscale");
            std::fs::write(&program, TAILSCALE).unwrap();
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
            .env(WINDOWS, "not asked")
            .current_dir(&self.0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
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
        child.envs(variables.iter().copied());
        if let Some(stop) = stop {
            child.env(crate::fault::STOP_AT, stop.to_string());
        }
        let child = child.spawn().unwrap();
        drop(one_at_a_time);
        let output = child.wait_with_output().unwrap();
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

/// Whether the child of `run_until` takes it as read that Windows has no
/// scheduled task and no entry in `PATH` of ours. Each question starts a
/// PowerShell, and a test that runs the whole command some fifty times was
/// not done after the two minutes that CI gives it.
pub(super) fn windows_is_not_asked() -> bool {
    std::env::var_os(WINDOWS).is_some_and(|said| !said.is_empty())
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
    let arguments: Vec<OsString> = arguments;
    if arguments.first().is_some_and(|first| first == "installer") {
        let words: Vec<_> = arguments[1..].to_vec();
        std::process::exit(crate::cli::installer::run(words).into());
    }
    std::process::exit(run(arguments).into());
}

#[test]
fn an_uninstall_leaves_the_users_files_as_they_were() {
    let home = Home::new();
    let before = home.files();
    home.install();
    // This one asks the real Windows, too.
    let asked = [(WINDOWS, Path::new(""))];
    let (code, text) = home.run_in(&asked, None, &["--yes"]);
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

/// A folder of the user's in which every name is also one of ours.
fn theirs(home: &Home, name: &str) {
    for file in [
        "downloads/a",
        "locks/a",
        "watch/a",
        "digests/a",
        "tunnel/a",
        "banks/a",
        "agent-state/a",
        "github.token",
        "claude-shim.log",
        "notes",
        // Another tool's, which nobody holds.
        "update.lock",
        "update.lock.pid",
    ] {
        home.write(&format!("{name}/{file}"), "mine");
    }
    home.write("theirs/pseudolife-memory/a", "mine");
    #[cfg(unix)]
    for (to, link) in [("notes", "a-file"), ("../theirs", "a-folder"), ("no", "x")] {
        std::os::unix::fs::symlink(to, home.path(name).join(link)).unwrap();
    }
}

/// Everything in `folder`, byte for byte: each file with what it holds, each
/// link with where it leads, and each folder with the time of the last change
/// in it, which also tells of a file that came and went.
fn exactly(folder: &Path) -> BTreeMap<PathBuf, (Option<std::time::SystemTime>, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let meta = std::fs::symlink_metadata(folder).unwrap();
    let time = meta.modified().unwrap();
    if meta.is_dir() {
        found.insert(folder.to_owned(), (Some(time), Vec::new()));
        for entry in std::fs::read_dir(folder).unwrap() {
            found.extend(exactly(&entry.unwrap().path()));
        }
    } else if meta.is_symlink() {
        let to = std::fs::read_link(folder).unwrap();
        found.insert(
            folder.to_owned(),
            (None, to.to_string_lossy().into_owned().into_bytes()),
        );
    } else {
        let held = std::fs::read(folder).unwrap();
        found.insert(folder.to_owned(), (Some(time), held));
    }
    found
}

/// The folder of the user's that the variable names is the same after the
/// whole command as before it, with links, another tool's lock and files that
/// nobody knows in it, also when our own folder is a link to it.
#[test]
fn a_folder_of_the_users_is_the_same_byte_for_byte() {
    let home = Home::new();
    theirs(&home, "mine");
    let folders = [home.path("mine"), home.path("theirs")];
    let look = || folders.each_ref().map(|folder| exactly(folder));
    home.install();
    let before = look();
    for arguments in [&["--dry-run"], &["--yes"], &["--yes"]] {
        let (code, text) = home.run_with(Some(&folders[0]), None, arguments);
        assert_eq!(code, 0, "{text}");
        assert!(look() == before, "{arguments:?}: {text}");
    }
    link_folder(&folders[0], &home.path(".pseudolife-mcp"));
    home.install();
    let before = look();
    for data in [None, Some(folders[0].as_path())] {
        let (code, text) = home.run_with(data, None, &["--yes"]);
        assert_eq!(code, 0, "{text}");
        assert!(look() == before, "{text}");
        assert!(home.path(".pseudolife-mcp").is_symlink(), "{text}");
        // The first run names it; the second finds nothing to do.
        let said = if data.is_none() {
            "the folder ~/.pseudolife-mcp, and what it leads to"
        } else {
            "is not installed here"
        };
        assert!(text.replace('\\', "/").contains(said), "{text}");
    }
    // An update that works there is still seen.
    home.install();
    let _lock = crate::cli::update::UpdateLock::acquire_in(&folders[0], None).unwrap();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("is running ("), "{text}");
}

/// A link to a folder, as the user makes one: on Windows a junction.
fn link_folder(to: &Path, link: &Path) {
    // A junction to a path with slashes leads nowhere.
    let to = &std::path::absolute(to).unwrap();
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, link).unwrap();
    #[cfg(windows)]
    crate::credentials::windows_security::make_junction_for_test(link, to).unwrap();
}

/// A folder of ours that the user replaced by a link can lead to one of
/// theirs. The link and everything behind it stay, whichever folder on the
/// way it is.
#[test]
fn nothing_goes_through_a_link_of_the_users() {
    let cache = if cfg!(target_os = "macos") {
        "Library/Caches/pseudolife-mcp"
    } else {
        ".cache/pseudolife-mcp"
    };
    for link in [
        ".codex/plugins/cache/pseudolife-mcp",
        ".codex/plugins/cache",
        ".codex/.tmp",
        ".codex/pseudolife",
        ".codex/pseudolife/hooks",
        ".claude/plugins/cache/pseudolife-mcp",
        ".claude/plugins/marketplaces",
        ".claude/plugins/data",
        ".pseudolife-mcp/downloads",
        cache,
    ] {
        // On Windows that one is the program's folder (the next test).
        if cfg!(windows) && link == cache {
            continue;
        }
        let home = Home::new();
        home.install();
        for name in [
            "a",
            "hooks/a",
            "agents/a",
            "token",
            "extractor-settings/a",
            "pseudolife-memory/a",
            "marketplaces/pseudolife-mcp/a",
            "pseudolife-mcp/pseudolife-memory/a",
            "pseudolife-memory-pseudolife-mcp/a",
        ] {
            home.write(&format!("mine/{name}"), "mine");
        }
        // So the files of Codex are always a step, also when the link is the
        // place of our folder there.
        home.write(".codex/plugins/cache/pseudolife-mcp/a", "ours");
        let path = home.path(link);
        let _ = std::fs::remove_dir_all(&path);
        link_folder(&home.path("mine"), &path);
        let before = exactly(&home.path("mine"));
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{link}: {text}");
        assert!(exactly(&home.path("mine")) == before, "{link}: {text}");
        assert!(path.is_symlink(), "{link}");
        let named = format!("~/{link}, and what it leads to");
        assert!(text.replace('\\', "/").contains(&named), "{link}: {text}");
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{link}: {text}");
        assert!(text.contains("is not installed here"), "{link}: {text}");
    }
}

/// Everything that an uninstall leaves where the user chose the place of the
/// program: `folders` byte for byte, and nothing else of ours.
fn stays_whole(home: &Home, before: &Files, folders: &[&str], variables: &[(&str, &Path)]) {
    let look = || -> Vec<_> {
        folders
            .iter()
            .map(|name| exactly(&home.path(name)))
            .collect()
    };
    let program = look();
    let mine = |mut files: Files| {
        files.retain(|name, _| !folders.iter().any(|folder| name.starts_with(folder)));
        files
    };
    for (arguments, said) in [
        (&["--dry-run"][..], "you chose that place"),
        (&["--yes"], "its program stays where you put it"),
        (&["--yes"], "Nothing is left to remove. What stays is"),
    ] {
        let (code, text) = home.run_in(variables, None, arguments);
        assert_eq!(code, 0, "{folders:?}: {text}");
        assert!(text.contains(said), "{folders:?}: {text}");
        assert!(text.contains("the program "), "{folders:?}: {text}");
        assert!(look() == program, "{folders:?}, {arguments:?}: {text}");
    }
    // The command's link leads to the program, so it stays with it.
    let mut left = mine(home.files());
    left.remove(".local/bin/pseudolife-mcp");
    assert_eq!(left, mine(before.clone()), "{folders:?}");
}

/// Where the user chose the place of the program, a name proves nothing. The
/// program stays there whole and is named; everything else goes.
#[test]
fn a_program_at_a_place_that_the_user_chose_stays_whole() {
    let home = Home::new();
    for name in [
        "apps/202612/photo",
        "apps/.in-use-my.lock",
        // A version of the earlier Python client.
        "apps/000001/bin/python",
        "tools/other",
    ] {
        home.write(name, "mine");
    }
    let before = home.files();
    let layout = Layout {
        root: home.path("apps"),
        launcher: home.path("tools").join(runtime::BINARY),
        user_bin: None,
        user_path: false,
    };
    // A version's number is the next after the highest that is there.
    std::fs::rename(home.path("apps/202612"), home.path("away")).unwrap();
    home.install_at(&layout);
    std::fs::rename(home.path("away"), home.path("apps/202612")).unwrap();
    let place: [(&str, &Path); 2] = [
        ("PSEUDOLIFE_SHIM_RUNTIMES", &layout.root),
        ("PSEUDOLIFE_SHIM_LAUNCHER", &layout.launcher),
    ];
    // An update that works there is seen, and nothing is written for it.
    let lock = runtime::UpdateLock::acquire(&layout).unwrap();
    let (code, text) = home.run_in(&place, None, &["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("is running ("), "{text}");
    drop(lock);
    stays_whole(&home, &before, &["apps", "tools"], &place);

    // The variables can also name the place that an install takes by itself.
    let home = Home::new();
    let before = home.files();
    home.install();
    let layout = home.layout();
    let place: [(&str, &Path); 2] = [
        ("PSEUDOLIFE_SHIM_RUNTIMES", &layout.root),
        ("PSEUDOLIFE_SHIM_LAUNCHER", &layout.launcher),
    ];
    let base = layout.root.parent().unwrap().strip_prefix(&home.0).unwrap();
    let base = base.to_str().unwrap().replace('\\', "/");
    stays_whole(&home, &before, &[base.as_str()], &place);
}

/// The same where a link of the user's leads to the program.
#[test]
fn a_program_behind_a_link_of_the_users_stays_whole() {
    for moved in ["", "runtimes", "bin"] {
        let home = Home::new();
        let before = home.files();
        home.install();
        let layout = home.layout();
        let base = layout.root.parent().unwrap();
        let folder = if moved.is_empty() {
            base.to_owned()
        } else {
            base.join(moved)
        };
        std::fs::rename(&folder, home.path("mine")).unwrap();
        link_folder(&home.path("mine"), &folder);
        let base = base.strip_prefix(&home.0).unwrap();
        let base = base.to_str().unwrap().replace('\\', "/");
        stays_whole(&home, &before, &[base.as_str(), "mine"], &[]);
    }
}

/// Only our own folder is ours by its names. The one that the user named for
/// Pseudolife's data stays as it is.
#[test]
fn a_data_folder_of_the_users_own_keeps_everything_in_it() {
    let home = Home::new();
    theirs(&home, "mine");
    let before = home.files();
    home.install();
    let mine = home.path("mine");
    let (code, text) = home.run_with(Some(&mine), None, &["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.files(), before, "{text}");
    assert!(!home.path(".pseudolife-mcp").exists(), "{text}");
    let own = Path::new("~").join(".pseudolife-mcp");
    for named in [
        format!("this computer's logins in {}", own.display()),
        format!(
            "the folder {}, which PSEUDOLIFE_MCP_DATA_DIR names",
            Path::new("~").join("mine").display()
        ),
    ] {
        assert!(text.contains(&named), "{named}: {text}");
    }
    let (code, text) = home.run_with(Some(&mine), None, &["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(text.contains("is not installed here"), "{text}");
    assert_eq!(home.files(), before, "{text}");
    // One that is not there is not made.
    home.install();
    let (code, text) = home.run_with(Some(&home.path("none")), None, &["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(!home.path("none").exists(), "{text}");
}

/// The variable can also name our own folder, or one inside it.
#[test]
fn a_variable_that_names_our_own_folder_keeps_nothing_of_ours() {
    let home = Home::new();
    let before = home.files();
    home.install();
    let own = home.path(".pseudolife-mcp");
    let (code, text) = home.run_with(Some(&own.join("")), None, &["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.files(), before, "{text}");
    assert!(!own.exists() && !text.contains("DATA_DIR"), "{text}");
    home.install();
    theirs(&home, ".pseudolife-mcp/downloads/x");
    let inside = home.path(".pseudolife-mcp/downloads/x");
    let (code, text) = home.run_with(Some(&inside), None, &["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(
        home.read(".pseudolife-mcp/downloads/x/github.token"),
        "mine"
    );
    assert!(!own.join("claude-code.token").exists(), "{text}");
}

/// The folder of the program is also that of the retired lite tier's bank,
/// which the guide has the variable name.
#[test]
fn a_variable_that_names_the_programs_folder_leaves_the_bank_in_it() {
    let home = Home::new();
    home.install();
    let layout = home.layout();
    let base = layout.root.parent().unwrap();
    for name in ["embedded_pg", "downloads", "compose"] {
        std::fs::create_dir_all(base.join(name)).unwrap();
        std::fs::write(base.join(name).join("a"), "mine").unwrap();
    }
    let (code, text) = home.run_with(Some(base), None, &["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(!layout.root.exists() && !layout.launcher.exists(), "{text}");
    let mut left: Vec<_> = std::fs::read_dir(base)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["compose", "downloads", "embedded_pg"], "{text}");
    assert!(!home.path(".pseudolife-mcp").exists(), "{text}");
    assert!(text.contains("except for the program"), "{text}");
    // Also when nothing else is in it.
    for name in ["compose", "downloads", "embedded_pg"] {
        std::fs::remove_dir_all(base.join(name)).unwrap();
    }
    home.install();
    let (code, text) = home.run_with(Some(base), None, &["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(!layout.root.exists() && base.is_dir(), "{text}");
}

/// The variable can name a folder that this command otherwise removes, or one
/// in it. The backups are there, so that folder stays whole and is named.
#[test]
fn a_folder_that_holds_the_users_data_stays() {
    let places = [
        ".claude/plugins/cache/pseudolife-mcp",
        ".codex/plugins/cache/pseudolife-mcp",
        ".pseudolife-mcp/downloads",
    ];
    for place in places {
        for inside in ["", "mine"] {
            let home = Home::new();
            home.install();
            let folder = home.path(place);
            let data = folder.join(inside);
            let kept = [data.join("backups/1.dump"), folder.join("beside/it")];
            for file in &kept {
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(file, "mine").unwrap();
            }
            // The same folder by another name.
            #[cfg(unix)]
            let named = {
                let link = home.path("a-link");
                std::os::unix::fs::symlink(&data, &link).unwrap();
                link
            };
            #[cfg(windows)]
            let named = PathBuf::from(data.to_string_lossy().to_uppercase());
            for data in [&data, &named] {
                let (code, text) = home.run_with(Some(data), None, &["--yes"]);
                assert_eq!(code, 0, "{}: {text}", folder.display());
                assert!(!home.layout().launcher.exists(), "{text}");
                for file in &kept {
                    assert!(file.is_file(), "{}: {text}", file.display());
                }
                let first = !text.contains("is not installed here");
                assert_eq!(first, data != &named, "{}: {text}", folder.display());
                let last = folder.file_name().unwrap().to_string_lossy();
                let stays = text.split_once("Stays").map_or("", |(_, stays)| stays);
                assert!(!first || stays.contains(&*last), "{last}: {text}");
            }
        }
    }
}

/// The notes of the extractors, below the folder for caches.
fn notes(home: &Home) -> PathBuf {
    let cache = match () {
        () if cfg!(windows) => "AppData/Local",
        () if cfg!(target_os = "macos") => "Library/Caches",
        () => ".cache",
    };
    home.path(cache).join("pseudolife-mcp/extractor-settings")
}

/// Every way of looking and removing says why, and changes nothing.
fn stops_it_first(home: &Home, data: Option<&Path>, place: &str) {
    let before = home.files();
    let named = data.map_or_else(|| home.path(".pseudolife-mcp"), PathBuf::from);
    let named = std::path::absolute(named).unwrap().display().to_string();
    for arguments in [&["--dry-run"][..], &["--yes"], &["--yes", "--clients-only"]] {
        let (code, text) = home.run_with(data, None, arguments);
        assert_eq!(home.files(), before, "{place}: {text}");
        assert_eq!(code, 2, "{place}: {text}");
        assert!(
            text.contains(&format!("Move the folder {named} with everything in it"))
                && text.contains("set PSEUDOLIFE_MCP_DATA_DIR to that place"),
            "{place}: {text}"
        );
        // One reason and one folder to move, not two.
        assert!(!text.contains("is a backup of"), "{place}: {text}");
    }
}

/// The program's own folders go as a whole, on Windows a moment after the
/// command. Where the backups are in one of them, nothing goes at all.
#[test]
fn backups_in_a_folder_of_the_program_stop_it_first() {
    for place in [
        "runtimes",
        "runtimes/mine",
        "runtimes/.removing-mine",
        "runtimes/a version",
        "runtimes/a version/mine",
        "bin",
        "bin/.native-launcher-mine",
        "compose",
        "compose/mine",
        "notes",
        "notes/mine",
    ] {
        let home = Home::new();
        home.install();
        let layout = home.layout();
        let version = runtime::current_runtime(&layout).unwrap().path;
        let data =
            match place.strip_prefix("notes") {
                Some(below) => notes(&home).join(below.trim_start_matches('/')),
                None => layout.root.parent().unwrap().join(
                    place.replace("a version", &version.file_name().unwrap().to_string_lossy()),
                ),
            };
        // The last backup can be the one that makes the folder.
        if !data.exists() {
            stops_it_first(&home, Some(&data), place);
        }
        std::fs::create_dir_all(data.join("backups")).unwrap();
        std::fs::write(data.join("backups").join(DUMP), "mine").unwrap();
        stops_it_first(&home, Some(&data), place);
        if !matches!(place, "runtimes/mine" | "notes/mine") {
            continue;
        }
        // The same folder by another name.
        let link = home.path("a-link");
        link_folder(&data, &link);
        let mut named = vec![data.join(""), data.join("backups/.."), link];
        if cfg!(windows) {
            named.push(data.to_string_lossy().to_uppercase().into());
        }
        // Only the backups are there, by a link in the folder that is named.
        let mine = home.path("mine");
        link_folder(&data.join("backups"), &mine.join("backups"));
        named.push(mine);
        for data in &named {
            stops_it_first(&home, Some(data), place);
        }
        // Nothing is named, and our own folder leads there.
        let own = home.path(".pseudolife-mcp");
        std::fs::rename(&own, home.path("away")).unwrap();
        link_folder(&data, &own);
        stops_it_first(&home, None, place);
    }
}

/// Beside the program's folders, and where the program itself stays, the
/// backups are in nobody's way.
#[test]
fn backups_beside_the_program_stop_nothing() {
    for place in ["bin-mine", "runtimes2", "compose.mine", "mine"] {
        let home = Home::new();
        home.install();
        let layout = home.layout();
        let base = layout.root.parent().unwrap();
        let backup = base.join(place).join("backups/1.dump");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::write(&backup, "mine").unwrap();
        let (code, text) = home.run_with(Some(&base.join(place)), None, &["--yes"]);
        assert_eq!(code, 0, "{place}: {text}");
        assert!(backup.is_file(), "{place}: {text}");
        assert!(
            !layout.launcher.exists() && !text.contains("first, set"),
            "{text}"
        );
        assert!(!layout.root.exists(), "{place}: {text}");
    }
    // The user chose the place of the program, or led one folder elsewhere.
    for chosen in [true, false] {
        let home = Home::new();
        home.install();
        let layout = home.layout();
        std::fs::create_dir_all(home.path("mine")).unwrap();
        let data = if chosen {
            layout.root.join("mine")
        } else {
            let compose = layout.root.parent().unwrap().join("compose");
            link_folder(&home.path("mine"), &compose);
            compose
        };
        let backup = data.join("backups/1.dump");
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::write(&backup, "mine").unwrap();
        let place: [(&str, &Path); 3] = [
            ("PSEUDOLIFE_MCP_DATA_DIR", &data),
            ("PSEUDOLIFE_SHIM_RUNTIMES", &layout.root),
            ("PSEUDOLIFE_SHIM_LAUNCHER", &layout.launcher),
        ];
        let (code, text) = home.run_in(&place[..if chosen { 3 } else { 1 }], None, &["--yes"]);
        assert_eq!(code, 0, "{chosen}: {text}");
        assert_eq!(layout.launcher.exists(), chosen, "{text}");
        assert!(backup.is_file(), "{chosen}: {text}");
    }
}

/// Another folder of the user's changes nothing about what is ours.
#[test]
fn a_data_folder_elsewhere_keeps_no_folder_of_ours() {
    let home = Home::new();
    home.install();
    let layout = home.layout();
    let compose = layout.root.parent().unwrap().join("compose");
    std::fs::create_dir_all(compose.join("v0.34.0")).unwrap();
    // Its name only begins like that of ours.
    let data = compose.with_file_name("compose-mine");
    std::fs::create_dir_all(data.join("backups")).unwrap();
    let (code, text) = home.run_with(Some(&data), None, &["--yes"]);
    assert_eq!(code, 0, "{text}");
    for gone in [
        &compose,
        &layout.root,
        &home.path(".pseudolife-mcp"),
        &home.path(".claude/plugins/cache/pseudolife-mcp"),
    ] {
        assert!(!gone.exists(), "{}: {text}", gone.display());
    }
    assert!(data.join("backups").is_dir(), "{text}");
}

/// Where the variable names a folder with everything in it, only the program
/// and the apps' entries go.
#[test]
fn the_home_folder_as_data_folder_keeps_every_other_folder() {
    let home = Home::new();
    home.install();
    let layout = home.layout();
    for _ in 0..2 {
        let (code, text) = home.run_with(Some(&home.path("")), None, &["--yes"]);
        assert_eq!(code, 0, "{text}");
        assert!(!layout.launcher.exists() && !layout.root.exists(), "{text}");
        assert!(!home.read(".claude.json").contains("pseudolife"), "{text}");
        for stays in [
            ".pseudolife-mcp/claude-code.token",
            ".claude/plugins/cache/pseudolife-mcp/pseudolife-memory/x",
        ] {
            assert!(home.path(stays).is_file(), "{stays}: {text}");
        }
    }
}

/// The last backup makes the folder that the variable names, in a folder that
/// goes after it.
#[cfg(unix)]
#[test]
fn a_last_backup_in_a_folder_of_ours_stays() {
    let home = Home::with_a_bank();
    let cache = home.path(".claude/plugins/cache/pseudolife-mcp");
    assert!(cache.join("pseudolife-memory/x").is_file());
    let backups = cache.join("new/backups");
    let (code, text) = home.run_with(backups.parent(), None, &["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(home.things("c").is_empty(), "{text}");
    assert!(backups.join(DUMP).is_file(), "{text}");
    assert!(cache.join("pseudolife-memory/x").is_file(), "{text}");
}

/// A backup as the daily job names it.
const DUMP: &str = "pseudolife_memory-20270102-030000-0a1b2c3d.sql.gz";

/// One folder in each place that goes as a whole: of the program, of its
/// notes, of our own folder, and of both plugins.
fn in_what_goes(home: &Home) -> Vec<PathBuf> {
    let layout = home.layout();
    let version = runtime::current_runtime(&layout).unwrap().path;
    let plugin = "plugins/cache/pseudolife-mcp/mine";
    vec![
        version.join("mine"),
        layout.root.parent().unwrap().join("compose/mine"),
        notes(home).join("mine"),
        home.path(".pseudolife-mcp/downloads/mine"),
        home.path(".pseudolife-mcp/agent-state/mine"),
        home.path(".claude").join(plugin),
        home.path(".codex").join(plugin),
    ]
}

/// The folders that go with a bank's programs, and stay with `--clients-only`.
const OF_A_BANK: [&str; 2] = ["compose", "update-engine"];

/// Every way of looking and removing names the folder to move, and changes
/// nothing. No variable says here where the backups are.
fn stops_for_backups(home: &Home, folder: &Path) {
    let before = home.files();
    // The paths of these tests mix both separators of Windows.
    let plain = |text: String| {
        if cfg!(windows) {
            text.replace('/', "\\")
        } else {
            text
        }
    };
    let folder = plain(folder.display().to_string());
    for arguments in [&["--dry-run"][..], &["--yes"], &["--yes", "--clients-only"]] {
        // That one leaves the files of the bank's programs where they are.
        if arguments.len() == 2 && OF_A_BANK.iter().any(|name| folder.contains(name)) {
            continue;
        }
        let (code, text) = home.run(arguments);
        let text = plain(text);
        assert_eq!(home.files(), before, "{folder}: {text}");
        assert_eq!(code, 2, "{folder}: {text}");
        let told = format!("Move the folder {folder} with everything in it to another place");
        assert_eq!(text.matches(&told).count(), 1, "{folder}: {text}");
    }
}

/// The daily backup's own settings can name a folder that the shell knows
/// nothing of. Its backups are recognised by their names.
#[test]
fn backups_that_no_variable_names_stop_it_first() {
    for place in 0..10 {
        let home = Home::new();
        home.install();
        let mut places = in_what_goes(&home);
        // Names like those of the program, which go on Windows.
        let layout = home.layout();
        places.push(layout.launcher.with_file_name(".native-launcher-mine"));
        places.push(layout.root.join(".removing-mine"));
        places.push(home.path(".pseudolife-mcp/update-engine/mine"));
        let data = places.swap_remove(place);
        std::fs::create_dir_all(data.join("backups")).unwrap();
        std::fs::write(data.join("backups").join(DUMP), "mine").unwrap();
        std::fs::create_dir_all(data.join("documents")).unwrap();
        std::fs::write(data.join("documents/a"), "mine").unwrap();
        stops_for_backups(&home, &data);
        // As it says: everything in that folder is still there afterwards.
        let moved = home.path("moved");
        std::fs::rename(&data, &moved).unwrap();
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{}: {text}", data.display());
        assert!(!home.layout().launcher.exists(), "{text}");
        for kept in [Path::new("backups").join(DUMP), "documents/a".into()] {
            assert!(moved.join(&kept).is_file(), "{}: {text}", kept.display());
        }
    }
}

/// A folder that stays in this run is nobody's reason to stop.
#[test]
fn backups_in_what_clients_only_leaves_stop_nothing() {
    let home = Home::new();
    home.install();
    let base = home.layout().root.parent().unwrap().to_owned();
    let kept = OF_A_BANK.map(|name| {
        let within = if name == "compose" {
            base.clone()
        } else {
            home.path(".pseudolife-mcp")
        };
        within.join(name).join("mine/backups").join(DUMP)
    });
    for backup in &kept {
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::write(backup, "mine").unwrap();
    }
    let (code, text) = home.run(&["--yes", "--clients-only"]);
    assert_eq!(code, 0, "{text}");
    assert!(!home.layout().launcher.exists(), "{text}");
    for backup in &kept {
        assert!(backup.is_file(), "{}: {text}", backup.display());
    }
}

/// Each name that an update, a backup, a restore or a move writes, and the
/// ones of the retired lite bank; also where the file lies by itself.
#[test]
fn every_name_of_a_backup_stops_it_first() {
    let home = Home::new();
    home.install();
    let folder = home.path(".pseudolife-mcp/downloads/mine");
    std::fs::create_dir_all(folder.join("moves/1")).unwrap();
    for name in [
        DUMP,
        "pseudolife_state-20270102-030000-0a1b2c3d.tgz",
        "pseudolife_memory-20270102-030000.sql.gz",
        "pseudolife_safety_memory-20270102-030000-0a1b2c3d.sql.gz",
        "pseudolife_safety_state-20270102-030000-AbCdEfGh.tgz",
        "pseudolife_move_memory-20270102-030000-0a1b2c3d.sql.gz",
        "pseudolife_lite_memory-20270102-030000.sql.gz",
        "pseudolife_lite_state-20270102-030000.tar.gz",
        "moves/1/pseudolife_memory.sql.gz",
    ] {
        std::fs::write(folder.join(name), "mine").unwrap();
        stops_for_backups(&home, &folder);
        std::fs::remove_file(folder.join(name)).unwrap();
    }
}

/// A name that only looks like one, and a backup in a folder that stays,
/// stop nothing.
#[test]
fn what_only_looks_like_a_backup_stops_nothing() {
    let home = Home::new();
    let before = home.files();
    home.install();
    for folder in in_what_goes(&home) {
        std::fs::create_dir_all(folder.join("backups").join(DUMP)).unwrap();
        for name in [
            "pseudolife_memory-20270102-030000-0a1b2c3d.sql.gz.part",
            "my_pseudolife_memory-20270102-030000.sql.gz",
            "pseudolife_memories-20270102.sql.gz",
            "pseudolife_memorylane.sql.gz",
            "pseudolife_stateful-20270102.tgz",
            "pseudolife_memory-20270102.json",
            "pseudolife_state-20270102.sql.gz",
            "pseudolife_memory-20270102.tgz",
            "pseudolife-compose-0.34.0.tar.gz",
            "memory.sql.gz",
        ] {
            std::fs::write(folder.join("backups").join(name), "not one").unwrap();
        }
    }
    let kept = [
        home.path(".pseudolife-mcp/backups").join(DUMP),
        home.path("mine").join(DUMP),
        home.layout().root.with_file_name("mine").join(DUMP),
    ];
    for backup in &kept {
        std::fs::create_dir_all(backup.parent().unwrap()).unwrap();
        std::fs::write(backup, "mine").unwrap();
    }
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    for backup in &kept {
        assert_eq!(std::fs::read_to_string(backup).unwrap(), "mine", "{text}");
        std::fs::remove_file(backup).unwrap();
    }
    assert_eq!(home.files(), before, "{text}");
}

/// A link in a folder that goes is removed and what it leads to stays, so
/// nobody looks there. Links that lead back would be followed without end.
#[test]
fn a_look_for_backups_follows_no_link() {
    let home = Home::new();
    home.install();
    home.write(&format!("mine/{DUMP}"), "mine");
    let folder = home.path(".pseudolife-mcp/downloads");
    for link in ["a-link", DUMP] {
        link_folder(&home.path("mine"), &folder.join(link));
    }
    for back in ["a", "b", "c", "d"] {
        link_folder(&folder, &folder.join(back));
    }
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.read(&format!("mine/{DUMP}")), "mine", "{text}");
    assert!(!folder.exists(), "{text}");
}

/// A folder that cannot be read can hold backups.
#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_stops_it_first() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    home.install();
    // In the last one the names can be seen, and nothing behind them.
    let named = [
        home.path(".pseudolife-mcp"),
        home.path(".pseudolife-mcp/digests"),
    ];
    let nothing = in_what_goes(&home)
        .into_iter()
        .map(|at| (at.clone(), at, 0));
    for (folder, named, closed) in nothing.chain([(named[0].clone(), named[1].clone(), 0o600)]) {
        std::fs::create_dir_all(&folder).unwrap();
        let mode = |mode| {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(closed);
        // The system's own administrator reads everything.
        if std::fs::read_dir(named.join("")).is_ok() {
            return;
        }
        let before = home.files();
        for arguments in [&["--dry-run"][..], &["--yes"]] {
            let (code, text) = home.run(arguments);
            let said = format!("{} cannot be read", named.display());
            assert!(code == 2 && text.contains(&said), "{said}: {text}");
            assert_eq!(home.files(), before, "{text}");
        }
        mode(0o700);
    }
}

/// Wherever the variable leads the last backup of a run, it is there when the
/// run has ended.
#[cfg(unix)]
#[test]
fn a_last_backup_is_never_in_what_goes_after_it() {
    for place in 0..8 {
        let home = Home::with_a_bank();
        let inside = in_what_goes(&home);
        let data = inside.get(place);
        let (code, text) = home.run_with(data.map(PathBuf::as_path), None, &["--yes"]);
        let own = home.path(".pseudolife-mcp");
        let backup = data.unwrap_or(&own).join("backups").join(DUMP);
        // In a folder of the program none is made: that is refused before.
        let refused = place < 3;
        assert_eq!(code, if refused { 2 } else { 0 }, "{place}: {text}");
        assert_eq!(backup.is_file(), !refused, "{place}: {text}");
        assert_eq!(home.things("c").is_empty(), !refused, "{place}: {text}");
    }
}

/// An update holds the lock in the folder that it works in, and the record
/// of a bank is in the same one. Each can be in either folder.
#[test]
fn an_update_or_a_bank_in_either_folder_stops_it() {
    let home = Home::new();
    theirs(&home, "mine");
    home.install();
    let mine = home.path("mine");
    let files = || {
        let mut files = home.files();
        files.retain(|name, _| !name.contains("/update.lock"));
        files
    };
    let before = files();
    for folder in [mine.clone(), home.path(".pseudolife-mcp")] {
        let lock = crate::cli::update::UpdateLock::acquire_in(&folder, None).unwrap();
        let (code, text) = home.run_with(Some(&mine), None, &["--yes"]);
        assert_eq!(code, 2, "{text}");
        assert!(text.contains("is running ("), "{text}");
        drop(lock);
        assert_eq!(files(), before);
        let record = folder.join("update-engine/docker-compose.release-accepted.json");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        std::fs::write(&record, "{}").unwrap();
        let (code, text) = home.run_with(Some(&mine), None, &["--yes"]);
        assert_eq!(code, 2, "{text}");
        assert!(text.contains("a memory bank of its own"), "{text}");
        std::fs::remove_dir_all(record.parent().unwrap()).unwrap();
        assert_eq!(files(), before);
    }
}

/// A marketplace that follows a branch or a source of the user's choice is a
/// setting of theirs. One as setup or the updater writes it goes.
#[test]
fn a_marketplace_that_the_user_chose_stays_and_is_named() {
    const URL: &str = "https://github.com/Pseudogiant-xr/Pseudolife-MCP.git";
    let codex_clone = ".codex/.tmp/marketplaces/pseudolife-mcp/x";
    let claude_clone = ".claude/plugins/marketplaces/pseudolife-mcp/x";
    let codex_cache = ".codex/plugins/cache/pseudolife-mcp/pseudolife-memory/x";
    let claude_cache = ".claude/plugins/cache/pseudolife-mcp/pseudolife-memory/x";
    let known = ".claude/plugins/known_marketplaces.json";
    let with = |url: &str, reference: Option<&str>| {
        let home = Home::new();
        home.write(known, "{\"mine\": {}}");
        home.change(
            ".claude/settings.json",
            "\"enabledPlugins\"",
            "\"extraKnownMarketplaces\": {\"mine\": {}},\n  \"enabledPlugins\"",
        );
        let mut before = home.files();
        home.install();
        let codex = reference.map_or(String::new(), |name| format!("ref = \"{name}\"\n"));
        let codex = format!(
            "\n[marketplaces.pseudolife-mcp]\nsource_type = \"git\"\nsource = \"{url}\"\n{codex}"
        );
        let config = home.read(".codex/config.toml");
        home.write(
            ".codex/config.toml",
            &format!(
                "{config}{codex}\n[plugins.\"pseudolife-memory@pseudolife-mcp\"]\nenabled = true\n"
            ),
        );
        let claude = reference.map_or(String::new(), |name| format!(", \"ref\": \"{name}\""));
        let claude = format!(
            "\"pseudolife-mcp\": {{\"source\": {{\"source\": \"git\", \"url\": \"{url}\"{claude}}}}}"
        );
        home.write(known, &format!("{{\"mine\": {{}}, {claude}}}"));
        home.change(
            ".claude/settings.json",
            "{\"mine\": {}}",
            &format!("{{\"mine\": {{}}, {claude}}}"),
        );
        let came = [codex_clone, claude_clone, codex_cache, claude_cache];
        for file in came {
            home.write(file, "x");
        }
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{text}");
        if home.path(codex_clone).exists() {
            // Theirs, with every file that came from it: only our settings
            // beside it went.
            for file in came {
                before.insert(file.into(), "x".into());
                let folder = Path::new(file)
                    .ancestors()
                    .find(|folder| folder.ends_with("pseudolife-mcp"));
                let folder = Path::new("~").join(folder.unwrap());
                let folder = folder.display().to_string().replace('\\', "/");
                assert!(
                    text.replace('\\', "/").contains(&folder),
                    "{folder}: {text}"
                );
            }
            before.insert(known.into(), home.read(known));
            for file in [".codex/config.toml", ".claude/settings.json"] {
                before.insert(file.into(), home.read(file));
            }
            assert!(home.read(".codex/config.toml").contains(codex.trim()));
            for file in [known, ".claude/settings.json"] {
                assert!(home.read(file).contains(&claude), "{file}: {text}");
            }
            assert!(!home.read(".codex/config.toml").contains("plugins"));
            let (code, again) = home.run(&["--yes"]);
            assert_eq!(code, 0, "{again}");
            assert!(again.contains("is not installed here"), "{again}");
        }
        assert_eq!(home.files(), before, "{text}");
        text
    };
    for (url, reference, why) in [
        (
            URL,
            Some("my-branch"),
            "it follows my-branch, which you chose",
        ),
        (
            "https://example.com/fork.git",
            None,
            "it names another source",
        ),
    ] {
        let text = with(url, reference);
        for file in ["config.toml", "settings.json", "known_marketplaces.json"] {
            let line = text.lines().find(|line| {
                line.contains("the marketplace pseudolife-mcp") && line.contains(file)
            });
            assert!(
                line.is_some_and(|line| line.contains(why)),
                "{file}: {text}"
            );
        }
    }
    for reference in [None, Some("v0.34.0")] {
        let text = with(URL, reference);
        assert!(!text.contains("the marketplace"), "{text}");
    }
}

/// One row of the kill table; false when the run has no step `stop`.
fn stopped_at(stop: u32, before: &Files, data: Option<&str>) -> bool {
    let home = Home::new();
    let data = data.map(|name| {
        theirs(&home, name);
        home.path(name)
    });
    let data = data.as_deref();
    home.install();
    let (code, text) = home.run_with(data, Some(stop), &["--yes"]);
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
    let (code, text) = home.run_with(data, None, &["--yes"]);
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
    for data in [None, Some("mine")] {
        every_stop(data);
    }
}

fn every_stop(data: Option<&str>) {
    use std::sync::atomic::{AtomicU32, Ordering};
    let home = Home::new();
    if let Some(name) = data {
        theirs(&home, name);
    }
    let before = home.files();
    let next = AtomicU32::new(1);
    let steps = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while stopped_at(next.fetch_add(1, Ordering::SeqCst), &before, data) {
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
    // A program of its own copies it: a test beside this one that starts a
    // process would hand it our open file, and Linux starts no such program.
    // The shell, because Ubuntu's `sleep` runs under its own name only.
    let copied = std::process::Command::new("cp")
        .arg("/bin/sh")
        .arg(&session)
        .status()
        .unwrap();
    assert!(copied.success());
    let mut open = std::process::Command::new(&session)
        .args(["-c", "read line"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (code, text) = home.run(&["--yes"]);
    assert!(open.try_wait().unwrap().is_none(), "the session ended");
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

/// Something of the user's can be beside the last files, so they are named
/// one by one and nobody is told to delete the folder.
#[cfg(unix)]
#[test]
fn the_last_files_that_stay_are_named_one_by_one() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    home.install();
    let root = home.layout().root;
    let left = root.join(".removing-0123456789abcdef0123456789abcdef");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("x"), "").unwrap();
    std::fs::create_dir(root.join("mine")).unwrap();
    std::fs::write(root.join("mine/b.dump"), "a bank").unwrap();
    let writable =
        |mode| std::fs::set_permissions(&left, std::fs::Permissions::from_mode(mode)).unwrap();
    writable(0o500);
    if std::fs::write(left.join("probe"), "").is_ok() {
        // An administrator writes everywhere.
        return;
    }
    let (code, text) = home.run(&["--yes"]);
    writable(0o700);
    assert_eq!(code, 0, "{text}");
    let named = format!(
        "delete them yourself, in {}: .removing-0123456789abcdef0123456789abcdef\n",
        root.display()
    );
    assert!(text.ends_with(&named), "{text}");
    assert!(root.join("mine/b.dump").is_file());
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
    // A link in the place of ours can lead to a file of the user's that has
    // the same name. Ours counts also when it is a relative one.
    let link = format!("{units}/default.target.wants/my-extractor.service");
    for (to, stays) in [
        ("../../../../mine/my-extractor.service", true),
        ("../my-extractor.service", false),
    ] {
        let home = Home::new();
        home.install();
        home.write("mine/my-extractor.service", "mine");
        std::fs::remove_file(home.path(&link)).unwrap();
        symlink(to, home.path(&link)).unwrap();
        let before = own(&home, "my-extractor");
        let (code, said) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{said}");
        let left = own(&home, "my-extractor");
        if stays {
            assert!(said.contains("is a link of yours"), "{said}");
            assert_eq!(left, before, "{said}");
            assert!(home.path(&link).is_symlink(), "{said}");
        } else {
            assert!(left.is_empty(), "{said}");
        }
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
        "the project's own entry mcp_servers.pseudolife-memory in",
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
            "model = \"y\"\ndeveloper_instructions = \"Ask pseudolife-memory first.\"\n\n[mcp_servers.pseudolife-memory.env]\nPSEUDOLIFE_AGENT_LABEL = \"p\"\n",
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
    // The setting is named, and no lines: one of the user's can be among them.
    assert!(
        text.contains("Take the setting mcp_servers.pseudolife-memory, with everything in it, out of that file"),
        "{text}"
    );
    assert!(!text.contains("line(s)"), "{text}");
    assert_eq!(home.files(), before);
}

#[cfg(unix)]
const KEEPER: &str = "pseudolife-mcp-keep-volumes";

/// What Docker says of a container that keeps `volumes` in use.
#[cfg(unix)]
fn keeper(volumes: &[&str]) -> String {
    let mounts: Vec<_> = volumes
        .iter()
        .map(|name| serde_json::json!({"Type": "volume", "Name": name, "Destination": format!("/{name}")}))
        .collect();
    let labels = serde_json::json!({crate::cli::restore_cli::keeper::LABEL: "yes"});
    serde_json::json!({"Image": "pseudolife-pg:18", "Mounts": mounts, "Config": {"Labels": labels}})
        .to_string()
}

/// The image of the local extractor, as Compose names it.
#[cfg(unix)]
const EXTRACTOR: &str = "ghcr.io/ggml-org/llama.cpp:server-b1@sha256:ab";

/// The containers of the bank.
#[cfg(unix)]
const BANK: [&str; 3] = [
    "pseudolife-mcp-daemon",
    "pseudolife-mcp-extractor",
    "pseudolife-mcp-postgres",
];

/// A stand-in for Docker with one bank: it keeps its things as files, so a
/// run that is stopped leaves what Docker would have left.
#[cfg(unix)]
const DOCKER: &str = r#"#!/bin/sh
s="$(dirname "$0")/things"
echo "$*" >> "$s/log"
plain() { printf %s "$1" | tr / +; }
case "$1 $2" in
  "last-backup ") rm -f "$s"/o/*; [ ! -e "$s/no-backup" ] || exit 1
    b="${PSEUDOLIFE_MCP_DATA_DIR:-$HOME/.pseudolife-mcp}"; mkdir -p "$b/backups"; echo '{}' > "$b/backup-computer.json"; echo new > "$b/backups/pseudolife_memory-20270102-030000-0a1b2c3d.sql.gz"
    if [ -e "$s/restarts" ]; then c="$s/c/pseudolife-mcp-postgres"; sed 's/2026-12-31T/2027-01-01T/' "$c" > "$s/new" && mv "$s/new" "$c"; fi ;;
  "ps --all") case "$4" in
    label=pseudolife.restore-helper) for f in "$s"/h/*; do [ -e "$f" ] && printf '%s\tpseudolife-mcp-daemon\n' "${f##*/}"; done; echo "theirs	another-daemon" ;;
    label=*) ls "$s/k" ;;
    network=*) cat "$s/on-the-network" 2>/dev/null; for f in "$s"/c/*; do [ -e "$f" ] && echo "${f##*/}"; done ;;
    ancestor=*) grep -l "\"Image\":\"${4#ancestor=}\"" "$s"/[ckho]/* 2>/dev/null | sed 's|.*/||' ;;
    *) for f in "$s"/c/*; do [ -e "$f" ] && printf '%s\tpseudolife-mcp\t\n' "${f##*/}"; done
       for f in "$s"/k/*; do [ -e "$f" ] && printf '%s\t\t\tkeeps\n' "${f##*/}"; done ;;
    esac; exit 0 ;;
  "rm --force") rm "$s/k/$3" ;;
  "inspect --type") shift 3; printf '['; c=; for n; do printf %s "$c"; cat "$s/c/$n" 2>/dev/null || cat "$s/k/$n" || exit 1; c=,; done; printf ']' ;;
  "exec -e") [ "$PGPASSWORD" = 'p w' ] ;;
  "stop -t") shift 3
    for n; do [ ! -e "$s/h/$n" ] || continue; sed 's/"Running":true/"Running":false/' "$s/c/$n" > "$s/new" && mv "$s/new" "$s/c/$n"; done ;;
  "rm "*) shift; left=0; for n; do if grep -qsx "$n" "$s/cannot-go"; then left=1; else rm "$s"/[ch]/"$n" || exit 1; fi; done; exit $left ;;
  "network ls") if [ -e "$s/silent" ] && [ -z "$(ls "$s/c")" ]; then echo "cannot connect" >&2; exit 1; fi; ls "$s/n" ;;
  "network rm") rm "$s/n/$3" ;;
  "image ls") ls "$s/i" | tr + / ;;
  "image inspect") cat "$s/i/$(plain "$5")" ;;
  "image rm") rm "$s/i/$(plain "$3")" ;;
  "volume ls") if [ "$3" = --filter ]; then for f in "$s"/v/*; do read -r l p < "$f"; [ "$p" = "${4##*=}" ] && printf '%s\t%s\n' "${f##*/}" "$l"; done; exit 0; else ls "$s/v"; fi ;;
  "volume rm") rm "$s/v/$3" ;;
  "volume inspect") [ -e "$s/v/$3" ] ;;
  "volume create") for n; do :; done; echo "pseudolife_rust_models pseudolife-mcp" > "$s/v/$n" ;;
  "run --rm") echo ready ;;
  "inspect pseudolife-mcp-daemon") echo "No such object: $2" >&2; exit 1 ;;
  "inspect -f") [ -e "$s/c/$4" ] || { echo "No such container: $4" >&2; exit 1; }; echo '{"org.pseudolife.engine":"rust"}' ;;
  "compose "*) echo '{"services":{}}' ;;
  "context inspect") cat "$s/endpoint" 2>/dev/null || echo unix:///var/run/docker.sock ;;
  *) echo "unexpected: $*"; exit 9 ;;
esac
"#;

/// The engine selection of a bank that runs a release.
#[cfg(unix)]
const ENGINE: &str = r#"{"services": {"pseudolife-daemon": {"image": "pseudolife-daemon:0.34.0", "labels": {"org.pseudolife.activation": "a1", "org.pseudolife.engine": "rust", "org.pseudolife.release": "0.34.0"}}}}"#;

/// A stand-in for Tailscale, with an address of the user's own beside those
/// that the files in `things/t` stand for.
#[cfg(unix)]
const TAILSCALE: &str = r#"#!/bin/sh
s="$(dirname "$0")/things"
port="$(cat "$s/port" 2>/dev/null || echo 8765)"
case "$*" in
  "status --json") echo '{"BackendState":"Running"}' ;;
  "serve status --json")
    [ ! -e "$s/t/unreadable" ] || exit 1
    tcp='"443":{"HTTPS":true}'
    web='"box.invalid:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3000"}}}'
    if [ -e "$s/t/tcp" ]; then tcp="$tcp,\"$port\":{\"TCPForward\":\"127.0.0.1:$port\"}"; fi
    if [ -e "$s/t/https" ]; then
      more=; [ ! -e "$s/t/mixed" ] || more=',"/mine":{"Proxy":"http://127.0.0.1:3000"}'
      tcp="$tcp,\"8443\":{\"HTTPS\":true}"
      web="$web,\"box.invalid:8443\":{\"Handlers\":{\"/\":{\"Proxy\":\"http://127.0.0.1:$port\"}$more}}"
    fi
    printf '{"TCP":{%s},"Web":{%s}}\n' "$tcp" "$web" ;;
  "serve --tcp=$port off") rm "$s/t/tcp" ;;
  "serve --https=8443 off") rm "$s/t/https" ;;
  *) echo "unexpected: $*" >&2; exit 9 ;;
esac
"#;

#[cfg(unix)]
impl Home {
    fn docker(&self, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        let _one_at_a_time = starts();
        self.write("stand-in/docker", script);
        let program = self.path("stand-in/docker");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A computer with a bank that a release installer set up.
    fn with_a_bank() -> Self {
        let home = Self::new();
        home.install();
        home.docker(DOCKER);
        home.write("checkout/ops/.env", "POSTGRES_PASSWORD='p w'\n");
        home.write("checkout/ops/install.sh", "");
        home.write("checkout/pyproject.toml", "");
        home.write(".pseudolife-mcp/backups/1.dump", "a backup");
        home.write(
            ".pseudolife-mcp/update-engine/docker-compose.release-accepted.json",
            ENGINE,
        );
        let ops = home.path("checkout/ops");
        let container = |name: &str, image: &str, mounts: &[(&str, &str)], env: &[&str]| {
            let mounts: Vec<_> = mounts
                .iter()
                .map(|(name, at)| serde_json::json!({"Type": "volume", "Name": name, "Destination": at}))
                .collect();
            let mut made = serde_json::json!({
                "Name": format!("/{name}"),
                "Image": format!("id-{image}"),
                "Id": format!("id-of-{name}"),
                "State": {"Running": true, "StartedAt": "2026-12-31T00:00:00Z"},
                "Mounts": mounts,
                "HostConfig": {"PortBindings": {"8765/tcp": [{"HostPort": "8765"}]}},
                "Config": {"Image": image, "Env": env, "Labels": {
                    "com.docker.compose.project": "pseudolife-mcp",
                    "com.docker.compose.project.config_files": format!("{0}/docker-compose.yml,{0}/docker-compose.ghcr.yml", ops.display()),
                    "com.docker.compose.project.working_dir": ops,
                    "com.docker.compose.project.environment_file": ops.join(".env"),
                }},
                "NetworkSettings": {"Networks": {"pseudolife-mcp_default": {"IPAddress": "10.0.0.2"}}},
            });
            // As in Compose: only the server has the marks of its release.
            if name == "pseudolife-mcp-daemon" {
                made["Config"]["Labels"]["org.pseudolife.activation"] = "a1".into();
                made["Config"]["Labels"]["org.pseudolife.engine"] = "rust".into();
                made["Config"]["Labels"]["org.pseudolife.release"] = "0.34.0".into();
            }
            home.write(&format!("stand-in/things/c/{name}"), &made.to_string());
            home.write(
                &format!("stand-in/things/i/{}", image.replace('/', "+")),
                &format!("id-{image}\n"),
            );
        };
        container(
            "pseudolife-mcp-postgres",
            "pseudolife-pg:18",
            &[("my-bank", "/var/lib/postgresql")],
            &[
                "POSTGRES_PASSWORD=an earlier one",
                "PG_VERSION=18.7-1.pgdg12+2",
            ],
        );
        container(
            "pseudolife-mcp-daemon",
            "pseudolife-daemon:0.34.0",
            &[
                ("my-state", "/data"),
                ("pseudolife-mcp_pseudolife_rust_models", "/models"),
            ],
            &[
                "PSEUDOLIFE_MCP_DATABASE_URL=postgresql://pseudolife:p%20w@pseudolife-pg:5432/pseudolife_memory",
            ],
        );
        container(
            "pseudolife-mcp-extractor",
            EXTRACTOR,
            &[(
                "pseudolife-mcp_pseudolife_extractor_model",
                "/extractor-model",
            )],
            &[],
        );
        let scope = crate::cli::update::rollback_scope("pseudolife-mcp", "my-state");
        let other = crate::cli::update::rollback_scope("pseudolife-mcp", "another");
        for image in [
            format!("pseudolife-daemon:0.33.0-pre-update-pl-{scope}-20261201-101112"),
            format!("pseudolife-daemon:0.33.0-pre-update-pl-{other}-20261201-101112"),
            format!("pseudolife-daemon:0.33.0-pre-update-pl-{scope}-keep"),
            "postgres:18".into(),
        ] {
            home.write(&format!("stand-in/things/i/{image}"), "id\n");
        }
        home.write("stand-in/things/n/pseudolife-mcp_default", "");
        home.write(
            &format!("stand-in/things/k/{KEEPER}"),
            &keeper(&["my-bank", "my-state"]),
        );
        home.write(
            "stand-in/things/h/left_by_a_backup",
            r#"{"Image":"pseudolife-daemon:0.34.0"}"#,
        );
        // A check of a run that was stopped; it ends by itself meanwhile.
        home.write(
            "stand-in/things/o/a_check_that_ends",
            r#"{"Image":"pseudolife-daemon:0.34.0"}"#,
        );
        home.write("stand-in/things/t/tcp", "");
        home.write("stand-in/things/t/https", "");
        for (volume, label) in [
            ("my-bank", ""),
            ("my-state", ""),
            ("pseudolife-mcp-bank-copy", ""),
            ("pseudolife-mcp_mine", "mine pseudolife-mcp\n"),
            ("renamed-models", "pseudolife_rust_models pseudolife-mcp\n"),
            (
                "pseudolife-mcp_pseudolife_rust_models",
                "pseudolife_rust_models pseudolife-mcp\n",
            ),
            (
                "pseudolife-mcp_pseudolife_extractor_model",
                "pseudolife_extractor_model pseudolife-mcp\n",
            ),
        ] {
            home.write(&format!("stand-in/things/v/{volume}"), label);
        }
        home
    }

    /// Changes what Docker says about containers of the bank.
    fn containers(&self, names: &[&str], change: impl Fn(&mut serde_json::Value)) {
        for name in names {
            let file = format!("stand-in/things/c/{name}");
            let mut made = serde_json::from_str(&self.read(&file)).unwrap();
            change(&mut made);
            self.write(&file, &made.to_string());
        }
    }

    /// The user's jobs run after logout; `ours`: the daily backup did that.
    #[cfg(target_os = "linux")]
    fn lingers(&self, ours: bool) {
        use std::os::unix::fs::PermissionsExt;
        self.write(
            ".pseudolife-mcp/backup-job.json",
            &format!("{{\"linger\": {ours}}}"),
        );
        self.write("stand-in/things/linger", "");
        let on = self.path("stand-in/things/linger");
        self.write(
            "stand-in/loginctl",
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n*disable-linger) rm '{0}' ;;\nshow-user*) if [ -e '{0}' ]; then echo Linger=yes; else echo Linger=no; fi ;;\n*) exit 9 ;;\nesac\n",
                on.display()
            ),
        );
        let program = self.path("stand-in/loginctl");
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The bank runs a server that `update --checkout` built.
    fn built_here(&self) {
        for file in ["docker-compose.yml", "docker-compose.ghcr.yml"] {
            self.write(&format!("checkout/ops/{file}"), "");
        }
        self.containers(&BANK[..1], |made| {
            let labels = made["Config"]["Labels"].as_object_mut().unwrap();
            labels.remove("org.pseudolife.release");
            labels.insert("org.pseudolife.checkout".into(), "abc".into());
        });
    }

    fn things(&self, kind: &str) -> Vec<String> {
        let mut found: Vec<String> = std::fs::read_dir(self.path("stand-in/things").join(kind))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        found.sort();
        found
    }

    /// The programs are gone, and everything that holds memory is there.
    fn keeps_its_memory(&self, text: &str) {
        for gone in ["c", "h", "n", "t", "k"] {
            assert!(self.things(gone).is_empty(), "{gone}: {text}");
        }
        assert_eq!(
            self.things("v"),
            [
                "my-bank",
                "my-state",
                "pseudolife-mcp-bank-copy",
                "pseudolife-mcp_mine",
                "renamed-models"
            ],
            "{text}"
        );
        assert_eq!(self.things("i").len(), 3, "{:?}", self.things("i"));
        assert_eq!(self.read(".pseudolife-mcp/backups/1.dump"), "a backup");
        assert_eq!(
            self.read(".pseudolife-mcp/kept-bank/ops.env"),
            "PSEUDOLIFE_BANK_VOLUME=my-bank\nPSEUDOLIFE_STATE_VOLUME=my-state\nPOSTGRES_PASSWORD='p w'\n"
        );
        assert!(!self.path(".pseudolife-mcp/update-engine").exists());
        assert!(!self.layout().launcher.exists());
        for line in self.read("stand-in/things/log").lines() {
            assert!(
                !line.contains("prune")
                    && !line.contains("rm -f")
                    && (!line.starts_with("rm -") || line == format!("rm --force {KEEPER}")),
                "{line}"
            );
            assert!(
                !line.starts_with("volume rm")
                    || line == "volume rm pseudolife-mcp_pseudolife_rust_models"
                    || line == "volume rm pseudolife-mcp_pseudolife_extractor_model",
                "{line}"
            );
        }
    }
}

/// The files that the README tells its reader to delete, checked against
/// those that are there. Backups can be in the same folder, so it never says
/// to delete that; and a file that it forgets could hold the password.
#[cfg(unix)]
fn files_to_delete(home: &Home) -> Vec<String> {
    let folder = home.path(".pseudolife-mcp/kept-bank");
    let read_me = std::fs::read_to_string(folder.join("README.txt")).unwrap();
    assert!(!read_me.contains("delete this folder"), "{read_me}");
    let (_, list) = read_me.split_once("delete these files").unwrap();
    let list = list.split("\n\n").nth(1).unwrap();
    let mut named: Vec<_> = list.lines().map(|line| line.trim().to_owned()).collect();
    // What a write that was stopped leaves, with the password in it.
    assert_eq!(
        named.pop().unwrap(),
        "each file whose name starts with .agent-state-"
    );
    assert!(include_str!("../../board/state.rs").contains("(\".agent-state-{}\""));
    named.sort();
    for entry in std::fs::read_dir(&folder).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(named.contains(&name), "{name}: {read_me}");
    }
    named
}

#[cfg(unix)]
#[test]
fn the_programs_of_a_bank_go_and_its_memory_stays() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::with_a_bank();
    let (code, plan) = home.run(&["--dry-run"]);
    assert_eq!(code, 0, "{plan}");
    assert_eq!(home.things("c").len(), 3);
    for named in [
        "Docker volume my-bank",
        "Docker volume my-state",
        "~/.pseudolife-mcp/backups",
        "~/checkout/ops/.env (the bank's password)",
        "left the container(s) left_by_a_backup;",
    ] {
        assert!(plan.contains(named), "{named}: {plan}");
    }
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    home.keeps_its_memory(&text);
    for named in [
        "Your memory is still on this computer",
        "checkout/ops/install.sh",
        "kept-bank/README.txt",
        "holds the bank's password",
    ] {
        assert!(text.contains(named), "{named}: {text}");
    }
    let kept = home.path(".pseudolife-mcp/kept-bank");
    for (path, mode) in [(kept.clone(), 0o700), (kept.join("ops.env"), 0o600)] {
        let now = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(now, mode, "{}", path.display());
    }
    let read_me = home.read(".pseudolife-mcp/kept-bank/README.txt");
    assert!(
        read_me.contains("docker volume rm my-bank my-state\n"),
        "{read_me}"
    );
    assert!(!read_me.contains("p w") && !text.contains("p w"));
    // The places that only the guide lists, at a heading that it has.
    assert!(
        read_me.contains("/docs/guide/install-and-move.md#delete-the-memory\n"),
        "{read_me}"
    );
    let guide = include_str!("../../../../../docs/guide/install-and-move.md");
    assert!(guide.lines().any(|line| line == "### Delete the memory"));
    let before = (home.files(), home.things("v"));
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("is not installed here; nothing was changed"),
        "{text}"
    );
    assert_eq!((home.files(), home.things("v")), before);
}

/// On a bank's computer stops a run at its step `first`, at the next and so
/// on, four at a time, and hands each home to `check`. Ends at the stop that
/// a whole run does not reach.
#[cfg(unix)]
fn stopped_at_every_step(
    first: u32,
    arguments: &[&str],
    prepare: impl Fn(&Home) + Sync,
    check: impl Fn(u32, &Home) + Sync,
) {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    let (next, end) = (AtomicU32::new(first), AtomicU32::new(u32::MAX));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let stop = next.fetch_add(1, Relaxed);
                    if stop >= end.load(Relaxed) {
                        break;
                    }
                    let home = Home::with_a_bank();
                    prepare(&home);
                    let (code, text) = home.run_until(Some(stop), arguments);
                    if code == 0 {
                        end.fetch_min(stop, Relaxed);
                        break;
                    }
                    assert_eq!(code, crate::fault::STOPPED, "stop {stop}: {text}");
                    check(stop, &home);
                }
            });
        }
    });
    let steps = end.into_inner() - 1;
    assert!((26..1000).contains(&steps), "{steps} steps");
}

#[cfg(unix)]
#[test]
fn a_run_that_stops_on_a_banks_computer_is_finished_by_the_next() {
    let prepare = |_home: &Home| {
        #[cfg(target_os = "linux")]
        _home.lingers(true);
    };
    stopped_at_every_step(1, &["--yes"], prepare, |stop, home| {
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "stop {stop}: {text}");
        home.keeps_its_memory(&format!("stop {stop}: {text}"));
        let on = home.path("stand-in/things/linger").exists();
        assert!(!on, "stop {stop}: jobs still run after logout: {text}");
    });
}

/// The same where no last backup was made: the container that keeps the
/// volumes stays, and is not the bank.
#[cfg(target_os = "linux")]
#[test]
fn a_run_that_stops_without_a_last_backup_is_finished_by_the_next() {
    let prepare = |home: &Home| {
        home.lingers(true);
        home.write("stand-in/things/no-backup", "");
    };
    // The test before this one stops at the steps for the apps, too.
    let first = 65;
    stopped_at_every_step(first, &["--yes"], prepare, |stop, home| {
        assert!(stop > first || home.things("c") == BANK, "start earlier");
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "stop {stop}: {text}");
        assert!(home.things("c").is_empty(), "stop {stop}: {text}");
        assert_eq!(home.things("v").len(), 5, "stop {stop}: {text}");
        assert_eq!(home.things("k"), [KEEPER], "stop {stop}: {text}");
        let on = home.path("stand-in/things/linger").exists();
        assert!(!on, "stop {stop}: jobs still run after logout: {text}");
    });
}

/// The installer refuses a bank that nothing runs and of which nothing says
/// what ran it. It asks `engine detect`, and that knows a bank which an
/// uninstall kept for as long as the volume is there.
#[cfg(unix)]
#[test]
fn the_installer_opens_a_bank_again_that_an_uninstall_kept() {
    let home = Home::with_a_bank();
    let detected = |home: &Home| {
        // From before a release update, which leaves it there.
        let checkout = home.path("checkout").display().to_string();
        let (code, text) = home.run(&["installer", "engine", "detect", "--repo", &checkout]);
        assert_eq!(code, 0, "{text}");
        text.lines().last().unwrap_or_default().to_owned()
    };
    home.write(
        "checkout/data/update-engine/docker-compose.engine.json",
        "{}",
    );
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    let engine = |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap();
    let kept = ".pseudolife-mcp/kept-bank/engine.json";
    assert_eq!(engine(&home.read(kept)), engine(ENGINE));
    let mut written: Vec<_> = std::fs::read_dir(home.path(".pseudolife-mcp/kept-bank"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    written.sort();
    assert_eq!(files_to_delete(&home), written);
    assert_eq!(detected(&home), "rust");
    // The models went, and a server that fetches them at its first start is
    // not ready in the time that the installer gives it.
    let checkout = home.path("checkout").display().to_string();
    let prepare = [
        "installer",
        "engine",
        "prepare",
        "--engine",
        "rust",
        "--repo",
        &checkout,
    ];
    let (code, text) = home.run(&prepare);
    assert_eq!(code, 0, "{text}");
    let asked = home.read("stand-in/things/log");
    assert!(
        asked.lines().any(|line| line.starts_with("run --rm")
            && line.contains("pseudolife-mcp_pseudolife_rust_models:")
            && line.ends_with("pseudolife-daemon:0.34.0 provision models --if-missing")),
        "{asked}"
    );
    std::fs::remove_file(home.path("checkout/data/update-engine/docker-compose.engine.json"))
        .unwrap();
    std::fs::remove_file(home.path("stand-in/things/v/my-bank")).unwrap();
    assert_eq!(detected(&home), "none");
}

/// Two banks, one after the other: the notes about the first and its password
/// are not written over by those about the second.
#[cfg(unix)]
#[test]
fn the_notes_about_an_earlier_bank_stay() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::with_a_bank();
    let note = ".pseudolife-mcp/kept-bank/ops.env";
    home.write("stand-in/things/v/first-bank", "");
    home.write(
        ".pseudolife-mcp/kept-bank/bank.json",
        r#"{"bank": "first-bank", "memory": [], "images": [], "proved": true}"#,
    );
    home.write(note, "its password");
    for private in ["bank.json", "ops.env"] {
        let file = home.path(".pseudolife-mcp/kept-bank").join(private);
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let before = home.files();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains("Docker volume first-bank"), "{text}");
    assert!(before == home.files() && home.things("c").len() == 3);
    // Without its volume the notes are of no use.
    std::fs::remove_file(home.path("stand-in/things/v/first-bank")).unwrap();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(home.read(note).contains("BANK_VOLUME=my-bank"));
}

/// Docker can remove some of the containers and not the others. The next run
/// knows the bank by the notes, whichever are left, and the notes stay whole.
#[cfg(unix)]
#[test]
fn a_bank_that_docker_removed_in_part_goes_with_the_next_run() {
    for left in 1..15_usize {
        let home = Home::with_a_bank();
        // People delete the checkout; only the server's mark or the notes say
        // then whose bank it is.
        home.containers(&BANK, |made| {
            let labels = &mut made["Config"]["Labels"];
            labels["com.docker.compose.project.config_files"] =
                "/deleted/checkout/ops/docker-compose.yml".into();
            labels["com.docker.compose.project.working_dir"] = "/deleted/checkout/ops".into();
        });
        let mut left: Vec<_> = (0..4)
            .filter(|i| left >> i & 1 == 1)
            .map(|i| [BANK[0], BANK[1], BANK[2], "left_by_a_backup"][i])
            .collect();
        home.write("stand-in/things/cannot-go", &(left.join("\n") + "\n"));
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 1, "{left:?}: {text}");
        let helper = left.pop_if(|name| !BANK.contains(name));
        assert_eq!(home.things("c"), left);
        assert_eq!(home.things("h").len(), usize::from(helper.is_some()));
        let note = ".pseudolife-mcp/kept-bank/bank.json";
        let noted = home.read(note);
        std::fs::remove_file(home.path("stand-in/things/cannot-go")).unwrap();
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{left:?}: {text}");
        home.keeps_its_memory(&format!("{left:?}: {text}"));
        let whole = |text: &str| {
            let mut all: serde_json::Value = serde_json::from_str(text).unwrap();
            // The time of the last backup.
            all["backup"] = serde_json::Value::Null;
            all
        };
        assert_eq!(whole(&home.read(note)), whole(&noted), "{left:?}");
    }
}

/// Nobody noted anything, and PostgreSQL's container is gone, or the server's:
/// nothing says what holds the memory, so what is left of the bank stays.
#[cfg(unix)]
#[test]
fn a_bank_whose_volume_nobody_can_name_stays() {
    for gone in ["pseudolife-mcp-postgres", "pseudolife-mcp-daemon"] {
        let home = Home::with_a_bank();
        std::fs::remove_file(home.path("stand-in/things/c").join(gone)).unwrap();
        refuses_a_bank_that_nothing_could_open_again(&home, "nothing says which Docker volume");
    }
    // A database at another place has no container here.
    let home = Home::with_a_bank();
    std::fs::remove_file(home.path("stand-in/things/c/pseudolife-mcp-postgres")).unwrap();
    home.change(
        "stand-in/things/c/pseudolife-mcp-daemon",
        "@pseudolife-pg:",
        "@db.example.com:",
    );
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(home.things("c").is_empty(), "{text}");
    // Nothing says which volume holds a bank, so none goes.
    assert_eq!(home.things("v").len(), 7, "{text}");
}

/// Everything in the stand-in for Docker.
#[cfg(unix)]
fn in_docker(home: &Home) -> [Vec<String>; 7] {
    ["c", "h", "n", "i", "v", "t", "k"].map(|kind| home.things(kind))
}

/// Changes nothing and says why.
#[cfg(unix)]
fn refuses_what_is_in_docker(home: &Home, why: &str) {
    let before = (in_docker(home), home.files());
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{why}: {text}");
    for named in [why, "uninstall --clients-only"] {
        assert!(text.contains(named), "{named}: {text}");
    }
    assert!(before == (in_docker(home), home.files()), "{why}: {text}");
}

/// The same, and only the apps' part can go.
#[cfg(unix)]
fn refuses_a_bank_that_nothing_could_open_again(home: &Home, why: &str) {
    refuses_what_is_in_docker(home, why);
    let before = in_docker(home);
    let (code, text) = home.run(&["--yes", "--clients-only"]);
    assert_eq!(code, 0, "{why}: {text}");
    assert_eq!(in_docker(home), before, "{why}");
    assert!(!home.layout().launcher.exists(), "{why}");
}

/// An install or an update stopped after it had started its server, so the
/// record of what was accepted is not there or says another release. The
/// installer finishes the first, and `update` refuses it. The way back is the
/// release that the server runs.
#[cfg(unix)]
#[test]
fn a_bank_whose_server_was_not_accepted_yet_can_go_and_come_back() {
    const ACCEPTED: &str = ".pseudolife-mcp/update-engine/docker-compose.release-accepted.json";
    for recorded in [true, false] {
        let home = Home::with_a_bank();
        home.containers(&BANK[..1], |made| {
            made["Config"]["Image"] = "pseudolife-daemon:0.35.0".into();
            made["Config"]["Labels"]["org.pseudolife.activation"] = "a2".into();
            made["Config"]["Labels"]["org.pseudolife.release"] = "0.35.0".into();
        });
        if !recorded {
            std::fs::remove_file(home.path(ACCEPTED)).unwrap();
        }
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{text}");
        assert!(home.things("c").is_empty(), "{text}");
        assert_eq!(home.things("v").len(), 5, "{text}");
        let kept = home.read(".pseudolife-mcp/kept-bank/engine.json");
        let kept: serde_json::Value = serde_json::from_str(&kept).unwrap();
        let service = &kept["services"]["pseudolife-daemon"];
        assert_eq!(service["image"], "pseudolife-daemon:0.35.0");
        assert_eq!(service["labels"]["org.pseudolife.release"], "0.35.0");
        let checkout = home.path("checkout").display().to_string();
        let prepare = |home: &Home| {
            let mut words = vec!["installer", "engine", "prepare", "--engine", "rust"];
            words.extend(["--repo", &checkout]);
            let (code, text) = home.run(&words);
            assert_eq!(code, 0, "{text}");
            home.read(".pseudolife-mcp/update-engine/docker-compose.engine-installer.yml")
        };
        // A record from before the uninstall stays in a folder of the user's.
        home.write(ACCEPTED, ENGINE);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let mut options = std::fs::File::options();
        let file = options.write(true).open(home.path(ACCEPTED)).unwrap();
        file.set_modified(old).unwrap();
        assert!(prepare(&home).contains("pseudolife-daemon:0.35.0"));
        // One of another bank that was set up since counts.
        file.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(60))
            .unwrap();
        assert!(prepare(&home).contains("pseudolife-daemon:0.34.0"));
    }
}

/// The installer starts a bank only with a release of the Rust server, and
/// the program that moves the others to one goes with an uninstall.
#[cfg(unix)]
#[test]
fn a_bank_whose_server_the_installer_cannot_start_stays() {
    for (label, other) in [("release", ""), ("engine", ""), ("engine", "python")] {
        let home = Home::with_a_bank();
        home.containers(&BANK[..1], |made| {
            made["Config"]["Labels"][format!("org.pseudolife.{label}")] = other.into();
        });
        refuses_a_bank_that_nothing_could_open_again(&home, "not a release of the Rust server");
    }
    // Only an update can finish what it began there.
    let home = Home::with_a_bank();
    home.write(".pseudolife-mcp/update-engine/pending-import", "a");
    refuses_a_bank_that_nothing_could_open_again(&home, "Run pseudolife-mcp update, which goes on");
    // It was built here, and a file that it was started with is gone.
    let home = Home::with_a_bank();
    home.built_here();
    let gone = home.path("checkout/ops/docker-compose.ghcr.yml");
    std::fs::remove_file(gone).unwrap();
    refuses_a_bank_that_nothing_could_open_again(&home, "Run pseudolife-mcp update --checkout");
}

/// Images from this computer start it again, and no release: neither the
/// installer nor the README may say anything else.
#[cfg(unix)]
#[test]
fn a_bank_that_was_built_here_leaves_no_note_of_a_release() {
    let home = Home::with_a_bank();
    home.built_here();
    // From an earlier uninstall, when it ran a release.
    home.write(".pseudolife-mcp/kept-bank/engine.json", ENGINE);
    let postgres = "stand-in/things/c/pseudolife-mcp-postgres";
    let was = home.read(postgres);
    std::fs::remove_file(home.path(postgres)).unwrap();
    refuses_what_is_in_docker(&home, "Start the whole bank with: docker compose -p");
    home.write(postgres, &was);
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(home.things("c").is_empty(), "{text}");
    assert!(!home.path(".pseudolife-mcp/kept-bank/engine.json").exists());
    files_to_delete(&home);
    let read_me = home.read(".pseudolife-mcp/kept-bank/README.txt");
    assert!(
        read_me.contains("  docker compose -p pseudolife-mcp"),
        "{read_me}"
    );
    assert!(!read_me.contains("install.sh") && !read_me.contains("git clone"));
    // An image that is not here any more is built or pulled; on other
    // libraries only what ran opens the bank.
    assert!(read_me.contains(" up -d\n"), "{read_me}");
    let home = Home::with_a_bank();
    home.built_here();
    home.containers(&BANK[2..], |made| {
        made["Config"]["Env"] = serde_json::json!(["PG_VERSION=18.1-1.pgdg13+2"]);
    });
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    let read_me = home.read(".pseudolife-mcp/kept-bank/README.txt");
    assert!(
        read_me.contains(" up -d --no-build --pull never\n"),
        "{read_me}"
    );
}

/// The text indexes of a bank fit the libraries that PostgreSQL made them
/// with. `update` leaves a bank on others as it is, and the installer would
/// open it with ours once its container is gone.
#[cfg(unix)]
#[test]
fn a_bank_on_other_postgresql_libraries_stays() {
    for running in [true, false] {
        let home = Home::with_a_bank();
        home.containers(&BANK, |made| made["State"]["Running"] = running.into());
        home.containers(&BANK[2..], |made| {
            made["Config"]["Env"] = serde_json::json!(["PG_VERSION=18.1-1.pgdg13+2"]);
        });
        refuses_a_bank_that_nothing_could_open_again(&home, "on Debian 13,");
    }
    // Nobody can tell, and the output says so.
    for unread in [
        serde_json::json!([]),
        serde_json::json!(["PG_VERSION=18.1"]),
    ] {
        let home = Home::with_a_bank();
        home.containers(&BANK[2..], |made| made["Config"]["Env"] = unread.clone());
        refuses_a_bank_that_nothing_could_open_again(&home, "could not be read");
    }
}

/// A Compose file of the user's own beside ours can choose an image, or build
/// one under our name. Nobody can download that one again.
#[cfg(unix)]
#[test]
fn an_image_of_the_users_own_stays() {
    const OVERRIDE: &str = "checkout/ops/docker-compose.override.yml";
    let with_an_override = |text: &str| {
        let home = Home::with_a_bank();
        home.write(OVERRIDE, text);
        let file = home.path(OVERRIDE).display().to_string();
        home.containers(&BANK, |made| {
            let files = &mut made["Config"]["Labels"]["com.docker.compose.project.config_files"];
            *files = format!("{},{file}", files.as_str().unwrap()).into();
        });
        home
    };
    let built = ["pseudolife-daemon:0.34.0", EXTRACTOR];
    for (text, stays) in [
        (
            "# pseudolife-mcp install: managed override\nservices: {}\n",
            false,
        ),
        ("services: {}\n", true),
    ] {
        let home = with_an_override(text);
        let (code, said) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{text}: {said}");
        assert_eq!((home.things("c").len(), home.things("v").len()), (0, 5));
        for image in built {
            assert_eq!(
                home.things("i").contains(&image.replace('/', "+")),
                stays,
                "{text}: {said}"
            );
            let named = format!("the image {image} of pseudolife-mcp-");
            assert_eq!(said.contains(&named), stays, "{text}: {said}");
        }
    }
    let home = Home::with_a_bank();
    home.change(
        "stand-in/things/c/pseudolife-mcp-extractor",
        &format!("\"Image\":\"{EXTRACTOR}\""),
        "\"Image\":\"mine:1\"",
    );
    home.write("stand-in/things/i/mine:1", &format!("id-{EXTRACTOR}\n"));
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(home.things("i").contains(&"mine:1".into()), "{text}");
    assert!(
        text.contains("the image mine:1 of pseudolife-mcp-extractor"),
        "{text}"
    );
}

/// The notes of an earlier uninstall name a last backup. A bank that was set
/// up again since can hold more: the container that keeps its volumes is then
/// a newer one, also when somebody took the bank down.
#[cfg(unix)]
#[test]
fn a_backup_from_before_the_bank_was_set_up_again_counts_for_nothing() {
    for (created, stays) in [
        ("2020-01-02T03:04:05.6Z", false),
        ("2099-01-02T03:04:05.6Z", true),
    ] {
        let home = Home::with_a_bank();
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{text}");
        home.install();
        let mut made: serde_json::Value =
            serde_json::from_str(&keeper(&["my-bank", "my-state"])).unwrap();
        made["Created"] = created.into();
        home.write(&format!("stand-in/things/k/{KEEPER}"), &made.to_string());
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{text}");
        assert_eq!(
            home.things("k").len(),
            usize::from(stays),
            "{created}: {text}"
        );
        let named = format!("docker rm --force {KEEPER}");
        assert_eq!(text.contains(&named), stays, "{created}: {text}");
    }
}

/// `docker compose down` came first, as the guide said before this command.
/// The installer opens that bank with the records, so they stay.
#[cfg(unix)]
#[test]
fn the_records_of_a_bank_that_was_taken_down_stay() {
    for protected in [true, false] {
        let home = Home::with_a_bank();
        for kind in ["c", "h", "o", if protected { "c" } else { "k" }] {
            let _ = std::fs::remove_dir_all(home.path("stand-in/things").join(kind));
            std::fs::create_dir(home.path("stand-in/things").join(kind)).unwrap();
        }
        home.write("stand-in/things/v/pseudolife-mcp-bank-pg18", "");
        if protected {
            home.write("stand-in/things/t/mixed", "");
        }
        let docker = |home: &Home| ["n", "i", "v", "t", "k"].map(|kind| home.things(kind));
        let before = docker(&home);
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{text}");
        assert_eq!(docker(&home), before);
        let accepted = ".pseudolife-mcp/update-engine/docker-compose.release-accepted.json";
        assert_eq!(home.read(accepted), ENGINE);
        assert!(!home.layout().launcher.exists());
        for named in [
            "Docker volume pseudolife-mcp-bank-pg18",
            "its records stay",
            "tailscale serve --tcp=8765 off",
        ] {
            assert!(text.contains(named), "{named}: {text}");
        }
        // Who follows this takes back what they set there themselves, too.
        let more = text.contains("and you have set more there than Pseudolife did");
        assert_eq!(more, protected, "{text}");
        let warned = text.contains("\"docker volume prune -a\" would delete");
        assert_eq!(warned, !protected, "{text}");
    }
}

/// The bank started again after the backup, so it can hold more than that.
#[cfg(unix)]
#[test]
fn a_bank_that_ran_again_after_its_backup_stays_protected() {
    let home = Home::with_a_bank();
    home.write("stand-in/things/restarts", "");
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!((home.things("c").len(), home.things("v").len()), (0, 5));
    assert_eq!(home.things("k"), [KEEPER]);
    assert!(
        text.contains(&format!("docker rm --force {KEEPER}")),
        "{text}"
    );
}

/// After a rollback the accepted release is a name that only this computer
/// has: without the image nothing opens the bank again.
#[cfg(unix)]
#[test]
fn an_image_that_no_server_has_stays_for_the_way_back() {
    let home = Home::with_a_bank();
    let scope = crate::cli::update::rollback_scope("pseudolife-mcp", "my-state");
    let image = format!("pseudolife-daemon:0.33.0-pre-update-pl-{scope}-20261201-101112");
    home.containers(&BANK[..1], |made| {
        made["Config"]["Image"] = image.as_str().into();
    });
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(home.things("i").contains(&image), "{text}");
    assert!(!home.things("i").contains(&"pseudolife-pg:18".into()));
    assert!(
        text.contains(&format!("the image {image} (the bank needs it")),
        "{text}"
    );
}

/// Without an answer from Docker no step says that it is done.
#[cfg(unix)]
#[test]
fn a_step_that_docker_does_not_answer_can_be_done_again() {
    let home = Home::with_a_bank();
    home.write("stand-in/things/silent", "");
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 1, "{text}");
    assert!(
        text.contains("stopped at Docker, their network: Docker did not answer: cannot connect"),
        "{text}"
    );
    assert!(home.layout().launcher.exists());
    std::fs::remove_file(home.path("stand-in/things/silent")).unwrap();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    home.keeps_its_memory(&text);
}

/// A stopped container of the user's does not start without its network.
#[cfg(unix)]
#[test]
fn a_network_that_another_container_uses_stays() {
    let home = Home::with_a_bank();
    home.write("stand-in/things/on-the-network", "theirs\n");
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.things("n").len(), 1);
    assert!(
        text.contains("the network pseudolife-mcp_default: a container"),
        "{text}"
    );
}

/// The bank can answer at another port. What Tailscale serves from 8765 is
/// then another program's.
#[cfg(unix)]
#[test]
fn only_the_addresses_of_the_banks_own_port_go() {
    for (served, left) in [("9876", 0), ("8765", 2)] {
        let home = Home::with_a_bank();
        home.change(
            "stand-in/things/c/pseudolife-mcp-daemon",
            "\"HostPort\":\"8765\"",
            "\"HostPort\":\"9876\"",
        );
        home.write("stand-in/things/port", served);
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{text}");
        assert_eq!(home.things("t").len(), left, "{served}: {text}");
    }
}

/// Each of these alone keeps a volume with the name of our models.
#[cfg(unix)]
#[test]
fn a_volume_that_could_hold_something_else_is_not_taken_for_models() {
    const MODELS: &str = "pseudolife-mcp_pseudolife_rust_models";
    let another_project: fn(&Home) = |home| {
        home.write(
            &format!("stand-in/things/v/{MODELS}"),
            "pseudolife_rust_models mine\n",
        );
    };
    let used_for_more: fn(&Home) = |home| {
        home.change(
            "stand-in/things/c/pseudolife-mcp-extractor",
            "/extractor-model\"",
            "/extractor-model\"},{\"Type\":\"volume\",\"Name\":\"pseudolife-mcp_pseudolife_rust_models\",\"Destination\":\"/mine\"",
        );
    };
    let unknown_settings: fn(&Home) = |home| {
        home.containers(&BANK[..1], |made| {
            made["Mounts"][0] =
                serde_json::json!({"Type": "bind", "Source": "/mine", "Destination": "/data"});
        });
    };
    for (case, change) in [
        ("another project", another_project),
        ("used for more", used_for_more),
        ("unknown settings", unknown_settings),
    ] {
        let home = Home::with_a_bank();
        change(&home);
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{case}: {text}");
        assert!(home.things("v").contains(&MODELS.into()), "{case}: {text}");
        assert!(home.things("c").is_empty(), "{case}: {text}");
    }
}

/// The guide gives a stack manager the name of our own project. Its files are
/// not ours, and ours are also known after the checkout was deleted.
#[cfg(unix)]
#[test]
fn a_bank_that_a_stack_manager_started_under_our_name_stays() {
    let docker = |home: &Home| ["c", "n", "i", "v", "t", "k"].map(|kind| home.things(kind));
    let started_with = |file: &str, mark: &str| {
        let home = Home::with_a_bank();
        home.containers(&BANK, |made| {
            let labels = &mut made["Config"]["Labels"];
            labels["com.docker.compose.project.config_files"] = file.into();
            labels["com.docker.compose.project.working_dir"] = "/no/such".into();
            if labels.get("org.pseudolife.activation").is_some() {
                labels["org.pseudolife.activation"] = mark.into();
            }
        });
        home
    };
    for (file, mark) in [
        ("/data/compose/3/docker-compose.yml", "a1"),
        ("/opt/stacks/pseudolife-mcp/docker-compose.stack.yml", ""),
        ("/data/compose/3/ops/docker-compose.yml", ""),
    ] {
        let home = started_with(file, mark);
        let before = docker(&home);
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{file}: {text}");
        assert_eq!(docker(&home), before, "{file}: {text}");
        assert!(text.contains(&format!("started with {file}")), "{text}");
        assert!(!home.layout().launcher.exists());
    }
    let home = started_with("/deleted/checkout/ops/docker-compose.yml", "a1");
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    home.keeps_its_memory(&text);
}

/// The command that opens the bank again runs an installer that knows how.
#[cfg(unix)]
#[test]
fn a_checkout_from_before_is_brought_to_this_version_first() {
    let ours = env!("CARGO_PKG_VERSION");
    for (version, older) in [("0.34.0", true), (ours, false), ("999.0.0", false)] {
        let home = Home::with_a_bank();
        home.write(
            "checkout/rust/shim/Cargo.toml",
            &format!("[package]\nname = \"pseudolife-stdio\"\nversion = \"{version}\"\n"),
        );
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{text}");
        let first = format!("checkout v{ours}\n");
        assert_eq!(text.contains(&first), older, "{version}: {text}");
        assert!(
            text.contains("checkout/ops/install.sh'\n"),
            "{version}: {text}"
        );
    }
}

/// The installer makes up a new password where it finds no settings file.
#[cfg(unix)]
#[test]
fn a_checkout_without_its_settings_gets_the_kept_ones_first() {
    for there in [true, false] {
        let home = Home::with_a_bank();
        if !there {
            std::fs::remove_file(home.path("checkout/ops/.env")).unwrap();
        }
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{text}");
        let copy = format!(
            "  cp '{}' '{}'\n",
            home.path(".pseudolife-mcp/kept-bank/ops.env").display(),
            home.path("checkout/ops/.env").display()
        );
        assert_eq!(text.contains(&copy), !there, "{copy}: {text}");
        let read_me = home.read(".pseudolife-mcp/kept-bank/README.txt");
        assert_eq!(read_me.contains(&copy), !there, "{read_me}");
    }
}

/// The daily backup switched on that this user's jobs run after logout. That
/// ends with the bank, unless a job of ours that the user changed still runs.
#[cfg(target_os = "linux")]
#[test]
fn what_the_daily_backup_switched_on_ends_with_the_bank() {
    let computer = |ours: bool| {
        let home = Home::with_a_bank();
        home.lingers(ours);
        home
    };
    let on = |home: &Home| home.path("stand-in/things/linger").exists();
    const SAID: &str = "run while you are logged out";

    let home = computer(true);
    let (code, text) = home.run(&["--yes"]);
    assert!(code == 0 && text.contains(SAID) && !on(&home), "{text}");
    home.keeps_its_memory(&text);

    // The user switched it on, or the bank goes on.
    let home = computer(false);
    let (code, text) = home.run(&["--yes"]);
    assert!(code == 0 && !text.contains(SAID) && on(&home), "{text}");
    let home = computer(true);
    let (code, text) = home.run(&["--yes", "--clients-only"]);
    assert!(code == 0 && !text.contains(SAID) && on(&home), "{text}");

    let home = computer(true);
    home.write(
        ".config/systemd/user/pseudolife-backup.service",
        "[Service]\nExecStart=/mine/log-it\n",
    );
    let (code, text) = home.run(&["--yes"]);
    assert!(code == 0 && on(&home), "{text}");
}

/// Without a last backup the container that protects the volumes runs on.
#[cfg(unix)]
#[test]
fn a_bank_without_a_last_backup_stays_protected() {
    let home = Home::with_a_bank();
    home.write("stand-in/things/no-backup", "");
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!((home.things("c").len(), home.things("v").len()), (0, 5));
    assert_eq!(home.things("k"), [KEEPER]);
    let how = format!("docker rm --force {KEEPER}");
    assert!(
        text.contains("No last backup could be made") && text.contains(&how),
        "{text}"
    );
    let read_me = home.read(".pseudolife-mcp/kept-bank/README.txt");
    assert!(read_me.contains(&how), "{read_me}");
    // The image that it runs on stays with it, and nothing is left to do.
    assert!(
        home.things("i").contains(&"pseudolife-pg:18".into()),
        "{text}"
    );
    let (code, text) = home.run(&["--yes"]);
    assert!(
        code == 0 && text.contains("is not installed here"),
        "{text}"
    );
    assert_eq!(home.things("k"), [KEEPER]);
}

/// Another bank's volumes stay protected, also a mix of its and ours.
#[cfg(unix)]
#[test]
fn a_container_that_keeps_another_banks_volumes_stays() {
    let home = Home::with_a_bank();
    for (name, volumes) in [
        ("other", &["another-bank"][..]),
        ("mixed", &["my-bank", "another-bank"]),
    ] {
        home.write(&format!("stand-in/things/k/{name}"), &keeper(volumes));
    }
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(home.things("k"), ["mixed", "other"], "{text}");
    for name in ["mixed", "other"] {
        assert!(
            text.contains(&format!("the container {name}: it keeps volumes")),
            "{text}"
        );
    }
}

/// An address that cannot be read is named, and hides no other one.
#[cfg(unix)]
#[test]
fn an_address_that_cannot_be_read_is_named() {
    let home = Home::with_a_bank();
    home.write("stand-in/things/t/unreadable", "");
    let (code, text) = home.run(&["--dry-run"]);
    assert_eq!(code, 0, "{text}");
    for option in ["--tcp=8765 off", "--https=<port> off"] {
        assert!(text.contains(option), "{option}: {text}");
    }
}

/// The same when the bank was stopped before: nobody can back it up.
#[cfg(unix)]
#[test]
fn a_bank_that_does_not_run_stays_protected() {
    let home = Home::with_a_bank();
    for name in home.things("c") {
        home.change(
            &format!("stand-in/things/c/{name}"),
            "\"Running\":true",
            "\"Running\":false",
        );
    }
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!((home.things("c").len(), home.things("v").len()), (0, 5));
    assert_eq!(home.things("k"), [KEEPER]);
    assert!(
        text.contains("the bank does not run, so no last backup"),
        "{text}"
    );
    assert!(!home.read("stand-in/things/log").contains("last-backup"));
}

/// Nothing goes while the way back cannot be written down, and --dry-run says
/// so, too.
#[cfg(unix)]
#[test]
fn a_bank_whose_password_does_not_open_it_keeps_everything() {
    let refused = Home::with_a_bank();
    refused.docker(&DOCKER.replace("[ \"$PGPASSWORD\" = 'p w' ]", "echo no entry; exit 2"));
    let quoted = Home::with_a_bank();
    quoted.docker(&DOCKER.replace("[ \"$PGPASSWORD\" = 'p w' ]", "exit 0"));
    quoted.change("stand-in/things/c/pseudolife-mcp-daemon", "p%20w", "p%27w");
    for (home, why) in [(refused, "no entry"), (quoted, "holds a quote")] {
        let before = home.files();
        for arguments in [["--dry-run"], ["--yes"]] {
            let (code, text) = home.run(&arguments);
            assert_eq!(code, 2, "{text}");
            assert!(
                text.contains(why) && text.contains("--clients-only"),
                "{text}"
            );
        }
        // Without the stand-in's own log.
        let same = |mut files: std::collections::BTreeMap<_, _>| {
            files.retain(|name: &String, _| !name.ends_with("things/log"));
            files
        };
        assert!(same(home.files()) == same(before));
    }
}

#[cfg(unix)]
#[test]
fn another_stacks_bank_stays_and_the_client_goes() {
    let home = Home::with_a_bank();
    for name in home.things("c") {
        home.change(
            &format!("stand-in/things/c/{name}"),
            "\"com.docker.compose.project\":\"pseudolife-mcp\"",
            "\"com.docker.compose.project\":\"portainer\"",
        );
    }
    let docker = |home: &Home| ["c", "n", "i", "v", "t", "k"].map(|kind| home.things(kind));
    let before = docker(&home);
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert_eq!(docker(&home), before);
    assert!(text.contains("the stack portainer"), "{text}");
    assert!(home.path(".pseudolife-mcp/update-engine").exists());
    assert!(!home.layout().launcher.exists());
}

#[cfg(unix)]
#[test]
fn clients_only_leaves_docker_alone_whatever_docker_says() {
    let home = Home::with_a_bank();
    let (code, text) = home.run(&["--dry-run", "--clients-only"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("the container(s) pseudolife-mcp-daemon, pseudolife-mcp-extractor, pseudolife-mcp-postgres, pseudolife-mcp-keep-volumes, their"),
        "{text}"
    );
    // The backup and the forward need the program that goes.
    assert!(text.contains("pseudolife-mcp backup"), "{text}");
    assert!(text.contains("pseudolife-mcp expose off"), "{text}");
    home.docker("#!/bin/sh\necho 'cannot connect'; exit 1\n");
    let before = home.files();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("Start Docker and run this again") && text.contains("--clients-only"),
        "{text}"
    );
    assert_eq!(home.files(), before);
    let (code, text) = home.run(&["--yes", "--clients-only"]);
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("(Docker does not answer: cannot connect)"),
        "{text}"
    );
    assert_eq!((home.things("c").len(), home.things("v").len()), (3, 7));
    assert!(home.path(".pseudolife-mcp/update-engine").exists());
    assert!(!home.layout().launcher.exists());
    // An app's address alone proves nothing: it can be an SSH tunnel's.
    let home = Home::new();
    home.install();
    home.change(".claude.json", "bank.example.com", "127.0.0.1");
    home.docker("#!/bin/sh\necho 'cannot connect'; exit 1\n");
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(
        text.contains("cannot tell whether the bank runs here") && text.contains("SSH tunnel"),
        "{text}"
    );
}

/// What may be asked of a Docker that can be another computer's: the names of
/// its containers, and where it is.
#[cfg(unix)]
fn only_looked(home: &Home) {
    for line in home.read("stand-in/things/log").lines() {
        assert!(
            line.starts_with("ps --all --format ") || line.starts_with("context inspect "),
            "{line}"
        );
    }
}

/// The Docker in use can be another computer's, and that bank is not ours to
/// take. Only a socket or a pipe says that it is this computer's.
#[cfg(unix)]
#[test]
fn a_bank_in_the_docker_of_another_computer_stays_whole() {
    let recorded = ".pseudolife-mcp/update-engine/docker-compose.release-accepted.json";
    let another = "works at another address than this computer's own socket or pipe";
    for (endpoint, said) in [
        ("tcp://192.0.2.7:2375", another),
        ("ssh://someone@box.invalid", another),
        // It can be a tunnel.
        ("tcp://127.0.0.1:2375", another),
        ("tcp://localhost:2375", another),
        ("npipe:////box/pipe/docker_engine", another),
        ("", "does not say where it works"),
    ] {
        for installed in [true, false] {
            let home = Home::with_a_bank();
            home.write("stand-in/things/endpoint", endpoint);
            if !installed {
                std::fs::remove_file(home.path(recorded)).unwrap();
            }
            let before = (in_docker(&home), home.files());
            for arguments in [["--yes"], ["--dry-run"]] {
                let (code, text) = home.run(&arguments);
                assert_eq!(code, 2, "{endpoint} {arguments:?}: {text}");
                assert!(
                    text.contains(said) && text.contains("--clients-only"),
                    "{endpoint} {arguments:?}: {text}"
                );
                assert!(before == (in_docker(&home), home.files()), "{text}");
                only_looked(&home);
            }
            // The apps of this computer can still be disconnected.
            let (code, text) = home.run(&["--yes", "--clients-only"]);
            assert_eq!(code, 0, "{endpoint}: {text}");
            assert!(text.contains(said), "{endpoint}: {text}");
            assert_eq!(in_docker(&home), before.0, "{endpoint}");
            assert!(!home.layout().launcher.exists());
            assert_eq!(home.path(recorded).exists(), installed, "{endpoint}");
            assert_eq!(home.read(".pseudolife-mcp/backups/1.dump"), "a backup");
            only_looked(&home);
        }
    }
}

/// A message names the cause in plain words.
#[cfg(unix)]
fn in_plain_words(text: &str) {
    for part in ["someone", "pw1", "192.0.2.1", "docker.sock"] {
        assert!(!text.contains(part), "{part}: {text}");
    }
}

/// The docker program fails from its `$from`th call on with the line in
/// `things/said`.
#[cfg(unix)]
fn failing_docker() -> String {
    DOCKER.replace(
        "case \"$1 $2\" in\n",
        "n=$(($(cat \"$s/calls\" 2>/dev/null || echo 0) + 1)); echo $n > \"$s/calls\"\n[ $n -lt \"$(cat \"$s/from\")\" ] || { cat \"$s/said\" >&2; exit 1; }\ncase \"$1 $2\" in\n",
    )
}

/// What Docker 29.10 prints, and the cause in it.
#[cfg(unix)]
const SAID: [(&str, &str); 4] = [
    (
        "failed to connect to the docker API at tcp://tcp:2375//someone:pw1@192.0.2.1:2375: lookup tcp on 192.0.2.1:53: no such host",
        "failed to connect to the docker API at ...: no such host",
    ),
    (
        "\nFailed to initialize: unable to resolve docker endpoint: invalid bind address format: http://someone:pw1@192.0.2.1:1",
        "invalid bind address format: ...; docker version shows the rest",
    ),
    (
        "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock",
        "permission denied while trying to connect to the docker API at ...",
    ),
    (
        "tcp//someone:pw1@192.0.2.1:2375",
        "docker version shows why",
    ),
];

#[cfg(unix)]
#[test]
fn uninstall_names_the_cause_that_docker_gives() {
    for (said, cause) in SAID {
        // The list of containers, and the question where Docker is.
        for from in ["1", "2"] {
            let home = Home::with_a_bank();
            home.docker(&failing_docker());
            home.write("stand-in/things/said", said);
            home.write("stand-in/things/from", from);
            for (arguments, code) in [
                (&["--dry-run"][..], 2),
                (&["--yes"], 2),
                (&["--dry-run", "--clients-only"], 0),
                (&["--yes", "--clients-only"], 0),
            ] {
                home.write("stand-in/things/calls", "0");
                let (ended, text) = home.run(arguments);
                assert_eq!(ended, code, "{said} {from} {arguments:?}: {text}");
                assert!(text.contains(cause), "{said} {from} {arguments:?}: {text}");
                in_plain_words(&text);
            }
        }
    }
    // No record of a bank, and an app that names this computer's own address.
    let home = Home::new();
    home.install();
    home.change(".claude.json", "bank.example.com", "127.0.0.1");
    home.docker(&failing_docker());
    home.write("stand-in/things/said", SAID[0].0);
    home.write("stand-in/things/from", "1");
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 2, "{text}");
    assert!(text.contains(SAID[0].1), "{text}");
    in_plain_words(&text);
}

/// Docker can go away at any call, and each has words of its own about that.
#[cfg(unix)]
#[test]
fn a_docker_that_goes_away_at_any_call_is_told_in_plain_words() {
    let run = |from: usize| {
        let home = Home::with_a_bank();
        home.docker(&failing_docker());
        home.write("stand-in/things/said", SAID[0].0);
        home.write("stand-in/things/from", &from.to_string());
        let (code, text) = home.run(&["--yes"]);
        let calls: usize = home.read("stand-in/things/calls").trim().parse().unwrap();
        (code, text, calls)
    };
    let (code, text, calls) = run(usize::from(u16::MAX));
    assert_eq!(code, 0, "{text}");
    assert!(calls > 20, "{calls}");
    // Each run is a process of its own, so four can go at a time.
    let some = |first: usize| {
        (first..=calls)
            .step_by(4)
            .filter(|from| {
                let (_, text, _) = run(*from);
                in_plain_words(&text);
                text.contains(SAID[0].1)
            })
            .count()
    };
    let named: usize = std::thread::scope(|scope| {
        let all: Vec<_> = (1..=4)
            .map(|first| scope.spawn(move || some(first)))
            .collect();
        all.into_iter().map(|part| part.join().unwrap()).sum()
    });
    assert!(named > calls / 2, "{named} of {calls}");
}

/// Docker at another address is refused, and the message says why.
#[cfg(unix)]
#[test]
fn a_docker_at_another_address_is_told_in_plain_words() {
    for endpoint in [
        "tcp://tcp:2375//someone:pw1@192.0.2.1:2375",
        "ssh://someone:pw1@192.0.2.1",
        "tcp//someone:pw1@192.0.2.1:2375",
    ] {
        let home = Home::with_a_bank();
        home.write("stand-in/things/endpoint", endpoint);
        for (arguments, code) in [
            (&["--dry-run"][..], 2),
            (&["--yes"], 2),
            (&["--dry-run", "--clients-only"], 0),
            (&["--yes", "--clients-only"], 0),
        ] {
            let (ended, text) = home.run(arguments);
            assert_eq!(ended, code, "{endpoint} {arguments:?}: {text}");
            assert!(
                text.contains("works at another address than this computer's own socket or pipe"),
                "{endpoint} {arguments:?}: {text}"
            );
            in_plain_words(&text);
        }
    }
}

/// Why PostgreSQL did not let the command in: its known reasons and the two
/// states of its container are named.
#[cfg(unix)]
#[test]
fn a_bank_that_does_not_open_is_told_in_plain_words() {
    let failed = "psql: error: connection to server at \"192.0.2.1\", port 5432 failed: ";
    for (said, state, cause) in [
        (
            format!("{failed}FATAL:  password authentication failed for user \"someone\""),
            "",
            "(password authentication failed)",
        ),
        (
            format!("{failed}FATAL:  the database system is shutting down"),
            "",
            "(the database system is shutting down)",
        ),
        (
            format!("{failed}someone:pw1"),
            "",
            "(docker logs pseudolife-mcp-postgres shows why)",
        ),
        (
            "Error response from daemon: Container 192.0.2.1 is restarting".into(),
            "Restarting",
            "(its container is restarting)",
        ),
        (
            "Error response from daemon: container someone is paused".into(),
            "Paused",
            "(its container is paused)",
        ),
        (SAID[0].0.into(), "", SAID[0].1),
    ] {
        let home = Home::with_a_bank();
        home.write("stand-in/things/said", &said);
        if !state.is_empty() {
            home.change(
                "stand-in/things/c/pseudolife-mcp-postgres",
                "\"Running\":true",
                &format!("\"Running\":true,\"{state}\":true"),
            );
        }
        home.docker(&DOCKER.replace(
            "\"exec -e\") ",
            "\"exec -e\") cat \"$s/said\" >&2; exit 2; ",
        ));
        refuses_what_is_in_docker(&home, cause);
        in_plain_words(&home.run(&["--dry-run"]).1);
    }
}

/// An answer with an error is none, whatever it says.
#[cfg(unix)]
#[test]
fn a_docker_that_fails_to_say_where_it_is_stops_it_first() {
    let home = Home::with_a_bank();
    home.docker(&DOCKER.replace(
        "\"context inspect\") ",
        "\"context inspect\") echo unix:///var/run/docker.sock; exit 1; ",
    ));
    refuses_what_is_in_docker(&home, "does not say where it works");
}

/// The question can wait for long. Docker is asked again before the last
/// backup, which is the first thing to be done with the bank.
#[cfg(unix)]
#[test]
fn a_docker_that_was_switched_after_the_list_gets_no_backup() {
    let home = Home::with_a_bank();
    home.docker(&DOCKER.replace(
        "\"context inspect\") ",
        "\"context inspect\") [ ! -e \"$s/asked\" ] || { echo tcp://192.0.2.7:2375; exit 0; }; touch \"$s/asked\"; ",
    ));
    refuses_what_is_in_docker(&home, "can be another computer's");
    assert!(!home.read("stand-in/things/log").contains("last-backup"));
}

/// The notes of an earlier run say that there was a bank here. When Docker
/// does not answer, nobody has asked yet whose Docker it is.
#[cfg(unix)]
#[test]
fn a_docker_that_does_not_answer_beside_notes_stops_it_first() {
    let home = Home::with_a_bank();
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    home.install();
    home.write("stand-in/things/endpoint", "tcp://192.0.2.7:2375");
    // Only the first call of a run fails.
    home.docker(&DOCKER.replace(
        "case \"$1 $2\" in\n",
        "case \"$*\" in \"ps --all --format\"*) echo no answer >&2; exit 1 ;; esac\ncase \"$1 $2\" in\n",
    ));
    home.write("stand-in/things/log", "");
    refuses_what_is_in_docker(&home, "Start Docker and run this again");
    only_looked(&home);
}

/// A client whose Docker works elsewhere, with no bank in it, has nothing to
/// do with that.
#[cfg(unix)]
#[test]
fn a_docker_elsewhere_without_a_bank_stops_nothing() {
    let home = Home::new();
    home.install();
    home.docker(DOCKER);
    for kind in ["c", "h", "k", "n", "i", "v", "t"] {
        std::fs::create_dir_all(home.path("stand-in/things").join(kind)).unwrap();
    }
    home.write("stand-in/things/endpoint", "tcp://192.0.2.7:2375");
    let (code, text) = home.run(&["--yes"]);
    assert_eq!(code, 0, "{text}");
    assert!(!home.layout().launcher.exists());
    only_looked(&home);
}

/// Where this computer has a bank by its records, or by the notes of an
/// earlier run, another computer's Docker does not prove that it is gone.
#[cfg(unix)]
#[test]
fn a_docker_elsewhere_does_not_prove_that_the_bank_is_gone() {
    for noted in [false, true] {
        let home = Home::with_a_bank();
        if noted {
            let (code, text) = home.run(&["--yes"]);
            assert_eq!(code, 0, "{text}");
            home.install();
        }
        for kind in ["c", "h", "k"] {
            for name in home.things(kind) {
                std::fs::remove_file(home.path("stand-in/things").join(kind).join(name)).unwrap();
            }
        }
        home.write("stand-in/things/endpoint", "tcp://192.0.2.7:2375");
        home.write("stand-in/things/log", "");
        let before = (in_docker(&home), home.files());
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 2, "{noted}: {text}");
        assert!(text.contains("can be another computer's"), "{text}");
        assert!(before == (in_docker(&home), home.files()), "{text}");
        only_looked(&home);
    }
}

/// Every usual Docker of a computer's own is one, whatever its socket is
/// called; in most of them it runs in a virtual machine.
#[cfg(unix)]
#[test]
fn a_bank_in_any_docker_of_this_computer_goes() {
    for endpoint in [
        // Docker Desktop: Windows with its default context and its own, Mac,
        // Linux.
        "npipe:////./pipe/docker_engine",
        "npipe:////./pipe/dockerDesktopLinuxEngine",
        "unix:///Users/someone/.docker/run/docker.sock",
        "unix:///home/someone/.docker/desktop/docker.sock",
        // Rootless, Colima, OrbStack.
        "unix:///run/user/1000/docker.sock",
        "unix:///Users/someone/.colima/default/docker.sock",
        "unix:///Users/someone/.orbstack/run/docker.sock",
        // WSL, with an engine of its own and with Docker Desktop's.
        "unix:///var/run/docker.sock",
        "unix:///mnt/wsl/docker-desktop/shared-sockets/guest-services/docker.proxy.sock",
        // What a Windows program prints.
        "npipe:////./pipe/docker_engine\r\n",
    ] {
        let home = Home::with_a_bank();
        home.write("stand-in/things/endpoint", endpoint);
        let (code, text) = home.run(&["--yes"]);
        assert_eq!(code, 0, "{endpoint}: {text}");
        home.keeps_its_memory(&text);
    }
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
        text.contains("requires Pseudolife's program. Take the setting mcp_servers."),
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
    let folder = format!("what is left of it yourself: {}\n", current.path.display());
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
