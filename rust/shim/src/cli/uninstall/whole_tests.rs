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
            .env(WINDOWS, "not asked")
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
        child.envs(variables.iter().copied());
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
    for name in ["embedded_pg", "downloads"] {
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
    assert_eq!(left, ["downloads", "embedded_pg"], "{text}");
    assert!(!home.path(".pseudolife-mcp").exists(), "{text}");
    assert!(text.contains("except for the program"), "{text}");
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
        // The stack is down; what keeps its volumes is still there.
        (
            "case \"$*\" in *keeps-volumes*) printf 'pseudolife-mcp-keep-volumes\\tpseudolife-mcp\\t\\tKeeps\\n';; esac",
            "runs a memory bank of its own",
            "the container(s) pseudolife-mcp-keep-volumes, their",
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
        let runs = docker.contains("printf");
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
