use super::*;

/// `Quote-Argument` in `autostart.ps1`: CommandLineToArgvW quoting.
fn quote_argument(value: &str) -> String {
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for c in value.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
                continue;
            }
            _ => {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                quoted.push(c);
                continue;
            }
        }
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The task `autostart.ps1` registers, as `schtasks /Query /XML` prints it,
/// running `code` (with CRLF line ends, as a Windows checkout has them).
fn task_xml(code: &str, command: &str) -> String {
    let utf16: Vec<u8> = code
        .replace('\n', "\r\n")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n<Task version=\"1.2\">\n  <RegistrationInfo>\n    <Description>Native claude extractor CLI shim</Description>\n  </RegistrationInfo>\n  <Settings>\n    <Enabled>true</Enabled>\n  </Settings>\n  <Actions Context=\"Author\">\n    <Exec>\n      <Command>{command}</Command>\n      <Arguments>-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {}</Arguments>\n    </Exec>\n  </Actions>\n</Task>\n",
        base64(&utf16)
    )
}

const POWERSHELL: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";
const LAUNCHER: &str = r"C:\Users\<user>\AppData\Local\pseudolife-mcp\bin\pseudolife-mcp.exe";
const RUNTIME: &str =
    r"C:\Users\<user>\AppData\Local\pseudolife-mcp\runtimes\000007\pseudolife-mcp.exe";

fn serve(words: &[&str]) -> String {
    words
        .iter()
        .map(|w| quote_argument(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The task of the claude extractor that starts `launcher`.
pub(crate) fn claude_task(launcher: &str) -> String {
    let arguments = serve(&["extractor-shim", "claude", "--env-file", r"C:\s.env"]);
    task_xml(&native_task_code(launcher, &arguments, None), POWERSHELL)
}

#[test]
fn the_task_install_autostart_registers_is_recognised_exactly() {
    let settings = r"C:\Users\<user>\O’Brien’s settings\extractor-shims.env";
    let arguments = serve(&[
        "extractor-shim",
        "claude",
        "--env-file",
        settings,
        "--repo",
        r"C:\checkout dir\",
        "--receipt-dir",
        r"C:\cache\receipts",
    ]);
    for runtime_exe in [Some(RUNTIME), None] {
        let code = native_task_code(LAUNCHER, &arguments, runtime_exe);
        let found = native_registration(&task_xml(&code, POWERSHELL), "claude").unwrap();
        assert_eq!(found.launcher, PathBuf::from(LAUNCHER));
        assert_eq!(
            found.serve,
            [
                "claude",
                "--env-file",
                settings,
                "--repo",
                r"C:\checkout dir\",
                "--receipt-dir",
                r"C:\cache\receipts"
            ]
        );
        assert_eq!(found.env_file(), PathBuf::from(settings));
        assert_eq!(
            native_registration(&task_xml(&code, POWERSHELL), "codex"),
            None
        );
    }
}

#[test]
fn a_task_that_differs_from_the_generated_wrapper_is_not_one() {
    let arguments = serve(&["extractor-shim", "codex", "--env-file", r"C:\s.env"]);
    let code = native_task_code(LAUNCHER, &arguments, Some(RUNTIME));
    assert!(native_registration(&task_xml(&code, POWERSHELL), "codex").is_some());
    for (label, xml) in [
        (
            "extra code",
            task_xml(&format!("{code}\nStart-Process calc.exe"), POWERSHELL),
        ),
        (
            "another program",
            task_xml(&code, r"C:\Windows\System32\cmd.exe"),
        ),
        (
            "an extra argument",
            task_xml(
                &native_task_code(
                    LAUNCHER,
                    &format!("{arguments} {}", quote_argument("--model")),
                    None,
                ),
                POWERSHELL,
            ),
        ),
        (
            "a relative launcher",
            task_xml(
                &native_task_code("pseudolife-mcp.exe", &arguments, None),
                POWERSHELL,
            ),
        ),
        (
            "an unterminated quote",
            task_xml(
                &native_task_code(LAUNCHER, &arguments[..arguments.len() - 1], None),
                POWERSHELL,
            ),
        ),
        (
            "other PowerShell arguments around the encoded command",
            task_xml(&code, POWERSHELL).replace(
                "<Arguments>-NoProfile -NonInteractive",
                "<Arguments>-Command Start-Process calc.exe; -NoProfile -NonInteractive",
            ),
        ),
        (
            "an argument after the encoded command",
            task_xml(&code, POWERSHELL).replace("</Arguments>", " -NoExit</Arguments>"),
        ),
    ] {
        assert_eq!(native_registration(&xml, "codex"), None, "{label}");
    }
}

#[test]
fn a_tasks_s4u_principal_is_kept_and_nothing_else_is_read_as_one() {
    let arguments = serve(&["extractor-shim", "codex", "--env-file", r"C:\s.env"]);
    let xml = task_xml(&native_task_code(LAUNCHER, &arguments, None), POWERSHELL);
    assert_eq!(native_registration(&xml, "codex").unwrap().logon, None);
    let principal = |logon: &str| {
        xml.replace(
            "<Settings>",
            &format!("<Principals><Principal id=\"Author\"><LogonType>{logon}</LogonType></Principal></Principals>\n  <Settings>"),
        )
    };
    assert_eq!(
        native_registration(&principal("S4U"), "codex")
            .unwrap()
            .logon
            .as_deref(),
        Some("S4U")
    );
    assert_eq!(
        native_registration(&principal("InteractiveToken"), "codex")
            .unwrap()
            .logon,
        None
    );
}

fn unit(exec: &str) -> String {
    format!(
        "# /home/<user>/.config/systemd/user/pseudolife-sonnet-shim.service\n[Unit]\nDescription=Native claude extractor CLI shim\n\n[Service]\nExecStart={exec}\nRestart=on-failure\n"
    )
}

#[test]
fn the_unit_install_autostart_writes_is_recognised_exactly() {
    let found = native_registration(
        &unit(r#""/home/<user>/.local/share/pseudolife-mcp/bin/pseudolife-mcp" "extractor-shim" "claude" "--env-file" "/home/<user>/50%% \"off\" $$HOME.env" "--receipt-dir" "/home/<user>/.cache/r""#),
        "claude",
    )
    .unwrap();
    assert_eq!(
        found.launcher,
        PathBuf::from("/home/<user>/.local/share/pseudolife-mcp/bin/pseudolife-mcp")
    );
    assert_eq!(
        found.serve,
        [
            "claude",
            "--env-file",
            "/home/<user>/50% \"off\" $HOME.env",
            "--receipt-dir",
            "/home/<user>/.cache/r"
        ]
    );
}

#[test]
fn a_unit_that_differs_from_the_generated_one_is_not_one() {
    let good = r#""/opt/pl/pseudolife-mcp" "extractor-shim" "claude" "--env-file" "/s.env""#;
    assert!(native_registration(&unit(good), "claude").is_some());
    for (label, text) in [
        ("another provider", unit(good)),
        ("an extra flag", unit(&format!("{good} \"--model\" \"x\""))),
        ("a relative launcher", unit(&good.replace("/opt/pl/", ""))),
        (
            "the flags reordered",
            unit(
                r#""/opt/pl/pseudolife-mcp" "extractor-shim" "claude" "--receipt-dir" "/r" "--env-file" "/s.env""#,
            ),
        ),
        ("two starts", format!("{}ExecStart={good}\n", unit(good))),
    ] {
        let kind = if label == "another provider" {
            "codex"
        } else {
            "claude"
        };
        assert_eq!(native_registration(&text, kind), None, "{label}");
    }
}

#[test]
fn windows_arguments_split_as_command_line_to_argv_w_does() {
    assert_eq!(
        windows_args(r#""a b" "c\\" "d\"e" f"#).unwrap(),
        ["a b", "c\\", "d\"e", "f"]
    );
    assert_eq!(windows_args(r#""open"#), None);
}

#[test]
fn the_helpers_answer_is_read_from_its_last_line() {
    assert_eq!(
        helper_outcome(Some(0), b"noise\nnot-running\n", b""),
        Ok(Outcome::NotRunning)
    );
    assert_eq!(
        helper_outcome(Some(0), b"current\r\n", b""),
        Ok(Outcome::Current)
    );
    assert_eq!(
        helper_outcome(Some(0), b"restarted 4242 503\n", b""),
        Ok(Outcome::Restarted {
            pid: 4242,
            status: 503
        })
    );
    assert!(helper_outcome(Some(0), b"restarted soon\n", b"").is_err());
    assert_eq!(
        helper_outcome(Some(1), b"port 8082 stayed in use\n", b"warning one\n"),
        Err("warning one port 8082 stayed in use".into())
    );
    // Exit 4: the shim was stopped and is not serving.
    assert_eq!(
        helper_outcome(
            Some(DOWN_EXIT),
            b"",
            b"Task Scheduler refused to start it\n"
        ),
        Err(Failure {
            cause: "Task Scheduler refused to start it".into(),
            down: true
        })
    );
    assert_eq!(helper_outcome(Some(0), b"stale\n", b""), Ok(Outcome::Stale));
    assert_eq!(
        helper_outcome(Some(0), b"disabled\n", b""),
        Ok(Outcome::Disabled)
    );
    assert_eq!(
        helper_outcome(Some(0), b"unowned 5150\n", b""),
        Ok(Outcome::Unowned { pid: 5150 })
    );
    assert!(helper_outcome(Some(0), b"unowned someone\n", b"").is_err());
    // A killed helper (no exit code) is a failure, never an answer.
    assert!(helper_outcome(None, b"current\n", b"").is_err());
    assert_eq!(
        helper_outcome(Some(1), b"", b""),
        Err("the restart helper failed without a message".into())
    );
}

#[test]
fn a_restarted_shim_whose_cli_is_not_ready_still_answers() {
    let line = describe(
        "claude",
        "Pseudolife Claude Shim",
        "9.9.9",
        Some(&("127.0.0.1".to_owned(), 8082)),
        &Ok(Outcome::Restarted {
            pid: 7,
            status: 503,
        }),
        "fix",
    );
    assert!(
        line.starts_with("claude: restarted extractor shim 'Pseudolife Claude Shim' on runtime 9.9.9; it answers on 127.0.0.1:8082 (pid 7); its /health answers HTTP 503")
            && line.ends_with("http://127.0.0.1:8082/health"),
        "{line}"
    );
}

#[test]
fn the_command_refuses_bad_usage_before_touching_anything() {
    assert_eq!(command(&[]), 2);
    assert_eq!(command(&["sonnet".into()]), 2);
    assert_eq!(command(&["claude".into(), "--name".into()]), 2);
    assert_eq!(
        command(&["claude".into(), "--startup-timeout".into(), "0".into()]),
        2
    );
    assert_eq!(command(&["--help".into()]), 0);
}

#[test]
fn the_retry_names_a_custom_registration() {
    let launcher = Path::new("/opt/pl/pseudolife-mcp");
    let words = |extra: &[&str]| {
        let mut words: Vec<String> = [
            "/opt/pl/pseudolife-mcp",
            "extractor-shim",
            "restart-autostart",
            "codex",
        ]
        .iter()
        .chain(extra)
        .map(|w| (*w).to_owned())
        .collect();
        words.truncate(4 + extra.len());
        quoted_command(&words)
    };
    assert_eq!(
        retry_command(launcher, "codex", default_name("codex")),
        words(&[])
    );
    assert_eq!(
        retry_command(launcher, "codex", "my shim"),
        words(&["--name", "my shim"])
    );
}

#[test]
fn each_left_alone_outcome_says_why_in_one_line() {
    let name = default_name("codex");
    let unowned = describe(
        "codex",
        name,
        "9.9.9",
        None,
        &Ok(Outcome::Unowned { pid: 5150 }),
        "fix",
    );
    assert!(
        unowned.contains("runs as pid 5150 (started by hand, or left running when")
            && unowned.ends_with(&format!("stop pid 5150, then run {}", start_command(name))),
        "{unowned}"
    );
    let disabled = describe("codex", name, "9.9.9", None, &Ok(Outcome::Disabled), "fix");
    assert!(
        disabled.contains("cannot start again") && disabled.ends_with(", then run fix"),
        "{disabled}"
    );
    let down = describe(
        "codex",
        name,
        "9.9.9",
        None,
        &Err(Failure {
            cause: "port 8082 stayed in use".into(),
            down: true,
        }),
        "fix",
    );
    assert!(
        down.contains("was stopped for its restart onto runtime 9.9.9 but is not serving: port 8082 stayed in use")
            && down.ends_with(&format!("start it with {}", start_command(name))),
        "{down}"
    );
    // A failure before the stop retries the restart.
    let before = describe("codex", name, "9.9.9", None, &Err("locked".into()), "fix");
    assert!(
        before.ends_with("locked; once that is fixed, run fix"),
        "{before}"
    );
}

#[test]
fn the_start_command_names_the_registration_literally() {
    if cfg!(windows) {
        assert_eq!(
            start_command("O'Brien’s shim"),
            r"Start-ScheduledTask -TaskPath '\' -TaskName 'O''Brien’’s shim'"
        );
    } else {
        assert_eq!(
            start_command("pseudolife-codex-shim.service"),
            quoted_command(&[
                "systemctl".into(),
                "--user".into(),
                "start".into(),
                "pseudolife-codex-shim.service".into()
            ])
        );
    }
}

#[test]
fn only_a_positive_answer_means_no_registration() {
    let asked = || -> Result<bool, String> { panic!("asked about a found task") };
    assert_eq!(
        queried("x", Some(0), b"[Unit]\n", "", &asked),
        Queried::Found("[Unit]\n".into())
    );
    if cfg!(windows) {
        // schtasks exits 1 for more than a missing task, so exit 1 is
        // absence only when Task Scheduler itself confirms it.
        assert_eq!(
            queried("x", Some(1), b"", "not found", &|| Ok(true)),
            Queried::Absent
        );
        assert!(matches!(
            queried("x", Some(1), b"", "access denied", &|| Ok(false)),
            Queried::Unreadable(_)
        ));
        match queried("x", Some(1), b"", "late", &|| Err("COM said no".into())) {
            Queried::Unreadable(cause) => assert!(cause.contains("COM said no"), "{cause}"),
            other => panic!("{other:?}"),
        }
        // A timeout (124) or a killed query is not absence, and does not ask.
        let never = || -> Result<bool, String> { panic!("asked after a timeout") };
        for code in [Some(124), None, Some(-1)] {
            assert!(
                matches!(
                    queried("x", code, b"", "late", &never),
                    Queried::Unreadable(_)
                ),
                "{code:?}"
            );
        }
    }
}

#[cfg(windows)]
#[test]
fn task_scheduler_confirms_a_missing_task() {
    // Read-only: asks Task Scheduler for a task name nobody registered.
    let name = format!("pseudolife-absent-{}", uuid::Uuid::new_v4());
    assert_eq!(task_absent(&name), Ok(true));
}

#[test]
fn a_stopping_marker_without_an_answer_means_the_shim_may_be_down() {
    // Killed after it announced the stop: down.
    assert!(helper_outcome(None, b"stopping\n", b"").unwrap_err().down);
    // Killed before it stopped anything: not down.
    assert!(!helper_outcome(None, b"stale\n", b"").unwrap_err().down);
    // A failure exit is down only with exit 4, marker or not.
    assert!(!helper_outcome(Some(1), b"", b"refused\n").unwrap_err().down);
    assert!(
        !helper_outcome(Some(1), b"stopping\n", b"refused\n")
            .unwrap_err()
            .down
    );
    // The marker never hides the answer after it.
    assert_eq!(
        helper_outcome(Some(0), b"stopping\nrestarted 7 200\n", b""),
        Ok(Outcome::Restarted {
            pid: 7,
            status: 200
        })
    );
    assert!(stopping_marked(b"x\r\nstopping\r\n"));
    assert!(!stopping_marked(b"not stopping\n"));
}

#[test]
fn a_registration_name_must_be_literal() {
    let ok = if cfg!(windows) {
        "Pseudolife Codex Shim"
    } else {
        "pseudolife-codex-shim.service"
    };
    assert!(valid_name(ok));
    for bad in ["", "a/b", r"a\b", "line\nbreak"] {
        assert!(!valid_name(bad), "{bad:?}");
    }
    if cfg!(windows) {
        for bad in ["Shim*", "Shim?", "Shim[1]", "Shim`"] {
            assert!(!valid_name(bad), "{bad:?}");
            assert_eq!(
                command(&["codex".into(), "--name".into(), bad.into()]),
                2,
                "{bad:?}"
            );
        }
    } else {
        assert!(!valid_name("no-suffix"));
        assert_eq!(
            command(&["codex".into(), "--name".into(), "a b.service".into()]),
            2
        );
    }
}

#[test]
fn a_bounded_helper_that_overruns_keeps_what_it_printed() {
    // The child prints the stop marker, then outlives the limit while a
    // grandchild holds its pipes: the timeout returns at once with the
    // marker, without waiting for the grandchild.
    let mut command = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/d", "/c", "echo stopping& ping -n 21 127.0.0.1 >nul"]);
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", "echo stopping; sleep 20"]);
        c
    };
    let started = std::time::Instant::now();
    match super::autostart::bounded_output(&mut command, std::time::Duration::from_secs(2)) {
        Err(super::autostart::Bounded::Timeout { stdout }) => {
            assert!(stopping_marked(&stdout), "{stdout:?}");
        }
        Err(super::autostart::Bounded::Spawn(error)) => panic!("{error}"),
        Ok(output) => panic!("finished: {:?}", output.code),
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
}
