use super::*;
use crate::runtime::Layout;

pub(in crate::cli::uninstall) fn machine() -> Machine {
    let base = if cfg!(windows) { "C:\\p" } else { "/p" };
    let base = PathBuf::from(base);
    Machine {
        home: base.clone(),
        layout: Layout {
            root: base.join("runtimes"),
            launcher: base.join("bin").join(crate::runtime::BINARY),
            user_bin: None,
            user_path: false,
        },
        data: base.join("data"),
    }
}

/// One rule for every job: what it starts decides, and nothing else in it.
#[test]
fn a_service_is_ours_as_long_as_it_starts_what_we_wrote() {
    let machine = machine();
    let us = machine
        .layout
        .launcher
        .display()
        .to_string()
        .replace('\\', "\\\\");
    let whose = |text: &str| unit(&machine, &[text.to_owned()]);
    let service = |start: &str| format!("[Service]\nType=simple\n{start}\n");
    let extractor =
        format!("ExecStart=\"{us}\" \"extractor-shim\" \"claude\" \"--env-file\" \"/e\"");
    let update = format!("ExecStart=\"{us}\" \"update\" \"--unattended\"");
    for ours in [
        extractor.clone(),
        extractor.replace("claude", "codex") + " \"--repo\" \"/r\" \"--receipt-dir\" \"/d\"",
        update.clone(),
        format!("{update} \"--daemon-url\" \"http://127.0.0.1:8765\""),
        format!(
            "ExecStart=\"{us}\" \"tunnel\" \"run\" \"--profile\" \"a\" \"--profile-dir\" \"/t\""
        ),
    ] {
        assert_eq!(whose(&service(&ours)), Job::Ours, "{ours}");
        // The user's own time, limits, variables and notes go with it.
        for line in [
            "RestartSec=5",
            "Nice=5",
            "# mine",
            "Environment=\"HTTPS_PROXY=http://proxy.example.com\"",
        ] {
            assert_eq!(whose(&service(&format!("{line}\n{ours}"))), Job::Ours);
        }
        for theirs in [
            format!("ExecStartPre=/bin/mount /m\n{ours}"),
            format!("{ours}\nExecStopPost=/bin/umount /m"),
            format!("{ours} \"--mine\""),
            ours.replace("ExecStart=", "ExecStart=/usr/bin/nice "),
            ours.replace("ExecStart=", "ExecStart=-"),
        ] {
            assert_eq!(whose(&service(&theirs)), Job::More, "{theirs}");
        }
        // An addition of the user's counts like a line of the file.
        let added = |text: &str| unit(&machine, &[service(&ours), format!("[Service]\n{text}\n")]);
        assert_eq!(added("RestartSec=5"), Job::Ours);
        assert_eq!(added("ExecStart=\nExecStart=/mine"), Job::More);
    }
    for theirs in [
        format!("ExecStart=\"{us}\" \"backup\" \"--keep-days\" \"9\""),
        format!("ExecStart=/bin/bash -c \"{us} update --unattended\""),
        format!("ExecStart=\"{us}\" \"extractor-shim\" \"claude\""),
    ] {
        assert_eq!(whose(&service(&theirs)), Job::More, "{theirs}");
    }
    for other in [
        "ExecStart=/other/pseudolife-mcp extractor-shim claude --env-file /e",
        "ExecStart=/usr/bin/docker exec pseudolife-mcp-daemon true",
    ] {
        assert_eq!(whose(&service(other)), Job::Other, "{other}");
    }
}

#[test]
fn a_mac_job_is_known_by_what_it_starts() {
    let text = "<plist><dict>\n<key>Label</key>\n<string>org.example.a&amp;b</string>\n<key>ProgramArguments</key>\n<array>\n<string>/p/bin/pseudolife-mcp</string>\n<string>backup</string>\n</array></dict></plist>";
    let (label, words) = agent(text).unwrap();
    assert_eq!(label, "org.example.a&b");
    assert_eq!(words, ["/p/bin/pseudolife-mcp", "backup"]);
    assert!(agent("bplist00").is_none());
    if cfg!(windows) {
        return;
    }
    let whose = |text: &str| mac_job(&machine(), text).unwrap().1;
    assert_eq!(whose(text), Job::More, "the user's own backup");
    // What the retired tunnel's setup wrote, also with a setting changed.
    let tunnel = text.replace(
        "<string>backup</string>",
        "<string>tunnel</string><string>run</string><string>--profile</string><string>a</string>",
    );
    assert_eq!(whose(&tunnel), Job::Ours);
    let add = |keys: &str| tunnel.replace("<key>Label", &format!("{keys}<key>Label"));
    let nice = add("<key>Nice</key><integer>5</integer>");
    assert_eq!(whose(&nice), Job::Ours);
    let program = add("<key>Program</key><string>/mine</string>");
    assert_eq!(whose(&program), Job::More);
    let longer = tunnel.replace("<string>a<", "<string>a</string><string>--mine<");
    assert_eq!(whose(&longer), Job::More);
    let other = text.replace("/p/bin/pseudolife-mcp", "/other");
    assert_eq!(whose(&other), Job::Other);
}

#[test]
fn a_task_that_no_installer_wrote_is_only_named() {
    let machine = machine();
    let us = machine.layout.launcher.display().to_string();
    let xml = |command: &str, arguments: &str| {
        format!(
            "<Task><Actions><Exec><Command>{command}</Command><Arguments>{arguments}</Arguments></Exec></Actions></Task>"
        )
    };
    assert_eq!(
        task(
            &machine,
            "nightly",
            &xml("cmd.exe", &format!("/c {us} update"))
        ),
        Task::More
    );
    assert_eq!(
        task(&machine, "Pseudolife Claude Shim", &xml("x", "")),
        Task::Named
    );
    assert_eq!(
        task(
            &machine,
            "Pseudolife-MCP daily backup",
            &xml("pwsh.exe", "")
        ),
        Task::Named
    );
    assert_eq!(
        task(&machine, "Defrag", &xml("defrag.exe", "")),
        Task::Other
    );
}

/// By the conductor's ruling a task is ours by its action alone: another start
/// time does not keep it, anything more in what it runs does.
#[test]
fn a_task_is_ours_as_long_as_it_runs_what_we_wrote() {
    let launcher = r"C:\p\bin\pseudolife-mcp.exe";
    let mut machine = machine();
    machine.layout.launcher = PathBuf::from(launcher);
    let update = format!(
        "<Task><Triggers><CalendarTrigger><StartBoundary>2026-12-31T04:30:00</StartBoundary></CalendarTrigger></Triggers><Actions Context=\"Author\"><Exec><Command>{launcher}</Command><Arguments>\"update\" \"--unattended\" \"--daemon-url\" \"http://127.0.0.1:8765\"</Arguments></Exec></Actions></Task>"
    );
    let extractor = crate::extractor_shim::restart::tests::claude_task(launcher);
    let whose = |xml: &str| task(&machine, "Mine now", xml);
    assert_eq!(whose(&update), Task::Update);
    assert_eq!(whose(&update.replace("T04:30", "T21:00")), Task::Update);
    assert_eq!(whose(&extractor), Task::Extractor("claude"));
    let logon = "<Triggers><LogonTrigger/></Triggers><Actions ";
    assert_eq!(
        whose(&extractor.replace("<Actions ", logon)),
        Task::Extractor("claude")
    );
    for (changed, from, to) in [
        ("another program", launcher, r"C:\mine\log-it.exe"),
        (
            "an added argument",
            "</Arguments>",
            " \"--now\"</Arguments>",
        ),
        (
            "a second program",
            "</Actions>",
            "<Exec><Command>calc.exe</Command></Exec></Actions>",
        ),
        (
            "a program of the user's before ours",
            "<Exec>",
            "<Exec><Command>calc.exe</Command></Exec><Exec>",
        ),
        (
            "a second action",
            "</Actions>",
            "<ComHandler><ClassId>x</ClassId></ComHandler></Actions>",
        ),
        (
            "a folder",
            "</Exec>",
            "<WorkingDirectory>C:\\mine</WorkingDirectory></Exec>",
        ),
    ] {
        for (task, own) in [
            (&update, Task::Update),
            (&extractor, Task::Extractor("claude")),
        ] {
            let changed_task = task.replace(from, to);
            if changed_task == *task {
                // The extractor's program is only in its encoded script.
                assert!(from == launcher && own != Task::Update);
                continue;
            }
            let found = whose(&changed_task);
            if from == launcher {
                assert_eq!(found, Task::Other, "{changed}");
            } else {
                assert_eq!(found, Task::More, "{changed}: {own:?}");
            }
        }
    }
}
