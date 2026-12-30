use super::*;
use crate::runtime::Layout;

fn machine() -> Machine {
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
    assert_eq!(
        service(&format!("ExecStart=\"{us}\" \"wait-mail\"")),
        Job::Other
    );
}

#[test]
fn a_mac_job_is_known_by_what_it_starts() {
    let text = "<plist><dict>\n<key>Label</key>\n<string>org.example.a&amp;b</string>\n<key>ProgramArguments</key>\n<array>\n<string>/p/bin/pseudolife-mcp</string>\n<string>backup</string>\n</array></dict></plist>";
    let (label, words) = agent(text).unwrap();
    assert_eq!(label, "org.example.a&b");
    assert_eq!(words, ["/p/bin/pseudolife-mcp", "backup"]);
    if !cfg!(windows) {
        assert!(runs_a_job(&machine(), &words));
    }
    assert!(agent("bplist00").is_none());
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
