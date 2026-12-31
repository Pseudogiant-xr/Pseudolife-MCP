use super::*;

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("pl job {}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(path.join("ops")).unwrap();
        fs::write(path.join("ops/backup.sh"), "out=pseudolife_memory-x").unwrap();
        fs::write(path.join("ops/backup.ps1"), "$out='pseudolife_memory-x'").unwrap();
        fs::write(path.join("backup.sh"), "tar czf photos.tgz ~/photos").unwrap();
        Self(path)
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_scheduled_backup_of_ours_is_found_by_what_it_runs() {
    let folder = Folder::new();
    let at = folder.0.display();
    for text in [
        "0 3 * * * pseudolife-mcp backup".to_owned(),
        "0 3 * * * /home/x/.local/bin/pseudolife-mcp backup --keep-days 14 >> log 2>&1".to_owned(),
        r#""C:\tools\pseudolife-mcp.exe" backup --out D:\b"#.to_owned(),
        format!("0 3 * * * '{at}/ops/backup.sh' --keep-days 14"),
        format!("0 3 * * * cd \"{at}\" && ops/backup.sh"),
        format!("pwsh.exe -EncodedCommand xx try {{ & '{at}/ops/backup.ps1' -OutDir 'x' }}"),
    ] {
        assert!(runs_our_backup(&text), "{text}");
    }
    for text in [
        // Somebody's own script of that name, and one that is gone.
        format!("0 3 * * * '{at}/backup.sh'"),
        format!("0 3 * * * '{at}/gone/ops/backup.sh'"),
        "0 3 * * * /usr/local/bin/backup.sh".to_owned(),
        "0 3 * * * pseudolife-mcp update --unattended".to_owned(),
        "@reboot pseudolife-mcp backup --schedule".to_owned(),
        "0 3 * * * pseudolife-mcp restore".to_owned(),
    ] {
        assert!(!runs_our_backup(&text), "{text}");
    }
}

#[test]
fn an_entry_of_the_jobs_name_that_somebody_else_made_is_known() {
    let folder = Folder::new();
    let service = folder.0.join("pseudolife-backup.service");
    let timer = folder.0.join("pseudolife-backup.timer");
    let look = || foreign_file(&[(service.clone(), DUE), (timer.clone(), SAID)]);
    assert_eq!(look(), None, "neither is there");
    let ours = backup_service(&job("/x/pseudolife-mcp"), &[]).unwrap();
    fs::write(&service, &ours).unwrap();
    assert_eq!(look(), None, "a removal or a setup was cut off");
    fs::write(&timer, BACKUP_TIMER).unwrap();
    assert_eq!(look(), None);
    // Its hour changed by the user: still the job's.
    fs::write(&timer, BACKUP_TIMER.replace("hourly", "03:00")).unwrap();
    assert_eq!(look(), None);
    fs::write(
        &service,
        "[Service]\nExecStart=/x/ops/backup.sh --mirror /mnt/b\n",
    )
    .unwrap();
    assert_eq!(look(), Some(service.display().to_string()));
    // A timer alone, which starts a unit of another name.
    fs::remove_file(&service).unwrap();
    fs::write(&timer, "[Timer]\nOnCalendar=daily\nUnit=mirror.service\n").unwrap();
    assert_eq!(look(), Some(timer.display().to_string()));
    // Nor is one that cannot be read known to be ours.
    fs::create_dir(&service).unwrap();
    assert_eq!(look(), Some(service.display().to_string()));
}

#[test]
fn a_backup_of_the_jobs_name_elsewhere_counts_unless_it_is_the_jobs_own() {
    let folder = Folder::new();
    let unit = folder.0.join("pseudolife-backup.service");
    let look = || scheduled_file(&folder.0, "service", UNIT, &|_, _| true);
    let script = folder.0.join("ops/backup.sh");
    fs::write(
        &unit,
        format!("[Service]\nExecStart='{}'\n", script.display()),
    )
    .unwrap();
    assert_eq!(look(), Some(unit.display().to_string()));
    fs::write(
        &unit,
        backup_service(&job("/x/pseudolife-mcp"), &[]).unwrap(),
    )
    .unwrap();
    assert_eq!(look(), None);
}

#[test]
fn a_crontab_line_that_is_commented_out_backs_nothing_up() {
    assert!(crontab_runs_ours(
        "MAILTO=x\n0 3 * * * pseudolife-mcp backup\n"
    ));
    assert!(!crontab_runs_ours("  # 0 3 * * * pseudolife-mcp backup\n"));
}

#[test]
fn the_unit_quotes_its_paths_and_the_timer_makes_up_for_missed_runs() {
    let body = backup_service(
        &job("/home/a b/pseudolife-mcp"),
        &[("PSEUDOLIFE_DOCKER", "/opt/100%/docker".to_owned())],
    )
    .unwrap();
    assert!(body.contains("ExecStart=\"/home/a b/pseudolife-mcp\" \"backup\" \"--due\"\n"));
    assert!(body.contains("Environment=\"PSEUDOLIFE_DOCKER=/opt/100%%/docker\"\n"));
    assert!(BACKUP_TIMER.contains("OnCalendar=hourly\nPersistent=true\n"));
}

#[test]
fn the_agent_is_a_property_list_with_its_text_escaped() {
    let body = agent_body(
        &job("/Users/a&b/pseudolife-mcp"),
        &[("DOCKER_HOST", "unix:///x<y".to_owned())],
        "/Users/a&b/log",
    )
    .unwrap();
    assert!(body.contains("<string>/Users/a&amp;b/pseudolife-mcp</string>\n    <string>backup</string>\n    <string>--due</string>"));
    assert!(body.contains("<key>DOCKER_HOST</key>\n    <string>unix:///x&lt;y</string>"));
    assert!(body.contains("<key>RunAtLoad</key>\n  <true/>"));
    assert!(agent_body(&job("/a\nb"), &[], "/log").is_err());
}

#[test]
fn the_windows_task_runs_missed_checks_also_on_battery() {
    let argv = job(r"C:\Program Files\x\pseudolife-mcp.exe");
    let (host, arguments) = backup_action(&argv, &[]).unwrap();
    assert!(host.ends_with(r"\System32\conhost.exe"));
    assert_eq!(
        arguments,
        r#"--headless "C:\Program Files\x\pseudolife-mcp.exe" "backup" "--due""#
    );
    let script = backup_registration(&host, &arguments).unwrap();
    for part in [
        "-StartWhenAvailable",
        "-AllowStartIfOnBatteries",
        "-DontStopIfGoingOnBatteries",
        "-RepetitionInterval (New-TimeSpan -Hours 1)",
        "-RunLevel Limited",
        "-TaskName 'Pseudolife Backup'",
    ] {
        assert!(script.contains(part), "{part}");
    }
    // It leaves another one of this name before it writes its own.
    let looks = "if($there -and \"$($there.Description)\" -notlike 'Pseudolife-MCP daily backup*'){exit 12}";
    assert!(script.find(looks).unwrap() < script.find("Register-ScheduledTask").unwrap());
    assert!(script.contains("-Description 'Pseudolife-MCP daily backup'"));
    let read = task_read();
    assert!(read.contains("-notlike 'Pseudolife-MCP daily backup*'){exit 12}"));
    assert!(read.find("exit 12").unwrap() < read.find("exit 11").unwrap());
}

#[test]
fn an_agent_somebody_disabled_is_known_by_its_label() {
    let listed = "\tdisabled services = {\n\t\t\"org.a\" => disabled\n\t\t\"org.b\" => enabled\n\t\t\"org.c\" => true\n\t\t\"org.a.more\" => false\n\t}\n";
    let disabled = ["org.a", "org.b", "org.c", "org.a.more", "org"];
    assert_eq!(
        disabled.map(|label| agent_disabled(listed, label)),
        [true, false, true, false, false]
    );
    let plist = "<dict> <key>Label</key> org.a  <key>ProgramArguments</key> </dict>";
    assert_eq!(agent_label(plist), Some("org.a"));
    assert_eq!(agent_label("<dict> </dict>"), None);
}
