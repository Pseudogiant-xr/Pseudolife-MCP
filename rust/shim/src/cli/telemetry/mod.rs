//! `pseudolife-mcp telemetry report`: skeleton, so the tests can be watched fail.
mod args;

use std::{ffi::OsString, io::Write};

const HELP: &str = include_str!("help.txt");

pub fn run(arguments: Vec<OsString>) -> u8 {
    match args::parse(&arguments) {
        args::Action::Help => {
            let mut out = std::io::stdout().lock();
            if out
                .write_all(&super::text_bytes(HELP))
                .and_then(|()| out.flush())
                .is_ok()
            {
                0
            } else {
                120
            }
        }
        args::Action::Error(message) => {
            crate::stderrln!("{message}");
            2
        }
        args::Action::Report(_) => {
            crate::stderrln!("pseudolife-mcp telemetry: report is not implemented yet");
            2
        }
    }
}
