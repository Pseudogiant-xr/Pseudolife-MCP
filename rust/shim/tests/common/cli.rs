use std::{path::Path, process::Command};

pub fn native_text(text: &str) -> Vec<u8> {
    if cfg!(windows) {
        text.replace('\n', "\r\n").into_bytes()
    } else {
        text.as_bytes().to_vec()
    }
}

pub fn cleared_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command.env_clear();
    for name in ["SYSTEMROOT", "WINDIR"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

/// Copies the program `from` to `to`, to be started there.
///
/// On Unix `cp` writes the copy, so this process never has it open for
/// writing. A child that another test starts meanwhile would inherit that
/// descriptor until its own exec, and Linux refuses to start a file that
/// anybody has open for writing (ETXTBSY, "Text file busy").
#[allow(dead_code)] // not every test program that includes this file copies one
pub fn copy_program(from: impl AsRef<Path>, to: &Path) {
    let from = from.as_ref();
    if cfg!(unix) {
        let status = Command::new("cp").arg(from).arg(to).status().unwrap();
        assert!(status.success(), "cp {} {}", from.display(), to.display());
    } else {
        std::fs::copy(from, to).unwrap();
    }
}
