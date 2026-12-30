//! `installer app-logins`, the step that `update` and the installers end
//! with, as the real client runs it: every app of a throwaway home, two banks
//! that write down each token they are sent, and a stand-in Docker. The two
//! banks show the same fingerprint, as a restored copy of a bank does.
mod common;
mod native_binary_fixture;

use common::cli::cleared_command;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};

const PRINT: &str = "00112233445566aa";
const URL_KEY: &str = "PSEUDOLIFE_MCP_DAEMON_URL";
const FILE_KEY: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";

/// A bank that accepts some tokens, each under its own name.
struct Bank {
    url: String,
    port: u16,
    seen: Arc<Mutex<BTreeSet<String>>>,
    requests: Arc<Mutex<Vec<String>>>,
    /// Whom the next pairing code is for, and who was paired, with the
    /// SHA-256 of the token.
    invited: Arc<Mutex<String>>,
    paired: Arc<Mutex<Vec<(String, String)>>>,
}

fn sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn bank(tokens: &'static [(&'static str, &'static str)]) -> Bank {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(BTreeSet::new()));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (record, paths) = (Arc::clone(&seen), Arc::clone(&requests));
    let invited = Arc::new(Mutex::new(String::new()));
    let paired = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let (guest, known) = (Arc::clone(&invited), Arc::clone(&paired));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
            let (mut length, mut token) = (0, None);
            loop {
                let mut header = String::new();
                if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap_or((&header, ""));
                match name.to_ascii_lowercase().as_str() {
                    "content-length" => length = value.trim().parse().unwrap_or(0),
                    "authorization" => {
                        token = value.trim().strip_prefix("Bearer ").map(str::to_owned);
                    }
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            paths.lock().unwrap().push(path.clone());
            let name = token.and_then(|token| {
                record.lock().unwrap().insert(token.clone());
                let given = tokens.iter().find(|(held, _)| *held == token);
                let hash = sha256(&token);
                let known = known.lock().unwrap();
                let paired = known.iter().find(|(_, held)| *held == hash);
                given
                    .map(|(_, name)| (*name).to_owned())
                    .or_else(|| paired.map(|(name, _)| name.clone()))
            });
            let (status, body) = match (path.as_str(), name) {
                ("/health", _) => (
                    200,
                    json!({"status": "ok", "auth": true, "bank": PRINT, "ready": true, "pending": [],
                           "version": "1.0.0", "schema": 57}),
                ),
                // As the bank does it: a name has one token, the last one.
                ("/api/pair", _) => {
                    let body: Value = serde_json::from_slice(&body).unwrap();
                    let name = guest.lock().unwrap().clone();
                    let mut known = known.lock().unwrap();
                    known.retain(|(held, _)| *held != name);
                    known.push((name.clone(), body["token_sha256"].as_str().unwrap().into()));
                    (200, json!({"principal": name, "tier": null, "bank": PRINT}))
                }
                (_, None) => (401, json!({"error": "unauthorized"})),
                ("/api/episodes?limit=1", _) => (200, json!({"episodes": []})),
                ("/api/facts?limit=1", _) => (200, json!({"entries": []})),
                ("/api/coordination/context", Some(name)) => {
                    (200, json!({"bank_id": "b", "principal": name}))
                }
                ("/api/hook/coordination-start", _) => (200, json!({})),
                _ => (404, json!({"error": "not_found"})),
            };
            let body = body.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\nx-pl-board: on\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Bank {
        url: format!("http://127.0.0.1:{port}"),
        port,
        seen,
        requests,
        invited,
        paired,
    }
}

impl Bank {
    fn saw(&self) -> BTreeSet<String> {
        self.seen.lock().unwrap().clone()
    }
    fn forget(&self) {
        self.seen.lock().unwrap().clear();
        self.requests.lock().unwrap().clear();
    }
}

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
        let temp = PathBuf::from(temp.to_str().unwrap().trim_start_matches(r"\\?\"));
        let path = temp.join(format!("app-logins-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(path.join("cwd")).unwrap();
        Self(path)
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn desktop(&self) -> PathBuf {
        self.at(if cfg!(windows) {
            "AppData/Roaming/Claude/claude_desktop_config.json"
        } else if cfg!(target_os = "macos") {
            "Library/Application Support/Claude/claude_desktop_config.json"
        } else {
            ".config/Claude/claude_desktop_config.json"
        })
    }
    /// The real client, with every folder it looks at inside this home.
    fn client(&self, arguments: &[&str], stdin: &str) -> Output {
        self.client_with(arguments, stdin, &[])
    }
    fn client_with(&self, arguments: &[&str], stdin: &str, more: &[(&str, &str)]) -> Output {
        let mut command = cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")));
        command
            .current_dir(self.at("cwd"))
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("APPDATA", self.at("AppData/Roaming"))
            .env("LOCALAPPDATA", self.at("AppData/Local"))
            .env("XDG_CONFIG_HOME", self.at(".config"))
            .env("XDG_DATA_HOME", self.at(".local/share"))
            .env("CODEX_HOME", self.at(".codex"))
            .envs(common::docker::environment(&self.0))
            .envs(more.iter().copied())
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    /// The step's lines.
    fn settle(&self) -> Vec<String> {
        let output = self.client(&["installer", "app-logins"], "");
        assert!(output.status.success(), "{output:?}");
        let mut lines: Vec<String> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    }
    /// A private file, written by the client itself.
    fn token(&self, path: &Path, token: &str) {
        let _ = fs::remove_file(path);
        let output = self.client(
            &[
                "installer",
                "credentials",
                "write-token-file",
                "--path",
                path.to_str().unwrap(),
            ],
            token,
        );
        assert!(output.status.success(), "{output:?}");
    }
    fn json(&self, path: &Path, data: Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec_pretty(&data).unwrap()).unwrap();
    }
    /// Docker with this computer's bank at `port`.
    fn docker(&self, port: u16) {
        common::docker::stand_in(&self.0, port, Some(PRINT));
    }
    /// The same, with a bank that says nothing yet.
    fn docker_starting(&self, port: u16) {
        common::docker::stand_in(&self.0, port, None);
    }
    /// Docker that has no answer about a container, for this `reason`. As
    /// Docker 29.9.3 says it: `[]` on stdout, or an empty line for `inspect
    /// -f`, whatever the reason is, and the reason on stderr.
    fn docker_without_answer(&self, reason: &str) {
        self.docker(0);
        fs::write(self.at("docker/inspect.reason"), format!("{reason}\n")).unwrap();
    }
    /// This client as an installed one, which a schedule needs: a runtime of
    /// its own behind the launcher.
    fn install(&self, around: &[(&str, &str)]) {
        let version = env!("CARGO_PKG_VERSION");
        let name = format!(
            "pseudolife-mcp-{version}-{}-unknown-linux-gnu.tar.gz",
            std::env::consts::ARCH
        );
        let folder = self.at("release");
        fs::create_dir_all(&folder).unwrap();
        let archive = folder.join(&name);
        let fast = flate2::Compression::fast();
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), fast));
        // Whole, and not with the holes that a linker leaves.
        let client = native_binary_fixture::installable(
            Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")),
            &folder,
        );
        let client = fs::read(client).unwrap();
        let mut header = tar::Header::new_gnu();
        header.set_size(client.len() as u64);
        header.set_mode(0o755);
        tar.append_data(&mut header, "pseudolife-mcp", &client[..])
            .unwrap();
        fs::write(&archive, tar.into_inner().unwrap().finish().unwrap()).unwrap();
        let sum = {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(fs::read(&archive).unwrap());
            digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let sums = folder.join("SHA256SUMS");
        fs::write(&sums, format!("{sum}  {name}\n")).unwrap();
        let output = self.client_with(
            &[
                "runtime",
                "install",
                "--archive",
                archive.to_str().unwrap(),
                "--sha256sums",
                sums.to_str().unwrap(),
                "--version",
                version,
                "--json",
            ],
            "",
            around,
        );
        assert!(output.status.success(), "{output:?}");
    }
    /// `systemctl --user`, as far as the client asks it: everything is loaded.
    fn systemctl(&self) {
        let bin = self.at("bin");
        fs::create_dir_all(&bin).unwrap();
        let text = r#"#!/bin/sh
case " $* " in
*" show "*)
    for unit; do :; done
    printf 'NeedDaemonReload=no\nFragmentPath=%s\nDropInPaths=\n' "$XDG_CONFIG_HOME/systemd/user/$unit" ;;
esac
exit 0
"#;
        let written = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s' \"$2\" > \"$1\" && chmod 700 \"$1\"",
                "sh",
            ])
            .arg(bin.join("systemctl"))
            .arg(text)
            .status()
            .unwrap();
        assert!(written.success());
    }
    /// The entry whose variables lie at `way` in a file.
    fn env(&self, path: &Path, way: &str) -> Value {
        let data: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        data.pointer(way).unwrap().clone()
    }
    /// What a session that starts with this address and file gets from its bank.
    fn session(&self, url: &str, file: &str) -> String {
        let output = self.client(
            &[
                "installer",
                "credentials",
                "board",
                "--daemon-url",
                url,
                "--token-file",
                file,
            ],
            "",
        );
        String::from_utf8(output.stdout).unwrap()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const CLAUDE: &str = "/mcpServers/pseudolife-memory/env";
const PROJECT: &str = "/projects/~1work/mcpServers/pseudolife-memory/env";

fn server(env: Value) -> Value {
    json!({"command": "pseudolife-mcp", "args": [], "env": env})
}

#[test]
fn every_apps_login_moves_into_the_folder_of_its_bank() {
    let home = Home::new();
    let own = bank(&[("l-claude", "claude-code"), ("l-all", "default")]);
    let far = bank(&[
        ("f-claude", "claude-code"),
        ("f-desktop", "claude-desktop"),
        ("f-codex", "codex"),
    ]);
    home.docker(own.port);
    let earlier = home.at(".pseudolife-mcp");
    // Claude Code: its user entry and its hooks belong to the far bank and
    // lost their login; a copy was kept. A project uses this computer's bank.
    let claude = earlier.join("claude-code.token");
    home.token(&claude, "l-claude");
    let kept = "claude-code.token.bak-pseudolife-00000000000000000000000000000001";
    home.token(&earlier.join(kept), "f-claude");
    let lost = json!({URL_KEY: far.url, FILE_KEY: claude});
    let mut data = json!({"numStartups": 7,
        "mcpServers": {"pseudolife-memory": server(lost.clone())}});
    data["projects"]["/work"]["mcpServers"]["pseudolife-memory"] =
        server(json!({URL_KEY: own.url, FILE_KEY: claude}));
    home.json(&home.at(".claude.json"), data);
    home.json(&home.at(".claude/settings.json"), json!({"env": lost}));
    // Claude Desktop and Codex's hooks work at the far bank.
    let desktop = earlier.join("claude-desktop.token");
    home.token(&desktop, "f-desktop");
    home.json(
        &home.desktop(),
        json!({"mcpServers": {"pseudolife-desktop":
            server(json!({URL_KEY: far.url, FILE_KEY: desktop}))}}),
    );
    // Gemini CLI works here, and Antigravity's token is a former one.
    let gemini = earlier.join("gemini.token");
    home.token(&gemini, "l-all");
    home.json(
        &home.at(".gemini/settings.json"),
        json!({"mcpServers": {"pseudolife-memory":
            server(json!({URL_KEY: own.url, FILE_KEY: gemini}))}}),
    );
    let antigravity = earlier.join("antigravity-local.0.token");
    home.token(&antigravity, "l-former");
    home.json(
        &home.at(".gemini/config/mcp_config.json"),
        json!({"mcpServers": {"pseudolife-memory":
            server(json!({URL_KEY: own.url, FILE_KEY: antigravity}))}}),
    );

    let lines = home.settle();
    let (own_at, far_at) = (&own.url, &far.url);
    assert_eq!(
        lines,
        [
            format!(
                "Claude Code (project /work): its login for {own_at} is now in the folder of that bank"
            ),
            format!(
                "Claude Code: it has its earlier login for {far_at} back, as \"claude-code\". Restart it"
            ),
            format!("Claude Desktop: its login for {far_at} is now in the folder of that bank"),
            format!("Gemini CLI: its login for {own_at} is now in the folder of that bank"),
            format!(
                "Google Antigravity: it has the present login of this computer's bank at {own_at}. Restart it"
            ),
        ]
    );
    // Each bank saw its own tokens only.
    assert!(
        far.saw().iter().all(|token| token.starts_with("f-")),
        "{:?}",
        far.saw()
    );
    assert!(
        own.saw().iter().all(|token| token.starts_with("l-")),
        "{:?}",
        own.saw()
    );
    for (path, way, url) in [
        (home.at(".claude.json"), CLAUDE, far_at),
        (home.at(".claude.json"), PROJECT, own_at),
        (home.at(".claude/settings.json"), "/env", far_at),
        (home.desktop(), "/mcpServers/pseudolife-desktop/env", far_at),
        (home.at(".gemini/settings.json"), CLAUDE, own_at),
        (home.at(".gemini/config/mcp_config.json"), CLAUDE, own_at),
    ] {
        let env = home.env(&path, way);
        assert_eq!(env[URL_KEY], url.as_str(), "{path:?} {way}");
        let file = env[FILE_KEY].as_str().unwrap();
        assert!(
            Path::new(file).starts_with(earlier.join("banks")),
            "{path:?} {way}: {file}"
        );
        let answer = home.session(url, file);
        assert!(answer.starts_with("on"), "{path:?} {way}: {answer}");
    }
    // The rest of Claude Code's file, and every earlier token file, is as it was.
    let data: Value = serde_json::from_slice(&fs::read(home.at(".claude.json")).unwrap()).unwrap();
    assert_eq!(data["numStartups"], 7);
    for (file, token) in [
        (&claude, "l-claude"),
        (&desktop, "f-desktop"),
        (&gemini, "l-all"),
        (&antigravity, "l-former"),
    ] {
        assert_eq!(fs::read_to_string(file).unwrap(), token);
    }
    // A second run has nothing to say, and asks the far bank nothing.
    own.forget();
    far.forget();
    assert_eq!(home.settle(), [""; 0]);
    assert!(far.requests.lock().unwrap().is_empty());
}

/// Gemini CLI reads the file in the home folder when it starts without
/// `GEMINI_CLI_HOME`, so the logins of both files are looked after.
#[test]
fn both_settings_files_of_gemini_are_looked_after() {
    let home = Home::new();
    let own = bank(&[("l-one", "gemini"), ("l-two", "gemini")]);
    home.docker(own.port);
    let files = [
        home.at(".gemini/settings.json"),
        home.at("other/.gemini/settings.json"),
    ];
    for (file, token) in files.iter().zip(["l-one", "l-two"]) {
        let login = home.at(".pseudolife-mcp").join(format!("{token}.token"));
        fs::create_dir_all(login.parent().unwrap()).unwrap();
        home.token(&login, token);
        home.json(
            file,
            json!({"mcpServers": {"pseudolife-memory":
                server(json!({URL_KEY: own.url, FILE_KEY: login}))}}),
        );
    }
    let other = home.at("other");
    let other = [("GEMINI_CLI_HOME", other.to_str().unwrap())];
    let output = home.client_with(&["installer", "app-logins"], "", &other);
    assert!(output.status.success(), "{output:?}");
    for file in &files {
        let login = home.env(file, CLAUDE)[FILE_KEY]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            Path::new(&login).starts_with(home.at(".pseudolife-mcp/banks")),
            "{file:?}: {login} {output:?}"
        );
    }
}

/// The installers' own steps: a new entry gets this computer's address and
/// login together, and one that has a bank already gets neither half.
#[test]
fn an_installer_gives_an_entry_both_halves_or_neither() {
    const HERE: &str = "http://127.0.0.1:8765";
    const FAR: &str = "https://bank.example.com:8765";
    let home = Home::new();
    home.docker_starting(8765);
    let token = [
        ("PSEUDOLIFE_INSTALLER_TOKEN", "l-all"),
        ("PSEUDOLIFE_INSTALLER_TOKENS", "l-claude:claude-code"),
    ];
    let step = |arguments: &[&str]| -> Value {
        let output = home.client_with(arguments, "", &token);
        let out = String::from_utf8(output.stdout).unwrap();
        assert!(!out.contains("l-all") && !out.contains("l-claude"), "{out}");
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("{arguments:?}: {out}"))
    };
    let login = |app: &str| {
        let words = ["installer", "credentials", "bank-login", "--principal", app];
        let report = step(&[&words[..], &["--daemon-url", HERE]].concat());
        assert_eq!(report["status"], "ready", "{report}");
        report["path"].as_str().unwrap().to_owned()
    };
    let claude = login("claude-code");
    assert_eq!(login("claude-code"), claude, "a second run keeps it");
    for (file, held) in [(&claude, "l-claude"), (&login("gemini"), "l-all")] {
        let file = Path::new(file);
        assert_eq!(fs::read_to_string(file).unwrap(), held);
        let address = file.with_file_name("pseudolife-bank-address");
        assert_eq!(fs::read_to_string(address).unwrap(), format!("{HERE}\n"));
    }

    // An address that is not the container's does not get its token.
    let words = [
        "installer",
        "credentials",
        "bank-login",
        "--principal",
        "gemini",
    ];
    let report = step(&[&words[..], &["--daemon-url", "http://bank.invalid:8765"]].concat());
    assert_eq!(report["status"], "failed", "{report}");
    let words = ["installer", "credentials", "board", "--daemon-url"];
    let output = home.client_with(
        &[&words[..], &["http://bank.invalid:8765"]].concat(),
        "",
        &token,
    );
    let line = String::from_utf8(output.stdout).unwrap();
    assert!(line.contains(&format!("bank is at {HERE}")), "{line}");
    let stored = fs::read_dir(home.at(".pseudolife-mcp/banks")).unwrap();
    assert_eq!(stored.count(), 1);

    // Claude Code's entry and its hooks' settings.
    let entry = home.at(".claude.json");
    let settings = home.at(".claude/settings.json");
    let file_set = format!("{FILE_KEY}={claude}");
    let url_set = format!("{URL_KEY}={HERE}");
    for (held, pair) in [
        (json!({}), (json!(HERE), json!(claude))),
        (
            json!({URL_KEY: "HTTP://127.0.0.1:8765/"}),
            (json!("HTTP://127.0.0.1:8765/"), json!(claude)),
        ),
        (json!({URL_KEY: FAR}), (json!(FAR), Value::Null)),
        (
            json!({FILE_KEY: "/own.token"}),
            (Value::Null, json!("/own.token")),
        ),
    ] {
        home.json(
            &entry,
            json!({"mcpServers": {"pseudolife-memory": server(held.clone())}}),
        );
        step(&[
            "installer",
            "credentials",
            "registration-env",
            "--config",
            entry.to_str().unwrap(),
            "--set",
            &file_set,
            "--set",
            &url_set,
            "--set",
            "PSEUDOLIFE_AGENT_STATE_DIR=/state",
        ]);
        let now = home.env(&entry, CLAUDE);
        assert_eq!(
            (now[URL_KEY].clone(), now[FILE_KEY].clone()),
            pair,
            "{held}"
        );
        assert_eq!(now["PSEUDOLIFE_AGENT_STATE_DIR"], "/state");

        home.json(&settings, json!({"env": held}));
        let report = step(&[
            "installer",
            "credentials",
            "claude-settings-env",
            "--settings",
            settings.to_str().unwrap(),
            "--token-file",
            &claude,
            "--daemon-url",
            HERE,
        ]);
        let now = home.env(&settings, "/env");
        if pair.1 == json!(claude) {
            assert_eq!(now[FILE_KEY], claude, "{report}");
        } else {
            assert_eq!((now, &report["status"]), (held, &json!("kept")));
        }
    }

    // Claude Desktop.
    let register = || {
        let output = home.client_with(
            &[
                "installer",
                "claude-desktop",
                "--command",
                env!("CARGO_BIN_EXE_pseudolife-stdio"),
                "--writer-id",
                "claude-desktop",
                "--daemon-url",
                HERE,
                "--own-bank",
                "--config",
                home.desktop().to_str().unwrap(),
            ],
            "",
            &token,
        );
        let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        assert!(output.status.success(), "{text}");
        assert!(!text.contains("l-all"), "{text}");
        text
    };
    const DESKTOP: &str = "/mcpServers/pseudolife-desktop/env";
    fs::create_dir_all(home.desktop().parent().unwrap()).unwrap();
    register();
    let now = home.env(&home.desktop(), DESKTOP);
    let file = now[FILE_KEY].as_str().unwrap();
    assert_eq!(now[URL_KEY], HERE);
    assert_eq!(Path::new(file).parent(), Path::new(&claude).parent());
    assert_eq!(fs::read_to_string(file).unwrap(), "l-all");
    let far = json!({URL_KEY: FAR, FILE_KEY: "/far.token"});
    home.json(
        &home.desktop(),
        json!({"mcpServers": {"pseudolife-desktop": server(far.clone())}}),
    );
    let text = register();
    let now = home.env(&home.desktop(), DESKTOP);
    assert_eq!(
        (&now[URL_KEY], &now[FILE_KEY]),
        (&far[URL_KEY], &far[FILE_KEY])
    );
    assert!(
        text.contains(&format!("stays connected to {FAR}")),
        "{text}"
    );
}

/// A path a person typed for a new token file, in the folder of another
/// address: refused before a request, a prompt's answer or a file.
#[test]
fn a_typed_path_in_the_folder_of_another_address_is_refused_first() {
    let home = Home::new();
    let bank = bank(&[]);
    let folder = home.at(".pseudolife-mcp/banks/other");
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("pseudolife-bank-address"),
        "https://bank.example.com:8765\n",
    )
    .unwrap();
    let file = folder.join("typed.token");
    let typed = file.to_str().unwrap();
    let data = json!({"mcpServers": {"pseudolife-memory": server(json!({URL_KEY: bank.url}))}});
    home.json(&home.at(".claude.json"), data);
    let before = fs::read(home.at(".claude.json")).unwrap();
    for (arguments, stdin) in [
        (
            vec!["pair", &bank.url, "ABCD-EFGH-JKMN", "--token-file", typed],
            "",
        ),
        (
            vec![
                "connect",
                &bank.url,
                "--read-token",
                "--token-file",
                typed,
                "--yes",
            ],
            "synthetic",
        ),
        (
            vec![
                "connect",
                &bank.url,
                "--code",
                "ABCD-EFGH-JKMN",
                "--token-file",
                typed,
                "--yes",
            ],
            "",
        ),
        (
            vec![
                "installer",
                "credentials",
                "write-token-file",
                "--path",
                typed,
                "--daemon-url",
                &bank.url,
            ],
            "synthetic",
        ),
    ] {
        let output = home.client(&arguments, stdin);
        let text = [output.stdout, output.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        assert!(!output.status.success(), "{arguments:?}: {text}");
        assert!(
            text.contains("for the logins of https://bank.example.com:8765"),
            "{arguments:?}: {text}"
        );
        assert!(!file.exists(), "{arguments:?}");
        assert!(bank.requests.lock().unwrap().is_empty(), "{arguments:?}");
        assert_eq!(fs::read(home.at(".claude.json")).unwrap(), before);
    }
}

/// An app that was paired under a name of its own keeps that login when an
/// installer runs again; only one that the bank refuses is replaced.
#[test]
fn an_installer_run_again_keeps_a_login_that_works() {
    let here = bank(&[("p-laptop", "laptop"), ("l-all", "default")]);
    let home = Home::new();
    home.docker(here.port);
    let step = |url: &str, token: &str| -> (PathBuf, String) {
        let output = home.client_with(
            &[
                "installer",
                "credentials",
                "bank-login",
                "--principal",
                "gemini",
                "--daemon-url",
                url,
            ],
            "",
            &[("PSEUDOLIFE_INSTALLER_TOKEN", token)],
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let file = PathBuf::from(
            report["path"]
                .as_str()
                .unwrap_or_else(|| panic!("{report}")),
        );
        let held = fs::read_to_string(&file).unwrap();
        (file, held)
    };
    let (file, held) = step(&here.url, "p-laptop");
    assert_eq!(held, "p-laptop");
    // As the first run left it: the app's entry names that file.
    home.json(
        &home.at(".gemini/settings.json"),
        json!({"mcpServers": {"pseudolife-memory":
            server(json!({URL_KEY: here.url, FILE_KEY: file}))}}),
    );
    assert_eq!(step(&here.url, "l-all"), (file.clone(), "p-laptop".into()));
    // Refused: the bank's present token takes its place.
    home.token(&file, "p-former");
    assert_eq!(step(&here.url, "l-all"), (file.clone(), "l-all".into()));
    // No answer is no refusal.
    let silent = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        home.docker_starting(address.port());
        format!("http://{address}")
    };
    let (file, _) = step(&silent, "p-laptop");
    assert_eq!(step(&silent, "l-all"), (file, "p-laptop".into()));

    // Claude Desktop's step refuses a typed file in another bank's folder
    // before it writes one there.
    let typed = home.at(".pseudolife-mcp/banks").join(
        fs::read_dir(home.at(".pseudolife-mcp/banks"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name(),
    );
    let typed = typed.join("typed.token");
    for option in ["--token-file", "--default-token-file"] {
        let output = desktop_step(
            &home,
            "http://127.0.0.1:1",
            &[
                option,
                typed.to_str().unwrap(),
                "--token-from-env",
                "PSEUDOLIFE_INSTALLER_TOKEN",
            ],
        );
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            !output.status.success() && said.contains("lies in the folder for the logins of"),
            "{option}: {said}"
        );
        assert!(!typed.exists(), "{option}");
    }
}

/// No entry names the login in the bank's folder any more. An installer that
/// registers the app again uses it under the app's own name. Under another one
/// it stays for whoever has that name now, and the app gets this computer's
/// token in a file beside it.
#[test]
fn an_installer_does_not_share_a_login_between_apps() {
    let here = bank(&[
        ("g-laptop", "laptop"),
        ("c-laptop", "laptop"),
        ("g-own", "gemini"),
        ("c-own", "claude-code"),
        ("l-all", "default"),
    ]);
    for (held, theirs, then) in [
        ("g-laptop", "c-laptop", "l-all"),
        ("g-own", "c-own", "g-own"),
        // Claude Code has Gemini's own login.
        ("g-own", "g-own", "l-all"),
    ] {
        let home = Home::new();
        home.docker(here.port);
        let claude = home.at(".pseudolife-mcp/claude-code.token");
        home.token(&claude, theirs);
        home.json(
            &home.at(".claude.json"),
            json!({"mcpServers": {"pseudolife-memory":
                server(json!({URL_KEY: here.url, FILE_KEY: claude}))}}),
        );
        let step = |token: &str| -> PathBuf {
            let words = [
                "installer",
                "credentials",
                "bank-login",
                "--principal",
                "gemini",
            ];
            let output = home.client_with(
                &[&words[..], &["--daemon-url", &here.url]].concat(),
                "",
                &[("PSEUDOLIFE_INSTALLER_TOKEN", token)],
            );
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            PathBuf::from(
                report["path"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{report}")),
            )
        };
        let first = step(held);
        let second = step("l-all");
        assert_eq!(fs::read_to_string(&second).unwrap(), then, "{held}");
        assert_eq!(fs::read_to_string(&first).unwrap(), held);
        assert_eq!(first == second, held == then);
        assert_eq!(step("l-all"), second, "a third run changes nothing");
    }
}

/// The installer's last look at the daemon it started goes to the port that
/// the container publishes, and so does the token of its authenticated read.
#[test]
fn an_installed_daemon_is_accepted_at_the_port_docker_publishes() {
    let own = bank(&[("l-all", "default")]);
    let home = Home::new();
    home.docker(own.port);
    let labels = json!({"org.pseudolife.engine": "rust", "org.pseudolife.activation": "a1",
                        "org.pseudolife.release": "1.0.0"});
    for (call, answer) in [
        ("labels", labels.to_string()),
        ("env", json!(["PSEUDOLIFE_MCP_TOKEN=l-all"]).to_string()),
        ("run", "57".into()),
    ] {
        fs::write(home.at("docker").join(call), format!("{answer}\n")).unwrap();
    }
    let selection = home.at(".pseudolife-mcp/update-engine");
    fs::create_dir_all(&selection).unwrap();
    let mut overlay =
        String::from("services:\n  pseudolife-mcp:\n    image: \"i:1\"\n    labels:\n");
    for (key, value) in labels.as_object().unwrap() {
        overlay += &format!("      \"{key}\": {value}\n");
    }
    fs::write(
        selection.join("docker-compose.engine-installer.yml"),
        overlay,
    )
    .unwrap();
    // The installers wait for its health there first.
    let output = home.client(&["installer", "published-address"], "");
    assert_eq!(output.stdout, format!("{}\n", own.url).as_bytes());
    let output = home.client(&["installer", "engine", "accept"], "");
    assert_eq!(output.stdout, b"accepted\n", "{output:?}");
    assert_eq!(own.saw(), BTreeSet::from(["l-all".to_owned()]));
    home.docker_without_answer("Cannot connect to the Docker daemon");
    let output = home.client(&["installer", "published-address"], "");
    assert_eq!(
        (output.status.code(), &output.stdout[..]),
        (Some(1), &b""[..])
    );
}

/// The address that the container publishes gets the token, also while nothing
/// answers there. Another one gets nothing, and an entry that is there stays as
/// it is.
#[test]
fn an_installer_uses_this_computers_token_at_the_containers_address_only() {
    let own = bank(&[("l-all", "default")]);
    let copy = bank(&[("l-all", "default")]);
    let home = Home::new();
    fs::create_dir_all(home.desktop().parent().unwrap()).unwrap();
    let typed = home.at("typed.token");
    let step = |what: &str, url: &str| -> (bool, String) {
        let output = match what {
            "desktop" => desktop_step(&home, url, &["--own-bank"]),
            "desktop, typed file" => desktop_step(
                &home,
                url,
                &[
                    "--default-token-file",
                    typed.to_str().unwrap(),
                    "--token-from-env",
                    "PSEUDOLIFE_INSTALLER_TOKEN",
                ],
            ),
            _ => {
                let words: &[&str] = match what {
                    "board" => &["board"],
                    app => &["bank-login", "--principal", app],
                };
                let words = [&["installer", "credentials"], words, &["--daemon-url", url]];
                let token = [("PSEUDOLIFE_INSTALLER_TOKEN", "l-all")];
                home.client_with(&words.concat(), "", &token)
            }
        };
        let done = output.status.success();
        let said = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        (done && !said.contains("off - "), said)
    };
    let banks = home.at(".pseudolife-mcp/banks");
    let folders = || fs::read_dir(&banks).map_or(0, Iterator::count);
    let entry = json!({"mcpServers": {"pseudolife-desktop":
        server(json!({URL_KEY: copy.url}))}});
    for what in [
        "gemini",
        "antigravity",
        "board",
        "desktop",
        "desktop, typed file",
    ] {
        let _ = fs::remove_dir_all(&banks);
        let _ = fs::remove_file(&typed);
        home.json(&home.desktop(), json!({}));
        home.docker(own.port);

        let (done, said) = step(what, &copy.url);
        assert!(!done, "{what}: {said}");
        let reason = format!("this computer's bank is at {}.", own.url);
        assert!(said.contains(&reason), "{what}: {said}");
        // For the apps that are set up already, which this step leaves.
        let moves = format!(
            "connect {} --leaving {} --only-leaving --yes",
            own.url, copy.url
        );
        assert!(said.contains(&moves), "{what}: {said}");
        // Every shell on Windows starts it so, Git Bash too.
        let way = if cfg!(windows) {
            "pwsh -File ops/install.ps1 -ClientOnly -Client <app> -DaemonUrl <address> -PairingCode <code>"
        } else {
            "--client <app> --daemon-url <address> --pairing-code <code>"
        };
        // That command leaves an Antigravity entry of another bank as it is.
        let guide = "docs/guide/providers.md";
        let found = (said.contains(way), said.contains(guide));
        let antigravity = what == "antigravity";
        assert_eq!(found, (!antigravity, antigravity), "{what}: {said}");
        assert!(copy.saw().is_empty(), "{what}: {:?}", copy.saw());
        assert_eq!((folders(), typed.exists()), (0, false), "{what}");
        assert_eq!(fs::read(home.desktop()).unwrap(), b"{}", "{what}");
        home.json(&home.desktop(), entry.clone());
        assert!(!step(what, &copy.url).0, "{what}");
        let held: Value = serde_json::from_slice(&fs::read(home.desktop()).unwrap()).unwrap();
        assert_eq!(held, entry, "{what}");
        home.json(&home.desktop(), json!({}));

        let (done, said) = step(what, &own.url);
        assert!(done, "{what}: {said}");
        if what == "board" {
            continue;
        }
        assert_eq!(folders() + usize::from(typed.exists()), 1, "{what}");
        // A first install: the container starts, and nothing answers yet.
        let _ = fs::remove_dir_all(&banks);
        let _ = fs::remove_file(&typed);
        home.json(&home.desktop(), json!({}));
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        home.docker_starting(port);
        let (done, said) = step(what, &format!("http://127.0.0.1:{port}"));
        assert!(done, "{what}: {said}");
    }
}

/// Of the addresses that Docker gives, it is one of this computer's.
#[test]
fn an_installer_uses_an_address_that_this_computer_has() {
    let own = bank(&[("l-all", "default")]);
    let home = Home::new();
    let banks = home.at(".pseudolife-mcp/banks");
    let step = |url: &str| {
        let words = [
            "installer",
            "credentials",
            "bank-login",
            "--principal",
            "gemini",
        ];
        let token = [("PSEUDOLIFE_INSTALLER_TOKEN", "l-all")];
        let output = home.client_with(&[&words[..], &["--daemon-url", url]].concat(), "", &token);
        let said = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        (output.status.success(), said)
    };
    let published = || {
        let output = home.client(&["installer", "published-address"], "");
        String::from_utf8(output.stdout).unwrap()
    };
    // An address for documentation (RFC 5737), which no computer has.
    let gone = format!("http://192.0.2.7:{}", own.port);
    let bound = |ip: &str| json!({"HostIp": ip, "HostPort": own.port.to_string()});
    let publish = |bound: Value| {
        home.docker(own.port);
        let file = home.at("docker/inspect");
        let mut told: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        told[0]["NetworkSettings"]["Ports"]["8765/tcp"] = bound;
        fs::write(file, format!("{told}\n")).unwrap();
    };

    publish(json!([bound("192.0.2.7"), bound("127.0.0.1")]));
    let (done, said) = step(&gone);
    assert!(!done && !banks.exists(), "{said}");
    let reason = format!("this computer's bank is at {}.", own.url);
    assert!(said.contains(&reason), "{said}");
    assert_eq!(published(), format!("{}\n", own.url));
    let (done, said) = step(&own.url);
    assert!(done && banks.exists(), "{said}");
    fs::remove_dir_all(&banks).unwrap();

    // Docker gives no other address.
    publish(json!([bound("192.0.2.7")]));
    let (done, said) = step(&gone);
    assert!(!done && !banks.exists(), "{said}");
    let reason = "publishes no port at an address of this computer";
    assert!(said.contains(reason), "{said}");
    assert_eq!(published(), "");
}

fn desktop_step(home: &Home, url: &str, more: &[&str]) -> Output {
    let program = env!("CARGO_BIN_EXE_pseudolife-stdio");
    let mut arguments = vec![
        "installer",
        "claude-desktop",
        "--command",
        program,
        "--daemon-url",
        url,
    ];
    arguments.extend(more);
    home.client_with(&arguments, "", &[("PSEUDOLIFE_INSTALLER_TOKEN", "l-all")])
}

/// Claude Desktop names a token file that is gone. One that this client made
/// is made again, in the bank's folder; a file of the user's own is named.
#[test]
fn an_installer_run_again_makes_a_lost_token_file_again() {
    let here = bank(&[("l-all", "default")]);
    let home = Home::new();
    home.docker(here.port);
    let saved = || -> Value { serde_json::from_slice(&fs::read(home.desktop()).unwrap()).unwrap() };
    let named = || {
        let env = saved()["mcpServers"]["pseudolife-desktop"]["env"].clone();
        PathBuf::from(env[FILE_KEY].as_str().unwrap())
    };
    fs::create_dir_all(home.desktop().parent().unwrap()).unwrap();
    fs::write(home.desktop(), "{}").unwrap();
    let first = desktop_step(&home, &here.url, &["--own-bank"]);
    assert!(first.status.success(), "{first:?}");
    let file = named();
    let earlier = home.at(".pseudolife-mcp/claude-desktop.token");
    for gone in [&file, &earlier] {
        let mut config = saved();
        config["mcpServers"]["pseudolife-desktop"]["env"][FILE_KEY] = json!(gone);
        fs::write(home.desktop(), config.to_string()).unwrap();
        let _ = fs::remove_file(&file);
        let output = desktop_step(&home, &here.url, &["--own-bank"]);
        assert!(output.status.success(), "{gone:?}: {output:?}");
        assert_eq!(named(), file);
        assert_eq!(fs::read_to_string(&file).unwrap(), "l-all");
        assert!(!earlier.exists());
    }
    let own = home.at("mine.token");
    let mut config = saved();
    config["mcpServers"]["pseudolife-desktop"]["env"][FILE_KEY] = json!(own);
    fs::write(home.desktop(), config.to_string()).unwrap();
    let output = desktop_step(&home, &here.url, &["--own-bank"]);
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !output.status.success() && said.contains("mine.token does not exist"),
        "{said}"
    );
    assert_eq!(saved(), config);
}

/// The bank has a token for each app and none for Claude Desktop: the step
/// says so and writes no entry that the bank would refuse.
#[test]
fn an_installer_without_a_token_for_claude_desktop_writes_no_entry() {
    let home = Home::new();
    let before = r#"{"mcpServers":{"other":{"command":"x"}}}"#;
    fs::create_dir_all(home.desktop().parent().unwrap()).unwrap();
    fs::write(home.desktop(), before).unwrap();
    let step = |more: &[&str], tokens: &str| {
        let program = env!("CARGO_BIN_EXE_pseudolife-stdio");
        let words = ["installer", "claude-desktop", "--command", program];
        let here = ["--daemon-url", "http://127.0.0.1:8765", "--own-bank"];
        let tokens = [("PSEUDOLIFE_INSTALLER_TOKENS", tokens)];
        let output = home.client_with(&[&words[..], &here, more].concat(), "", &tokens);
        let said = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        (output.status.success(), said)
    };
    for more in [&[][..], &["--dry-run"]] {
        let (done, said) = step(more, "l-claude:claude-code,l-codex:codex");
        assert!(!done, "{said}");
        assert!(
            said.contains("for principal 'claude-desktop'; found 0"),
            "{said}"
        );
        assert!(!said.contains("l-claude"), "{said}");
        assert_eq!(fs::read_to_string(home.desktop()).unwrap(), before);
    }
    // A bank without any token needs none.
    let (done, said) = step(&[], "");
    assert!(done, "{said}");
}

/// Somebody gave the scheduled run other settings beside its unit. What it
/// uses is not told by the unit alone, so its bank is not asked.
#[cfg(target_os = "linux")]
#[test]
fn a_schedule_that_somebody_changed_is_named_and_its_bank_is_not_asked() {
    let far = bank(&[("f-update", "unattended-update")]);
    let home = Home::new();
    home.docker(1);
    home.systemctl();
    let launcher = home.at("bin/pseudolife-mcp");
    let runtimes = home.at("runtimes");
    let path = format!("{}:/usr/bin:/bin", home.at("bin").display());
    let around = [
        ("PSEUDOLIFE_SHIM_LAUNCHER", launcher.to_str().unwrap()),
        ("PSEUDOLIFE_SHIM_RUNTIMES", runtimes.to_str().unwrap()),
        ("PATH", path.as_str()),
    ];
    home.install(&around);
    let file = home.at(".pseudolife-mcp/unattended-update.token");
    home.token(&file, "f-update");
    let words = ["update", "--schedule", "03:07", "--daemon-url", &far.url];
    let pair = [
        (URL_KEY, far.url.as_str()),
        (FILE_KEY, file.to_str().unwrap()),
    ];
    let output = home.client_with(&words, "", &[&around[..], &pair].concat());
    assert!(output.status.success(), "{output:?}");
    far.forget();
    let settle = || {
        let output = home.client_with(&["installer", "app-logins"], "", &around);
        String::from_utf8(output.stdout).unwrap()
    };
    let more = home.at(".config/systemd/user/pseudolife-update.service.d/bank.conf");
    fs::create_dir_all(more.parent().unwrap()).unwrap();
    fs::write(&more, "[Service]\nExecStart=\nExecStart=/bin/true\n").unwrap();
    let said = settle();
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(
        said.contains("The scheduled update: it is not exactly"),
        "{said}"
    );
    assert!(far.requests.lock().unwrap().is_empty());
    // Without that file it moves like the others.
    fs::remove_file(&more).unwrap();
    let said = settle();
    assert!(said.contains("in the folder of that bank"), "{said}");
}

/// The command that a line prints for this computer is run here by the client
/// that printed it, for each app that lost its login and for the schedule.
/// `invite`, which the line gives for the bank's computer, is not run. Codex,
/// which is not on this host, gets no command.
#[test]
fn every_command_that_a_line_prints_for_this_computer_works() {
    let far = bank(&[("f-laptop", "laptop")]);
    let home = Home::new();
    home.docker(1);
    let lost = |app: &str| -> Value {
        let file = home.at(".pseudolife-mcp").join(format!("{app}.token"));
        home.token(&file, "f-dead");
        json!({URL_KEY: far.url, FILE_KEY: file})
    };
    let named = |name: &str, app: &str| json!({"mcpServers": {name: server(lost(app))}});
    let memory = "pseudolife-memory";
    let antigravity = home.at(".gemini/config/mcp_config.json");
    home.json(&home.at(".claude.json"), named(memory, "claude-code"));
    home.json(
        &home.desktop(),
        named("pseudolife-desktop", "claude-desktop"),
    );
    home.json(&home.at(".gemini/settings.json"), named(memory, "gemini"));
    home.json(&antigravity, named(memory, "antigravity"));
    let codex = lost("codex");
    let text = |value: &Value| value.to_string();
    fs::create_dir_all(home.at(".codex")).unwrap();
    fs::write(
        home.at(".codex/config.toml"),
        format!(
            "[mcp_servers.pseudolife-memory]\ncommand = \"pseudolife-mcp\"\n[mcp_servers.pseudolife-memory.env]\n{URL_KEY} = {}\n{FILE_KEY} = {}\n",
            text(&codex[URL_KEY]),
            text(&codex[FILE_KEY])
        ),
    )
    .unwrap();
    // The schedule, with a stand-in for systemd's user manager.
    let launcher = home.at("bin/pseudolife-mcp");
    let runtimes = home.at("runtimes");
    let path = format!("{}:/usr/bin:/bin", home.at("bin").display());
    let around = [
        ("PSEUDOLIFE_SHIM_LAUNCHER", launcher.to_str().unwrap()),
        ("PSEUDOLIFE_SHIM_RUNTIMES", runtimes.to_str().unwrap()),
        ("PATH", path.as_str()),
    ];
    // Elsewhere there is no user manager, or it is the real Task Scheduler.
    let around = if cfg!(target_os = "linux") {
        &around[..]
    } else {
        &[]
    };
    let unit = home.at(".config/systemd/user/pseudolife-update.service");
    let update = lost("unattended-update");
    if cfg!(target_os = "linux") {
        home.systemctl();
        home.install(around);
        // As typed in the folder of the shell, which is not the scheduler's.
        let full = update[FILE_KEY].as_str().unwrap();
        let below = Path::new(full).strip_prefix(&home.0).unwrap();
        let typed = Path::new("..").join(below);
        let output = home.client_with(
            &["update", "--schedule", "03:07", "--daemon-url", &far.url],
            "",
            &[
                around,
                &[(URL_KEY, &far.url), (FILE_KEY, typed.to_str().unwrap())],
            ]
            .concat(),
        );
        assert!(output.status.success(), "{output:?}");
        let written = fs::read_to_string(&unit).unwrap();
        assert!(written.contains(&far.url));
        assert!(
            written.contains(&format!("{FILE_KEY}={full}\"")),
            "{written}"
        );
    }

    let output = home.client_with(&["installer", "app-logins"], "", around);
    let lines = String::from_utf8(output.stdout).unwrap();
    let fresh = home.at("fresh.token");
    home.token(&fresh, "f-new");
    let mut ran = BTreeSet::new();
    for line in lines.lines() {
        let app = line.split(':').next().unwrap();
        if app == "Codex" {
            // Without Codex on this host nobody can say what else sets its
            // address, so its bank is not asked with this login.
            assert!(line.contains("Codex CLI is unavailable"), "{line}");
            ran.insert(app.to_owned());
            continue;
        }
        let last = line
            .rsplit_once("then here: ")
            .or(line.rsplit_once("token file>: "));
        let (_, command) = last.unwrap_or_else(|| panic!("no command: {line}"));
        assert!(command.contains(&far.url), "{line}");
        let invited = line.split_once("pseudolife-mcp invite ").map(|(_, name)| {
            let name = name.split('`').next().unwrap();
            // The reader's own choice of a name.
            name.replace("<name>", &app.to_lowercase().replace(' ', "-"))
        });
        *far.invited.lock().unwrap() = invited.unwrap_or_default();
        let words: Vec<String> = command
            .split_whitespace()
            .map(|word| word.replace("HH:MM", "04:08"))
            .collect();
        assert_eq!(words[0], "pseudolife-mcp", "{line}");
        let mut words: Vec<&str> = words[1..].iter().map(String::as_str).collect();
        if words[0] == "connect" {
            // What a person answers at the terminal.
            words.push("--yes");
        }
        // The shell that the line asks for.
        let shell = [(FILE_KEY, fresh.to_str().unwrap())];
        let address = line
            .split_once("PSEUDOLIFE_MCP_DAEMON_URL=")
            .map(|(_, rest)| (URL_KEY, rest.split(' ').next().unwrap()));
        let shell: Vec<_> = shell.into_iter().chain(address).collect();
        let output = home.client_with(&words, "ABCD-EFGH-JKMN\n", &[around, &shell].concat());
        let said = String::from_utf8_lossy(&[output.stdout, output.stderr].concat()).into_owned();
        if words[0] == "connect" {
            // Taken, and the code is spent for this app. The rest needs a
            // bank that speaks MCP: the recorded `connect` cases have one.
            let known = far.paired.lock().unwrap();
            let guest = far.invited.lock().unwrap().clone();
            assert_ne!(output.status.code(), Some(2), "{command}: {said}");
            let spent = known.iter().any(|(name, _)| *name == guest);
            assert!(spent, "{command}: {said}");
        } else {
            assert!(output.status.success(), "{command}: {said}");
        }
        ran.insert(app.to_owned());
    }
    let mut wanted = BTreeSet::from(
        [
            "Claude Code",
            "Claude Desktop",
            "Codex",
            "Gemini CLI",
            "Google Antigravity",
        ]
        .map(str::to_owned),
    );
    if cfg!(target_os = "linux") {
        wanted.insert("The scheduled update".into());
        assert!(
            fs::read_to_string(&unit)
                .unwrap()
                .contains(fresh.to_str().unwrap())
        );
    }
    assert_eq!(ran, wanted, "{lines}");
}

/// Claude Code hands the token file of its settings to every server it starts.
/// Another server with an address of its own works with it, so neither `update`
/// nor an installer changes the settings until that server has a file of its
/// own.
#[test]
fn a_login_that_another_server_takes_from_the_settings_stays() {
    let own = bank(&[("l-claude", "claude-code")]);
    let far = bank(&[("l-claude", "claude-code")]);
    let home = Home::new();
    home.docker(own.port);
    let file = home.at(".pseudolife-mcp/claude-code.token");
    home.token(&file, "l-claude");
    let settings = home.at(".claude/settings.json");
    let hooks = json!({URL_KEY: own.url, FILE_KEY: file});
    let folder = home.at("work");
    let (shared, claude) = (folder.join(".mcp.json"), home.at(".claude.json"));
    let other = |env: Value| json!({"other-bank": server(env)});
    let projects =
        |servers: Value| json!({"projects": {folder.to_str().unwrap(): {"mcpServers": servers}}});
    // A session can start anywhere in a listed repository.
    home.json(&folder.join(".git/HEAD"), json!({}));
    fs::create_dir_all(folder.join(".git/objects")).unwrap();
    let below = folder.join("a/b/.claude/settings.json");
    for (at, before, after) in [
        (
            &claude,
            json!({"mcpServers": other(json!({URL_KEY: far.url}))}),
            json!({"mcpServers": other(json!({URL_KEY: far.url, FILE_KEY: file}))}),
        ),
        (
            &claude,
            projects(other(json!({URL_KEY: far.url}))),
            projects(other(json!({URL_KEY: far.url, FILE_KEY: file}))),
        ),
        (
            &shared,
            json!({"mcpServers": other(json!({URL_KEY: far.url}))}),
            json!({"mcpServers": other(json!({URL_KEY: far.url, FILE_KEY: file}))}),
        ),
        (
            &below,
            json!({"env": {URL_KEY: far.url}}),
            json!({"env": {URL_KEY: far.url, FILE_KEY: file}}),
        ),
    ] {
        home.json(&settings, json!({"env": hooks}));
        home.json(&claude, projects(json!({})));
        let _ = fs::remove_file(&shared);
        let _ = fs::remove_file(&below);
        home.json(at, before);
        assert_eq!(home.settle(), [""; 0], "{at:?}");
        assert_eq!(home.env(&settings, "/env"), hooks, "{at:?}");
        // The installer's step, for settings that name another login.
        let step = |more: &[&str]| -> Value {
            let given = home.at("given.token");
            home.token(&given, "l-claude");
            let mut words = vec!["installer", "credentials", "claude-settings-env"];
            words.extend(["--settings", settings.to_str().unwrap()]);
            words.extend(["--token-file", given.to_str().unwrap()]);
            words.extend(["--daemon-url", &own.url]);
            let output = home.client(&[&words[..], more].concat(), "");
            assert!(output.status.success(), "{output:?}");
            serde_json::from_slice(&output.stdout).unwrap()
        };
        let report = step(&["--replace"]);
        assert_eq!(report["status"], "held", "{at:?}: {report}");
        let said = report["recovery"].as_str().unwrap();
        assert!(
            said.contains(if at == &below {
                "the project "
            } else {
                "\"other-bank\""
            }) && said.contains(FILE_KEY),
            "{said}"
        );
        assert_eq!(home.env(&settings, "/env"), hooks, "{at:?}");
        home.json(&settings, json!({"env": {}}));
        assert_eq!(step(&[])["status"], "held", "{at:?}");
        assert_eq!(home.env(&settings, "/env"), json!({}), "{at:?}");

        // With a file of its own there, everything goes on by itself.
        home.json(at, after);
        assert_eq!(step(&[])["status"], "updated", "{at:?}");
        home.json(&settings, json!({"env": hooks}));
        assert_eq!(home.settle().len(), 1, "{at:?}");
        assert_ne!(
            home.env(&settings, "/env")[FILE_KEY],
            hooks[FILE_KEY],
            "{at:?}"
        );
    }
}

const NO_CONTAINER: &str = "error: no such object: pseudolife-mcp-daemon";
const NO_ENGINE: [&str; 4] = [
    "failed to connect to the docker API at unix:///var/run/docker.sock; check if the path is correct and if the daemon is running: dial unix /var/run/docker.sock: connect: no such file or directory",
    "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock",
    "Cannot connect to the Docker daemon at tcp://127.0.0.1:1. Is the docker daemon running?",
    // Not even a reason.
    "",
];

/// A computer that uses Docker for other work and has its bank elsewhere is a
/// client, as one without Docker is. Only the engine's own word that it has
/// no such container says so: this computer's bank could be behind an engine
/// that does not answer.
#[test]
fn update_takes_docker_without_the_banks_container_for_a_client_machine() {
    let home = Home::new();
    let far = bank(&[]);
    let ways: [&[&str]; 4] = [
        &[],
        &["--clients-only"],
        &["--daemon-url", &far.url],
        &["--clients-only", "--daemon-url", &far.url],
    ];
    let check = |way: &[&str]| {
        let tag = env!("CARGO_PKG_VERSION");
        let common = ["update", "--check", "--json", "--tag", tag];
        let output = home.client(&[&common, way].concat(), "");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        (report["tier"].clone(), report.to_string())
    };
    home.docker_without_answer(NO_CONTAINER);
    for way in ways {
        let (tier, report) = check(way);
        assert_eq!(tier, "client", "{way:?}: {report}");
        assert!(!report.contains("start Docker"), "{way:?}: {report}");
    }
    for reason in NO_ENGINE {
        home.docker_without_answer(reason);
        for way in &ways[..2] {
            let (tier, report) = check(way);
            assert_ne!(tier, "client", "{way:?}, {reason}: {report}");
            assert!(
                report.contains("start Docker and retry. Nothing was changed"),
                "{way:?}, {reason}: {report}"
            );
        }
    }
    // The container is there, running or not.
    fs::remove_file(home.at("docker/inspect.reason")).unwrap();
    for way in ways {
        assert_eq!(check(way).0, "docker", "{way:?}");
    }
}

/// The last step of an update looks for this computer's bank as well.
#[test]
fn a_lost_login_is_not_blamed_on_a_docker_that_answered() {
    let home = Home::new();
    let far = bank(&[("f-claude", "claude-code")]);
    let lost = home.at(".pseudolife-mcp/claude-code.token");
    let settle = |reason: &str| {
        home.docker_without_answer(reason);
        home.token(&lost, "gone");
        let entry = server(json!({URL_KEY: far.url, FILE_KEY: lost}));
        let data = json!({"mcpServers": {"pseudolife-memory": entry}});
        home.json(&home.at(".claude.json"), data);
        let lines = home.settle().join("\n");
        assert!(lines.contains("does not accept its login"), "{lines}");
        lines
    };
    let lines = settle(NO_CONTAINER);
    assert!(!lines.contains("Docker"), "{lines}");
    for reason in NO_ENGINE {
        let lines = settle(reason);
        assert!(lines.contains("Start Docker"), "{reason}: {lines}");
    }
}
