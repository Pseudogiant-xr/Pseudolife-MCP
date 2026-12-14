//! The `telemetry report` option grammar. Strict: an unknown option, a missing
//! value or a second action is a usage error that names the problem, never a
//! guess (the report reads a whole bank, so a misread window is not cheap).
use std::ffi::OsString;

pub(super) const USAGE: &str =
    "usage: pseudolife-mcp telemetry report [-h] [--since SINCE] [--until UNTIL] [--out OUT]";

#[derive(Debug, PartialEq)]
pub(super) struct Options {
    pub since: Option<f64>,
    pub until: Option<f64>,
    pub out: Option<String>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Action {
    Help,
    Report(Options),
    Error(String),
}

fn error(message: impl std::fmt::Display) -> Action {
    Action::Error(format!(
        "{USAGE}\npseudolife-mcp telemetry: error: {message}"
    ))
}

/// `value` of `--name value` or `--name=value`. A following token that starts
/// with `-` is the next option, not a value (`--out --help` is a missing value,
/// never a file called `--help`); a value that starts with `-` is written
/// `--name=-value`.
fn take<'a>(
    name: &str,
    inline: Option<&'a str>,
    rest: &mut std::slice::Iter<'a, &'a str>,
) -> Result<&'a str, Action> {
    match inline {
        Some(value) => Ok(value),
        None => match rest.next().copied() {
            Some(value) if !value.starts_with('-') => Ok(value),
            _ => Err(error(format!("argument {name}: expected one argument"))),
        },
    }
}

pub(super) fn parse(arguments: &[OsString]) -> Action {
    let Some(tokens) = arguments
        .iter()
        .map(|argument| argument.to_str())
        .collect::<Option<Vec<_>>>()
    else {
        return Action::Error(
            "pseudolife-mcp telemetry: arguments contain non-Unicode text; supply Unicode arguments and paths".into(),
        );
    };
    let mut iter = tokens.iter();
    match iter.next().copied() {
        None => return error("the following arguments are required: action (use: report)"),
        Some("-h" | "--help") => return Action::Help,
        Some("report") => {}
        Some(other) => {
            return error(format!(
                "argument action: invalid choice: '{}' (the only action is 'report')",
                other.escape_debug()
            ));
        }
    }
    let mut options = Options {
        since: None,
        until: None,
        out: None,
    };
    while let Some(token) = iter.next().copied() {
        let (name, inline) = match token.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (token, None),
        };
        match name {
            "-h" | "--help" => return Action::Help,
            "--since" | "--until" => {
                let value = match take(name, inline, &mut iter) {
                    Ok(value) => value,
                    Err(action) => return action,
                };
                let Some(time) = super::super::args::time(value) else {
                    return error(format!(
                        "argument {name}: expected epoch seconds or an ISO 8601 date/time"
                    ));
                };
                if name == "--since" {
                    options.since = Some(time);
                } else {
                    options.until = Some(time);
                }
            }
            "--out" => {
                let value = match take(name, inline, &mut iter) {
                    Ok(value) => value,
                    Err(action) => return action,
                };
                if value.is_empty() {
                    return error("argument --out: expected a file path, got an empty value");
                }
                options.out = Some(value.to_owned());
            }
            _ => return error(format!("unrecognized arguments: {token}")),
        }
    }
    Action::Report(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(values: &[&str]) -> Action {
        let arguments: Vec<OsString> = values.iter().map(OsString::from).collect();
        parse(&arguments)
    }

    #[test]
    fn report_takes_a_window_and_an_output_path() {
        assert_eq!(
            parse_strs(&[
                "report",
                "--since",
                "100",
                "--until=200.5",
                "--out",
                "r.jsonl"
            ]),
            Action::Report(Options {
                since: Some(100.0),
                until: Some(200.5),
                out: Some("r.jsonl".into()),
            })
        );
        assert_eq!(
            parse_strs(&["report"]),
            Action::Report(Options {
                since: None,
                until: None,
                out: None,
            })
        );
    }

    #[test]
    fn iso_times_parse_and_a_bad_time_is_named() {
        let Action::Report(options) = parse_strs(&["report", "--since", "2026-12-01T00:00:00Z"])
        else {
            panic!("an ISO date parses");
        };
        assert_eq!(options.since, Some(1_796_083_200.0));
        let Action::Error(message) = parse_strs(&["report", "--since", "yesterday"]) else {
            panic!("a word is not a time");
        };
        assert!(message.contains("argument --since: expected epoch seconds or an ISO 8601"));
    }

    #[test]
    fn help_is_found_before_or_after_the_action() {
        assert_eq!(parse_strs(&["--help"]), Action::Help);
        assert_eq!(parse_strs(&["report", "-h"]), Action::Help);
        assert_eq!(
            parse_strs(&["report", "--since", "1", "--help"]),
            Action::Help
        );
    }

    #[test]
    fn near_misses_are_usage_errors_that_name_the_cause() {
        for (arguments, expected) in [
            (vec![], "the following arguments are required: action"),
            (vec!["stats"], "invalid choice: 'stats'"),
            (vec!["report", "--bogus"], "unrecognized arguments: --bogus"),
            (vec!["report", "extra"], "unrecognized arguments: extra"),
            (
                vec!["report", "--since"],
                "argument --since: expected one argument",
            ),
            (
                vec!["report", "--out"],
                "argument --out: expected one argument",
            ),
            (vec!["report", "--out", ""], "--out: expected a file path"),
            (
                vec!["report", "--out", "--help"],
                "argument --out: expected one argument",
            ),
            (
                vec!["report", "--since", "--until", "5"],
                "argument --since: expected one argument",
            ),
        ] {
            let Action::Error(message) = parse_strs(&arguments) else {
                panic!("{arguments:?} is a usage error");
            };
            assert!(message.contains(expected), "{arguments:?}: {message}");
            assert!(message.starts_with(USAGE));
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_arguments_are_refused() {
        use std::os::unix::ffi::OsStringExt;
        let arguments = vec![OsString::from("report"), OsString::from_vec(vec![0xff])];
        let Action::Error(message) = parse(&arguments) else {
            panic!("non-Unicode text is refused");
        };
        assert!(message.contains("non-Unicode"));
    }
}
