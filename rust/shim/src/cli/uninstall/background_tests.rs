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

#[test]
fn a_service_is_known_by_what_it_starts() {
    let machine = machine();
    let us = machine
        .layout
        .launcher
        .display()
        .to_string()
        .replace('\\', "\\\\");
    let service = |lines: &str| unit(&machine, &format!("[Service]\nType=simple\n{lines}\n"));
    let own = format!("ExecStart=\"{us}\" \"extractor-shim\" \"claude\" \"--env-file\" \"/e\"");
    assert_eq!(service(&own), Job::Ours);
    assert_eq!(
        service(&format!("ExecStart=\"{us}\" \"update\" \"--unattended\"")),
        Job::Ours
    );
    assert_eq!(
        service(&format!("ExecStartPre=/bin/mount /m\n{own}")),
        Job::More
    );
    assert_eq!(
        service("ExecStart=/other/pseudolife-mcp extractor-shim claude"),
        Job::Other
    );
    // A person's own service that uses the program in another way.
    for theirs in [
        format!("ExecStart=\"{us}\" \"backup\" \"--keep-days\" \"9\""),
        format!("ExecStart=/usr/bin/nice \"{us}\" \"update\""),
    ] {
        assert_eq!(service(&theirs), Job::More, "{theirs}");
    }
}

/// One line of the user's own in a service or timer of ours keeps it.
#[test]
fn a_service_with_one_added_or_changed_line_is_the_users() {
    let service = "[Unit]\nDescription=Pseudolife-MCP unattended client update\n\n[Service]\nType=oneshot\nEnvironment=\"XDG_DATA_HOME=/d\"\nEnvironment=\"PSEUDOLIFE_MCP_TOKEN_FILE=/t\"\nExecStart=\"/p/bin/x\" \"update\"\nSuccessExitStatus=3 4\n";
    let timer = "[Unit]\nDescription=Pseudolife-MCP unattended client update (daily)\n\n[Timer]\nOnCalendar=*-*-* 04:30:00\nPersistent=true\nRandomizedDelaySec=300\n\n[Install]\nWantedBy=timers.target\n";
    let extractor = "[Unit]\nDescription=Native codex extractor CLI shim\nAfter=network-online.target\n\n[Service]\nExecStart=\"/p/bin/x\"\nRestart=on-failure\nRestartSec=60\nStandardOutput=null\nStandardError=journal\n\n[Install]\nWantedBy=default.target\n";
    for text in [service, timer, extractor] {
        assert!(as_written(text), "{text}");
    }
    for line in [
        "Nice=5",
        "# mine",
        "Environment=\"HTTPS_PROXY=http://proxy.example.com\"",
        "RestartSec=1",
        "OnCalendar=Mon *-*-* 04:30:00",
        "After=docker.service",
    ] {
        assert!(!as_written(&format!("{service}{line}\n")), "{line}");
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
    // What the retired tunnel's setup wrote.
    let tunnel = text.replace("<string>backup<", "<string>tunnel<").replace(
        "<key>Label</key>",
        "<key>RunAtLoad</key><true/><key>PseudolifeTunnelOwner</key><string>x</string><key>Label</key>",
    );
    assert_eq!(whose(&tunnel), Job::Ours);
    let changed = tunnel.replace(
        "<key>RunAtLoad",
        "<key>Nice</key><integer>5</integer><key>RunAtLoad",
    );
    assert_eq!(whose(&changed), Job::More);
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
        Task::More
    );
    assert_eq!(
        task(
            &machine,
            "Pseudolife-MCP daily backup",
            &xml("pwsh.exe", "")
        ),
        Task::More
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
