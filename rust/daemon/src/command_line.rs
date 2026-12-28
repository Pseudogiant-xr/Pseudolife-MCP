//! Help and refusals for the daemon's arguments, settled before anything
//! reads the environment or the bank. An argument the daemon did not know
//! used to be ignored, so `--help` or a mistyped command started a daemon.

use std::ffi::OsString;

const HELP: &str = "\
usage: pseudolife-daemon [serve | <command>]

With no argument, or with serve, it starts the memory daemon on the bank
PSEUDOLIFE_MCP_DATABASE_URL names.

commands:
  check-config                     report whether this daemon supports the
                                   configuration, without opening the bank
  provision models [--if-missing]  download the pinned search models
  provision pdfium                 download the pinned library that reads PDFs
  migrate-flat-config              used by pseudolife-mcp migrate-flat

Backup, update, board-audit and the other operator commands belong to the
client: pseudolife-mcp --help
";

const COMMANDS: [&str; 4] = ["serve", "check-config", "provision", "migrate-flat-config"];

/// The exit code and text that end the process here, or `None` to go on:
/// to the command named, or without one to start the daemon.
pub fn answer(args: &[OsString]) -> Option<(i32, String)> {
    let first = args.first()?;
    let known = COMMANDS.iter().any(|command| first == command);
    let help = |arg: &OsString| arg == "--help" || arg == "-h";
    if first == "help" || help(first) || (known && args[1..].iter().any(help)) {
        return Some((0, HELP.to_owned()));
    }
    let reason = if !known {
        format!("unknown command {first:?}")
    } else if first == "serve" && args.len() > 1 {
        "serve takes no arguments".to_owned()
    } else {
        return None;
    };
    Some((
        2,
        format!("pseudolife-daemon: {reason}; nothing was started.\n\n{HELP}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(args: &[&str]) -> Option<(i32, String)> {
        answer(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn what_launchers_run_goes_on() {
        for args in [
            &[][..],
            &["serve"],
            &["check-config"],
            &["provision", "pdfium"],
            &["provision", "models", "--if-missing"],
            &["migrate-flat-config", "12"],
        ] {
            assert_eq!(asked(args), None, "{args:?}");
        }
    }

    #[test]
    fn help_is_answered_for_the_daemon_and_each_command() {
        assert_eq!(asked(&["help"]), Some((0, HELP.to_owned())));
        for flag in ["--help", "-h"] {
            assert_eq!(asked(&[flag]), Some((0, HELP.to_owned())));
            for command in COMMANDS {
                assert_eq!(asked(&[command, flag]), Some((0, HELP.to_owned())));
            }
        }
    }

    /// `board-audit --help` too: exit 0 would say the daemon has the command.
    #[test]
    fn anything_else_is_refused_and_starts_nothing() {
        for args in [
            &["board-audit", "--help"][..],
            &["check-confg"],
            &["--port", "8765"],
            &["serve", "--port", "8765"],
            &[""],
        ] {
            let (code, text) = asked(args).unwrap_or_else(|| panic!("{args:?} went on"));
            assert_eq!(code, 2, "{args:?}");
            assert!(text.contains("nothing was started"), "{text}");
            assert!(text.contains("pseudolife-mcp --help"), "{text}");
        }
    }
}
