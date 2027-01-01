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
        backed_up: None.into(),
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
    let version = machine.layout.root.join("000002").join(runtime::BINARY);
    let version = version.display().to_string().replace('\\', "\\\\");
    let whose = |text: &str| unit(&machine, text);
    let service = |start: &str| format!("[Service]\nType=simple\n{start}\n");
    let extractor =
        format!("ExecStart=\"{us}\" \"extractor-shim\" \"claude\" \"--env-file\" \"/e\"");
    let update = format!("ExecStart=\"{us}\" \"update\" \"--unattended\"");
    for ours in [
        extractor.clone(),
        extractor.replace("claude", "codex") + " \"--repo\" \"/r\" \"--receipt-dir\" \"/d\"",
        update.clone(),
        format!("ExecStart=\"{us}\" \"backup\" \"--due\""),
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
            format!("ExecStart=/bin/sh -c \"'{version}' backup\""),
            ours.replace("ExecStart=", "ExecStart=/usr/bin/nice "),
            ours.replace("ExecStart=", "ExecStart=-"),
        ] {
            assert_eq!(whose(&service(&theirs)), Job::More, "{theirs}");
        }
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

/// Everything that a user can build on a service of ours keeps all of it.
#[cfg(unix)]
#[test]
fn a_service_that_the_user_built_on_is_left_alone() {
    use std::os::unix::fs::symlink;
    type Change<'a> = &'a dyn Fn(&Path);
    let top = std::env::temp_dir().join(format!("pl-units-{}", uuid::Uuid::new_v4()));
    let find = |change: Change| {
        let write = |name: &str, text: &str| {
            let path = top.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("a.service", "[Unit]\nAfter=network-online.target\n");
        write("a.timer", "[Timer]\nOnCalendar=daily\n");
        // Others of the user's, one with a similar name.
        write(
            "my-a.service",
            "# after a.service\n[Unit]\nAfter=b.service\n",
        );
        write("b.service.d/x.conf", "[Service]\nNice=5\n");
        std::fs::create_dir_all(top.join("a.service.d")).unwrap();
        for (link, unit) in [("default", "a.service"), ("timers", "a.timer")] {
            let wants = top.join(format!("{link}.target.wants"));
            std::fs::create_dir_all(&wants).unwrap();
            symlink(top.join(unit), wants.join(unit)).unwrap();
        }
        symlink(
            top.join("b.service"),
            top.join("default.target.wants/b.service"),
        )
        .unwrap();
        change(&top);
        let found = built_on(&top, "a");
        std::fs::remove_dir_all(&top).unwrap();
        found
    };
    assert_eq!(find(&|_| {}), None, "what setup wrote");
    let write = |name: &'static str, text: &'static str| {
        move |top: &Path| {
            let path = top.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    };
    let link = |to: &'static str, name: &'static str| {
        move |top: &Path| {
            let path = top.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let _ = std::fs::remove_file(&path);
            symlink(to, path).unwrap();
        }
    };
    assert_eq!(find(&write("a.timer", "[Timer]\nUnit=a.service\n")), None);
    let changes: [(&str, Change); 12] = [
        ("a.timer", &write("a.timer", "[Timer]\nUnit = b.service\n")),
        ("a.timer.d/x.conf", &write("a.timer.d/x.conf", "[Timer]\n")),
        ("a.service.d/x.conf", &write("a.service.d/x.conf", "")),
        ("a.service", &link("/mine/a.service", "a.service")),
        ("a.timer", &link("/mine/gone", "a.timer")),
        ("other.service", &link("a.service", "other.service")),
        (
            "mine.target.wants/a.service",
            &link("../a.service", "mine.target.wants/a.service"),
        ),
        (
            "default.target.wants/a.service",
            &link("/mine/x.service", "default.target.wants/a.service"),
        ),
        ("timers.target.wants/a.timer", &|top: &Path| {
            let path = top.join("timers.target.wants/a.timer");
            std::fs::remove_file(&path).unwrap();
            std::fs::write(path, "[Timer]\n").unwrap();
        }),
        ("c.timer", &write("c.timer", "[Timer]\nUnit=a.service\n")),
        (
            "c.service",
            &write("c.service", "[Unit]\nRequires=b.service a.service\n"),
        ),
        (
            "c.service.d/x.conf",
            &write("c.service.d/x.conf", "[Unit]\nAfter=a.timer\n"),
        ),
    ];
    for (named, change) in changes {
        let found = find(change).unwrap_or_else(|| panic!("{named}: nothing found"));
        assert!(found.starts_with(&format!("{named} ")), "{named}: {found}");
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
    let daily = text.replace(
        "<string>backup</string>",
        "<string>backup</string><string>--due</string>",
    );
    assert_eq!(whose(&daily), Job::Ours, "the daily backup");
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

/// What `ops/install-backup-task.ps1` registers, with its parameters filled in.
fn backup_script() -> String {
    let text = include_str!("../../../../../ops/install-backup-task.ps1").replace("\r\n", "\n");
    let (_, rest) = text.split_once("$template = @'\n").unwrap();
    let (template, _) = rest.split_once("\n'@").unwrap();
    let script = template
        .replace("@LOG@", r"C:\Users\<user>\.pseudolife-mcp\backup.log")
        .replace("@CHECKOUT@", r"C:\it''s")
        .replace("@SCRIPT@", r"C:\it''s\ops\backup.ps1")
        .replace("@OUTDIR@", r"C:\it''s\data\backups")
        .replace("@WAIT@", "600");
    assert!(!script.contains('@'), "{script}");
    script
}

/// The forms of it from earlier releases, which did not have every part.
fn older_backup_scripts(now: &str) -> impl Iterator<Item = String> {
    let without = |script: &str, from: &str, to: &str| {
        let (before, rest) = script.split_once(from).unwrap();
        let (_, after) = rest.split_once(to).unwrap();
        format!("{before}{to}{after}")
    };
    let waits = without(now, "$checkout = ", "$deadline = ")
        .replace(r" -OutDir 'C:\it''s\data\backups'", "");
    let first = without(&waits, "$deadline = ", "try { &");
    [waits, first].into_iter()
}

/// What `ops/install-cache-retention.ps1` registers, now and in its earlier
/// forms. It puts the text together from strings, one on each line.
fn cache_scripts() -> impl Iterator<Item = String> {
    let text = include_str!("../../../../../ops/install-cache-retention.ps1");
    let (_, rest) = text.split_once("$inner = ").unwrap();
    let (lines, _) = rest.split_once("$encoded = ").unwrap();
    let mut now: String = lines
        .lines()
        .map(|line| line.trim().trim_end_matches('+').trim())
        .map(|line| line.strip_prefix('"').unwrap().strip_suffix('"').unwrap())
        .collect();
    for (from, to) in [
        ("`$", "$"),
        ("$(Quote $stateDir)", r"'C:\Users\<user>\.pseudolife-mcp'"),
        ("$(Quote $script)", r"'C:\it''s\ops\prune-build-cache.ps1'"),
        (
            "$(Quote $missing)",
            r"'FAILED: the retention script is missing: C:\it''s\ops\prune-build-cache.ps1. Re-run ops\install-cache-retention.ps1 from the permanent checkout.'",
        ),
        (
            "$(Quote $runLog)",
            r"'C:\Users\<user>\.pseudolife-mcp\cache-retention-last.log'",
        ),
        ("$MaxAgeHours", "168"),
        ("$MaxUsedSpaceGB", "20"),
    ] {
        assert!(now.contains(from), "{from}: {now}");
        now = now.replace(from, to);
    }
    let (start, _) = now.split_once("$code = 0;").unwrap();
    let run = r"& 'C:\it''s\ops\prune-build-cache.ps1' -MaxAgeHours 168 -MaxUsedSpaceGB 20";
    let log = r"'C:\Users\<user>\.pseudolife-mcp\cache-retention-last.log'";
    let second = format!(
        "{start}{run} -PruneDanglingImages *>&1 | Out-File -Encoding utf8 {log}; $code = $LASTEXITCODE; ((Get-Date -Format o) + ' exit ' + $code) | Out-File -Append -Encoding utf8 {log}; exit $code"
    );
    [now, second, run.to_owned()].into_iter()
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
    // The scripts of `ops/` write these; one that was changed is only named.
    let encoded = crate::cli::update::schedules::backup_job::encoded;
    let registered = |script: &str| {
        let words = encoded(script);
        let (_, script) = words.split_once("-EncodedCommand ").unwrap();
        xml(
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            &format!("-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {script}"),
        )
    };
    let daily = "Pseudolife-MCP daily backup";
    let weekly = "Pseudolife-MCP Docker cache retention";
    let backup = &backup_script();
    let mine = "& 'C:\\mine.ps1'";
    for (name, script) in std::iter::once((daily, backup.clone()))
        .chain(older_backup_scripts(backup).map(|script| (daily, script)))
        .chain(cache_scripts().map(|script| (weekly, script)))
    {
        let whose = |script: &str| task(&machine, name, &registered(script));
        assert_eq!(whose(&script), Task::Script, "{script}");
        // A checkout of Windows has these line ends.
        assert_eq!(whose(&script.replace('\n', "\r\n")), Task::Script);
        // The user's own line before it, after it and in it.
        let (most, last) = script.rsplit_once(['\n', ';']).unwrap_or((mine, &script));
        for changed in [
            format!("{mine}\n{script}"),
            format!("{script}\n{mine}"),
            format!("{script}; {mine}"),
            format!("{most};{mine};{last}"),
            script.replace(".ps1' -", ".ps1' -Mine -"),
            script.replace("' -", "' + (mine) -"),
        ] {
            if changed != script {
                assert_eq!(whose(&changed), Task::Named, "{changed}");
            }
        }
    }
    let written = registered(backup);
    let second = written.replace("</Exec>", "</Exec><Exec><Command>mine.exe</Command></Exec>");
    let longer = written.replace("</Arguments>", " -Mine</Arguments>");
    let another = written.replace("pwsh.exe", "tool.exe");
    for changed in [second, longer, another] {
        assert_eq!(task(&machine, daily, &changed), Task::Named, "{changed}");
    }
    for (name, call, whose) in [
        // Not encoded, so not as the script writes it.
        (
            "Pseudolife-MCP daily backup",
            backup.replace('<', "&lt;").replace('>', "&gt;"),
            Task::Named,
        ),
        ("Pseudolife-MCP daily backup", mine.into(), Task::Named),
        ("My backup", mine.into(), Task::Other),
    ] {
        assert_eq!(
            task(&machine, name, &xml("pwsh.exe", &call)),
            whose,
            "{name}"
        );
    }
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
    let backup = |program: &str, arguments: &str| {
        format!(
            "<Task><Actions><Exec><Command>C:\\WINDOWS\\System32\\conhost.exe</Command><Arguments>--headless \"{program}\" {arguments}</Arguments></Exec></Actions></Task>"
        )
    };
    let extractor = crate::extractor_shim::restart::tests::claude_task(launcher);
    let whose = |xml: &str| task(&machine, "Mine now", xml);
    assert_eq!(whose(&update), Task::Scheduled);
    assert_eq!(whose(&update.replace("T04:30", "T21:00")), Task::Scheduled);
    // The daily backup, as it is and with settings of its own.
    let longer = |set: &str, more: &str| {
        use crate::cli::update::schedules::backup_job::encoded;
        encoded(&format!(
            "{set}& '{launcher}' 'backup' '--due'{more};exit $LASTEXITCODE"
        ))
    };
    let script = |set: &str| longer(set, "");
    let shell = format!(r"C:\Windows\{}", crate::windows_powershell::PROGRAM);
    let shell = shell.as_str();
    let set = "$env:PSEUDOLIFE_MCP_DATA_DIR='C:\\d';$env:DOCKER_HOST='h';$env:PSEUDOLIFE_DOCKER='C:\\docker.exe';";
    for (program, arguments, want) in [
        (launcher, "\"backup\" \"--due\"".into(), Task::Scheduled),
        (shell, script(set), Task::Scheduled),
        (launcher, "\"backup\"".into(), Task::More),
        (
            launcher,
            "\"backup\" \"--due\" \"--mine\"".into(),
            Task::More,
        ),
        (shell, script("$env:MINE='1';"), Task::More),
        (shell, script(&format!("{set}mine;")), Task::More),
        (shell, longer(set, ";mine"), Task::More),
        (shell, longer(set, " '--mine'"), Task::More),
        (r"C:\mine\x.exe", "\"backup\" \"--due\"".into(), Task::Other),
    ] {
        let xml = backup(program, &arguments);
        assert_eq!(whose(&xml), want, "{xml}");
    }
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
            (&update, Task::Scheduled),
            (&extractor, Task::Extractor("claude")),
        ] {
            let changed_task = task.replace(from, to);
            if changed_task == *task {
                // The extractor's program is only in its encoded script.
                assert!(from == launcher && own != Task::Scheduled);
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
