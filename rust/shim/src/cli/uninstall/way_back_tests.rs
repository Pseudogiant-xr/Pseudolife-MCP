//! The lines that the output and the README tell people to run, run as they
//! are printed: in `sh`, and on Windows in PowerShell.
use super::*;

/// The commands of a text are its lines with two spaces before them.
fn run(text: &str, folder: &Path) {
    let lines: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("  "))
        .filter(|line| !line.starts_with("git "))
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    let mut shell = if cfg!(windows) {
        let root = std::env::var_os("SystemRoot").unwrap();
        let program = Path::new(&root).join(crate::windows_powershell::PROGRAM);
        let mut shell = std::process::Command::new(program);
        shell.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy"]);
        shell.args(["Bypass", "-Command", &lines.join("\n")]);
        shell
    } else {
        let mut shell = std::process::Command::new("sh");
        shell.args(["-ec", &lines.join("\n")]);
        shell
    };
    let ran = shell.current_dir(folder).output().unwrap();
    assert!(
        ran.status.success() && ran.stderr.is_empty(),
        "{lines:?}: {ran:?}"
    );
}

/// PowerShell takes a typographic apostrophe for a quote, too.
#[test]
fn the_way_back_works_as_it_is_printed() {
    let base = std::env::temp_dir().join(format!(
        "pl it's O\u{2019}Brien $HOME {}",
        uuid::Uuid::new_v4()
    ));
    let mut machine = crate::cli::uninstall::background::test_machine();
    machine.home = base.join("home");
    std::fs::create_dir_all(folder(&machine)).unwrap();
    std::fs::write(folder(&machine).join(kept_bank::PASSWORD), "the password").unwrap();
    let checkout = base.join("Pseudolife-MCP");
    let ops = checkout.join("ops");
    std::fs::create_dir_all(&ops).unwrap();
    std::fs::create_dir_all(checkout.join("rust/shim")).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    std::fs::write(
        checkout.join("rust/shim/Cargo.toml"),
        format!("[package]\nname = \"pseudolife-stdio\"\nversion = \"{version}\"\n"),
    )
    .unwrap();
    let installer = ops.join(INSTALLER);
    if cfg!(windows) {
        std::fs::write(&installer, "Set-Content \"$PSScriptRoot\\ran\" yes\n").unwrap();
    } else {
        // Written by another process: Linux runs no script that a process
        // just starting beside this one still has open.
        let text = "printf '#!/bin/sh\\necho yes > \"${0%%/*}/ran\"\\n' > \"$1\"; chmod 755 \"$1\"";
        let mut shell = std::process::Command::new("sh");
        shell.args(["-c", text, "sh"]).arg(&installer);
        assert!(shell.status().unwrap().success());
    }
    let record = Record {
        checkout: Some(checkout),
        backup: Some(Backup::default()),
        ..Record::default()
    };
    let ran = || {
        let settings = std::fs::read_to_string(ops.join(".env")).unwrap_or_default();
        assert_eq!(settings, "the password");
        std::fs::remove_file(ops.join("ran")).unwrap();
        std::fs::remove_file(ops.join(".env")).unwrap();
    };
    run(&way_back(&machine, &record), &base);
    ran();
    // The README also says what to do without that folder.
    let all = read_me(&machine, &record).unwrap();
    let (_, cloned) = all
        .split_once("If the folder that you installed from is gone:")
        .unwrap();
    let (cloned, _) = cloned.split_once("TO DELETE").unwrap();
    assert!(cloned.contains(&format!("git clone {REPOSITORY}\n")));
    run(cloned, &base);
    ran();
    // No release starts a bank that was built here.
    let built = Record {
        start: Some("docker compose up".into()),
        ..record
    };
    let all = read_me(&machine, &built).unwrap();
    assert!(all.contains("  docker compose up\n"), "{all}");
    for wrong in ["git clone", INSTALLER] {
        assert!(!all.contains(wrong), "{wrong}: {all}");
    }
    std::fs::remove_dir_all(base).unwrap();
}
