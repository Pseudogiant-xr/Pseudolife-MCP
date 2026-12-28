//! Each command that reads a token file and sends the token compares the
//! address beside it first (`bank_store`). A recording bank stands at the
//! address in use. With nothing beside the file, or with that address, the
//! command does and prints what it always did; with another address the token
//! stays where it is, and the command names both and the fix.
mod auth_fixture;
mod common;

use auth_fixture::DisposableHome;
use common::cli::cleared_command;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const TOKEN: &str = "fixture-stored-token";
const ELSEWHERE: &str = "https://bank.example.com:443";
const BESIDE: &str = pseudolife_stdio::bank_store::ADDRESS_FILE;

/// Records each request's path and bearer, and answers all of them alike.
struct Bank {
    port: u16,
    seen: Arc<Mutex<Vec<(String, String)>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Bank {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (record, stopped) = (seen.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(stream) = stream {
                    answer(stream, &record);
                }
            }
        });
        Self {
            port,
            seen,
            stop,
            thread: Some(thread),
        }
    }
    /// The paths that were asked since the last call, and of those the ones
    /// asked with a bearer.
    fn take(&self) -> (Vec<String>, Vec<String>) {
        let seen = std::mem::take(&mut *self.seen.lock().unwrap());
        let all = seen.iter().map(|(path, _)| path.clone()).collect();
        let bearers = seen
            .into_iter()
            .filter(|(_, bearer)| !bearer.is_empty())
            .map(|(path, bearer)| {
                assert_eq!(bearer, format!("Bearer {TOKEN}"));
                path
            })
            .collect();
        (all, bearers)
    }
}
impl Drop for Bank {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        self.thread.take().unwrap().join().unwrap();
    }
}
fn answer(mut stream: TcpStream, record: &Mutex<Vec<(String, String)>>) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    // Read through a borrow: a clone is an inheritable handle on Windows.
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
    let (mut length, mut bearer) = (0, String::new());
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap_or(0),
                "authorization" => bearer = value.trim().to_owned(),
                _ => {}
            }
        }
    }
    let _ = reader.read_exact(&mut vec![0; length]);
    let body = if path == "/health" {
        concat!(
            r#"{"status":"ok","auth":true,"version":""#,
            env!("CARGO_PKG_VERSION"),
            r#"","schema":49,"updates":{"unattended_daemon":true}}"#
        )
    } else {
        "{}"
    };
    record.lock().unwrap().push((path, bearer));
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
}

struct Command {
    name: &'static str,
    /// `<url>` and `<file>` stand for the pair in use.
    arguments: &'static [&'static str],
    stdin: &'static str,
    /// Where the token goes first.
    asks: &'static str,
}

const COMMANDS: &[Command] = &[
    Command {
        name: "the MCP server",
        arguments: &[],
        stdin: "",
        asks: "/mcp",
    },
    Command {
        name: "briefing",
        arguments: &["briefing"],
        stdin: "",
        asks: "/api/briefing",
    },
    Command {
        name: "prompt-hook",
        arguments: &["prompt-hook"],
        stdin: r#"{"session_id":"fixture-session"}"#,
        asks: "/api/hook/memory-changes",
    },
    Command {
        name: "lease",
        arguments: &["lease", "list"],
        stdin: "",
        asks: "/api/coordination/",
    },
    Command {
        name: "doctor",
        arguments: &["doctor", "--timeout", "5"],
        stdin: "",
        asks: "/",
    },
    Command {
        name: "console",
        arguments: &["console", "--list"],
        stdin: "",
        asks: "/api/",
    },
    Command {
        name: "connect",
        arguments: &[
            "connect",
            "<url>",
            "--token-file",
            "<file>",
            "--client",
            "claude-code",
            "--yes",
        ],
        stdin: "",
        asks: "/api/episodes",
    },
    Command {
        name: "the installer's token check",
        arguments: &[
            "installer",
            "credentials",
            "verify-token-file",
            "--daemon-url",
            "<url>",
            "--token-file",
            "<file>",
        ],
        stdin: "",
        asks: "/api/episodes",
    },
    Command {
        name: "the installer's board line",
        arguments: &[
            "installer",
            "credentials",
            "board",
            "--daemon-url",
            "<url>",
            "--token-file",
            "<file>",
        ],
        stdin: "",
        asks: "/api/hook/coordination-start",
    },
    Command {
        name: "the unattended update",
        arguments: &[
            "update",
            "--unattended",
            "--tag",
            "99.0.0",
            "--daemon-url",
            "<url>",
            "--json",
        ],
        stdin: "",
        asks: "/api/coordination/register",
    },
];

/// A home with a Claude Code entry and a token file in a folder of its own.
struct Machine {
    home: DisposableHome,
    file: PathBuf,
}
impl Machine {
    fn new() -> Self {
        let home = DisposableHome::new();
        std::fs::create_dir(home.path("stored")).unwrap();
        std::fs::create_dir(home.path("cwd")).unwrap();
        let command = serde_json::to_string(&home.path("client")).unwrap();
        std::fs::write(
            home.path(".claude.json"),
            format!(
                r#"{{"mcpServers":{{"pseudolife-memory":{{"command":{command},"env":{{}}}}}}}}"#
            ),
        )
        .unwrap();
        // A container engine that knows one container and can do nothing.
        #[cfg(windows)]
        std::fs::write(
            home.path("engine.cmd"),
            "@echo off\r\nif \"%~1\"==\"inspect\" (echo fixture-container& exit /b 0)\r\nexit /b 97\r\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let engine = home.path("engine.cmd");
            std::fs::write(
                &engine,
                "#!/bin/sh\nif [ \"$1\" = inspect ]; then echo fixture-container; exit 0; fi\nexit 97\n",
            )
            .unwrap();
            std::fs::set_permissions(&engine, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let file = home.private_token("stored/claude-code.token", TOKEN.as_bytes());
        Self { home, file }
    }
    fn beside(&self, address: &str) {
        self.home.private_token(
            &format!("stored/{BESIDE}"),
            format!("{address}\n").as_bytes(),
        );
    }
    fn run(&self, command: &Command, url: &str) -> Output {
        self.ask(
            command,
            url,
            &[
                ("PSEUDOLIFE_MCP_DAEMON_URL", url),
                ("PSEUDOLIFE_MCP_TOKEN_FILE", self.file.to_str().unwrap()),
            ],
        )
    }
    /// The command for `url` with the client's settings of `shell`.
    fn ask(&self, command: &Command, url: &str, shell: &[(&str, &str)]) -> Output {
        let home = &self.home.0;
        let file = self.file.to_str().unwrap();
        let mut child = cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")))
            .current_dir(home.join("cwd"))
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("APPDATA", home.join("roaming"))
            .env("LOCALAPPDATA", home.join("local"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("CODEX_HOME", home.join(".codex"))
            .env("PATH", home)
            .env("PSEUDOLIFE_MCP_NO_SPAWN", "1")
            .env("PSEUDOLIFE_RELEASE_CHECK", "0")
            .env("PSEUDOLIFE_DOCKER", home.join("engine.cmd"))
            .env("PSEUDOLIFE_MCP_DATA_DIR", home.join("data"))
            .envs(shell.iter().copied())
            .args(command.arguments.iter().map(|argument| match *argument {
                "<url>" => url,
                "<file>" => file,
                other => other,
            }))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that ends without reading its input closes the pipe.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(command.stdin.as_bytes());
        child.wait_with_output().unwrap()
    }
}

fn shown(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn check(name: &str) {
    let command = COMMANDS
        .iter()
        .find(|command| command.name == name)
        .unwrap();
    let bank = Bank::start();
    let (url, canonical) = (
        format!("http://LOCALHOST:{}/", bank.port),
        format!("http://localhost:{}", bank.port),
    );

    // The control: nothing beside the file.
    let machine = Machine::new();
    let plain = machine.run(command, &url);
    let (_, asked) = bank.take();
    assert!(
        asked.iter().any(|path| path.starts_with(command.asks)),
        "{name}: {asked:?} {plain:?}"
    );
    let config = std::fs::read(machine.home.path(".claude.json")).unwrap();

    // The address in use, in another spelling: no difference.
    let same = Machine::new();
    same.beside(&canonical);
    let output = same.run(command, &url);
    assert_eq!(
        output.status.code(),
        plain.status.code(),
        "{name}: {output:?}"
    );
    let (_, sent) = bank.take();
    assert!(
        sent.iter().any(|path| path.starts_with(command.asks)),
        "{name}: {sent:?}"
    );

    // Another address, then a damaged one: the token stays.
    for beside in [ELSEWHERE, "http://127.0"] {
        machine.beside(beside);
        let output = machine.run(command, &url);
        let (all, sent) = bank.take();
        assert_eq!(sent, Vec::<String>::new(), "{name}: {output:?}");
        // Without its token a command asks for nothing that is not public,
        // and tells the bank nothing: no local path, no other address.
        // Doctor's checks need no token.
        assert!(
            name == "doctor" || all.iter().all(|path| path == "/health"),
            "{name}: {all:?}"
        );
        if command.arguments.is_empty() {
            // The server ends before it asks the bank anything.
            assert_eq!(all, Vec::<String>::new(), "{name}: {output:?}");
            assert_eq!(output.status.code(), Some(1), "{name}: {output:?}");
        }
        let text = shown(&output);
        assert!(!text.contains(TOKEN), "{name}");
        assert!(
            text.contains(&format!("pseudolife-mcp connect {canonical} ")),
            "{name}: {text}"
        );
        let names = if beside == ELSEWHERE {
            text.contains(&format!("stored for {ELSEWHERE},"))
        } else {
            text.contains(BESIDE) && text.contains("is missing or damaged")
        };
        assert!(names, "{name}: {text}");
    }
    assert_eq!(
        std::fs::read(machine.home.path(".claude.json")).unwrap(),
        config
    );
}

macro_rules! commands {
    ($($test:ident: $name:literal,)*) => {
        $(#[test] fn $test() { check($name); })*
        #[test]
        fn every_command_of_the_table_has_a_test() {
            let tested = [$($name),*];
            let listed: Vec<_> = COMMANDS.iter().map(|command| command.name).collect();
            assert_eq!(listed, tested);
        }
    };
}
commands! {
    the_mcp_server_compares_the_address: "the MCP server",
    briefing_compares_the_address: "briefing",
    prompt_hook_compares_the_address: "prompt-hook",
    lease_compares_the_address: "lease",
    doctor_compares_the_address: "doctor",
    console_compares_the_address: "console",
    connect_compares_the_address: "connect",
    the_installers_token_check_compares_the_address: "the installer's token check",
    the_installers_board_line_compares_the_address: "the installer's board line",
    the_unattended_update_compares_the_address: "the unattended update",
}

/// A token file that is gone, beside another bank's address: the update tells
/// this bank nothing. With nothing beside it the notice goes out without a
/// token, as it always did, and with the right token the next run has one.
#[test]
fn the_unattended_update_compares_the_address_also_without_a_token() {
    let command = COMMANDS
        .iter()
        .find(|command| command.name == "the unattended update")
        .unwrap();
    let bank = Bank::start();
    let url = format!("http://127.0.0.1:{}", bank.port);
    let machine = Machine::new();
    std::fs::remove_file(&machine.file).unwrap();
    machine.beside(ELSEWHERE);
    machine.run(command, &url);
    let (all, _) = bank.take();
    assert!(all.iter().all(|path| path == "/health"), "{all:?}");
    let log = std::fs::read_to_string(machine.home.path("data/unattended-update.log")).unwrap();
    assert!(log.contains(&format!("stored for {ELSEWHERE},")), "{log}");

    std::fs::remove_file(machine.file.with_file_name(BESIDE)).unwrap();
    let output = machine.run(command, &url);
    let (all, sent) = bank.take();
    assert!(
        all.iter().any(|path| path == "/api/daemon-notice"),
        "{all:?} {output:?}"
    );
    assert_eq!(sent, Vec::<String>::new());

    machine.beside(&url);
    machine
        .home
        .private_token("stored/claude-code.token", TOKEN.as_bytes());
    machine.run(command, &url);
    let (_, sent) = bank.take();
    assert!(sent.iter().any(|path| path == command.asks), "{sent:?}");
}

/// The login of an app's entry goes to the address of that entry. Here it has
/// no file, so nothing lies beside it.
#[test]
fn a_saved_login_goes_to_the_address_of_its_entry() {
    let bank = Bank::start();
    let url = format!("http://127.0.0.1:{}", bank.port);
    let shell = [("PSEUDOLIFE_MCP_DAEMON_URL", url.as_str())];
    for name in ["doctor", "console"] {
        let command = COMMANDS.iter().find(|c| c.name == name).unwrap();
        for app in ["Claude Code", "Codex"] {
            let machine = Machine::new();
            let entry = |address: Option<&str>| {
                let address = address.map(|url| format!("\"PSEUDOLIFE_MCP_DAEMON_URL\"@\"{url}\""));
                let login = format!("\"PSEUDOLIFE_MCP_TOKEN\"@\"{TOKEN}\"");
                let fields = [Some(login), address].into_iter().flatten();
                if app == "Codex" {
                    let fields: Vec<_> = fields.map(|field| field.replace('@', "=")).collect();
                    let text = format!(
                        "[mcp_servers.pseudolife-memory.env]\n{}\n",
                        fields.join("\n")
                    );
                    std::fs::create_dir_all(machine.home.path(".codex")).unwrap();
                    std::fs::write(machine.home.path(".codex/config.toml"), text).unwrap();
                } else {
                    let fields: Vec<_> = fields.map(|field| field.replace('@', ":")).collect();
                    let text = format!(
                        r#"{{"mcpServers":{{"pseudolife-memory":{{"env":{{{}}}}}}}}}"#,
                        fields.join(",")
                    );
                    std::fs::write(machine.home.path(".claude.json"), text).unwrap();
                }
            };
            // Its own address, from the entry alone and beside the shell's.
            entry(Some(&url));
            for shell in [&[][..], &shell] {
                let output = machine.ask(command, &url, shell);
                let (_, sent) = bank.take();
                assert!(!sent.is_empty(), "{name} {app}: {output:?}");
            }
            // Another one; and none, which for Codex is the default address.
            // (Claude Code's server would take the shell's.)
            let none = (None, "http://127.0.0.1:8765");
            for (address, shown) in [
                Some((Some(ELSEWHERE), ELSEWHERE)),
                (app == "Codex").then_some(none),
            ]
            .into_iter()
            .flatten()
            {
                entry(address);
                let output = machine.ask(command, &url, &shell);
                let (_, sent) = bank.take();
                assert_eq!(sent, Vec::<String>::new(), "{name} {app}: {output:?}");
                let text = self::shown(&output);
                for part in [app, shown, &url] {
                    assert!(text.contains(part), "{name} {app}: {part}: {text}");
                }
                assert!(!text.contains(TOKEN), "{name} {app}");
            }
        }
    }
}

/// What the plugin hooks ask when they cannot tell by themselves.
#[test]
fn the_hooks_question_has_one_exact_yes() {
    let machine = Machine::new();
    let ask = |arguments: &[&str]| {
        cleared_command(Path::new(env!("CARGO_BIN_EXE_pseudolife-stdio")))
            .env("HOME", &machine.home.0)
            .env("USERPROFILE", &machine.home.0)
            .arg("token-address-check")
            .args(arguments)
            .output()
            .unwrap()
    };
    let file = machine.file.to_str().unwrap();
    machine.beside("http://127.0.0.1:8765");
    let yes = ask(&["HTTP://127.0.0.1:8765/", file]);
    assert_eq!(yes.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(yes.stdout).unwrap().trim_end(),
        "pseudolife-token-address: same"
    );
    for (arguments, shown) in [
        (vec!["http://127.0.0.1:876", file], file),
        (
            vec!["http://127.0.0.1:876", file, "~/its-name"],
            "~/its-name",
        ),
    ] {
        let no = ask(&arguments);
        assert_eq!(no.status.code(), Some(1));
        let line = String::from_utf8(no.stdout).unwrap();
        assert!(
            line.starts_with(&format!(
                "pseudolife-token-address: refused: the token file {shown} is stored for "
            )) && line.lines().count() == 1,
            "{line}"
        );
    }
    for wrong in [&[][..], &["http://127.0.0.1:8765"], &["nonsense", file]] {
        let output = ask(wrong);
        assert_eq!(output.status.code(), Some(2), "{wrong:?}");
        assert!(output.stdout.is_empty(), "{wrong:?}");
    }
}
