//! ArgumentParser grammar and formatting for backup's options.
use std::{
    ffi::OsString,
    path::{Component, Path, PathBuf},
};

pub(super) struct Args {
    pub data_dir: Option<std::path::PathBuf>,
    pub out: Option<std::path::PathBuf>,
    /// `--keep-days`, when it was given.
    pub keep_days: Option<f64>,
    /// The Docker bank's selectors; any of them chooses the Docker tier.
    pub container: Option<String>,
    pub daemon_container: Option<String>,
    pub db: Option<String>,
    pub user: Option<String>,
    pub db_port: Option<i128>,
    /// What to do about the daily job instead of backing up now.
    pub job: Option<Job>,
}

/// The daily job's options; only one of them at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Job {
    Schedule,
    Unschedule,
    Due,
}

impl Job {
    pub(super) fn option(self) -> &'static str {
        match self {
            Self::Schedule => "--schedule",
            Self::Unschedule => "--unschedule",
            Self::Due => "--due",
        }
    }
}

impl Args {
    /// Whether any Docker selector was given.
    pub fn docker(&self) -> bool {
        self.container.is_some()
            || self.daemon_container.is_some()
            || self.db.is_some()
            || self.user.is_some()
            || self.db_port.is_some()
    }
}
pub(super) enum Parsed {
    Args(Args),
    Help,
    Error(String),
}
/// argparse's option strings in registration order (an ambiguity message
/// lists its matches in this order).
const OPTIONS: [&str; 12] = [
    "--help",
    "--data-dir",
    "--out",
    "--keep-days",
    "--container",
    "--daemon-container",
    "--db",
    "--user",
    "--db-port",
    "--schedule",
    "--unschedule",
    "--due",
];

pub(in crate::cli) fn width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|raw| {
            let value = normalized_number(&raw)?;
            let digits = value.strip_prefix('+').unwrap_or(&value);
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            Some(digits.parse::<usize>().unwrap_or(usize::MAX))
        })
        .filter(|value| *value > 0)
        .or_else(terminal_width)
        .unwrap_or(80)
        .saturating_sub(2)
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn terminal_width() -> Option<usize> {
    // shutil.get_terminal_size queries sys.__stdout__, whose descriptor is 1.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: ioctl writes one winsize to this live, correctly sized buffer.
    let result = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
    (result == 0 && size.ws_col > 0).then_some(usize::from(size.ws_col))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn terminal_width() -> Option<usize> {
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the process standard handle is queried with a live output buffer.
    if unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) } == 0 {
        return None;
    }
    let width = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
    (width > 0).then_some(width as usize)
}

fn option(raw: &str) -> Result<Option<&'static str>, String> {
    let name = raw.split_once('=').map_or(raw, |(name, _)| name);
    if name.starts_with("-h") && !name.starts_with("--") {
        return Ok(Some("--help"));
    }
    if !name.starts_with("--") {
        return Ok(None);
    }
    if let Some(option) = OPTIONS.iter().find(|option| **option == name) {
        return Ok(Some(*option));
    }
    let matches: Vec<_> = OPTIONS
        .iter()
        .copied()
        .filter(|option| option.starts_with(name))
        .collect();
    match matches.as_slice() {
        [] => Ok(None),
        [option] => Ok(Some(*option)),
        _ => Err(format!(
            "ambiguous option: {raw} could match {}",
            matches.join(", ")
        )),
    }
}

fn optional(raw: &str) -> bool {
    // Recognized options are classified before argparse's space shortcut.
    if !matches!(option(raw), Ok(None)) {
        return true;
    }
    let normalized = decimal_digits(raw);
    // CPython's regex `$` also matches before one final newline; its `\d`
    // follows Python 3.11's Unicode database, rather than Rust's newer one.
    let number = normalized.strip_suffix('\n').unwrap_or(&normalized);
    raw.starts_with('-')
        && raw != "-"
        && !raw.contains(' ')
        && !regex::Regex::new(r"^-(?:[0-9]+|[0-9]*\.[0-9]+)$")
            .unwrap()
            .is_match(number)
}

/// An `int()` value: decimal digits (Unicode decimal digits read as
/// Python reads them), an optional sign, single underscores between digits.
fn integer(raw: &str) -> Option<i128> {
    let normalized = normalized_number(raw)?;
    let (negative, digits) = match normalized.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, normalized.strip_prefix('+').unwrap_or(&normalized)),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // Past i128 every value is out of the port range, its only use.
    let value = digits.parse::<i128>().unwrap_or(i128::MAX);
    Some(if negative { -value } else { value })
}

pub(super) fn parse(arguments: &[OsString]) -> Option<Parsed> {
    let Some(values) = arguments
        .iter()
        .map(|value| value.to_str())
        .collect::<Option<Vec<_>>>()
    else {
        return Some(Parsed::Error(
            "every argument must be valid Unicode text; pass a path without undecodable bytes"
                .into(),
        ));
    };
    // argparse classifies the full argv before executing actions (including help).
    for raw in values.iter().take_while(|raw| **raw != "--") {
        if let Err(message) = option(raw) {
            return Some(Parsed::Error(message));
        }
    }
    let mut args = Args {
        data_dir: None,
        out: None,
        keep_days: None,
        container: None,
        daemon_container: None,
        db: None,
        user: None,
        db_port: None,
        job: None,
    };
    let mut unknown = Vec::new();
    let mut index = 0;
    while index < values.len() {
        let raw = values[index];
        if raw == "--" {
            unknown.extend_from_slice(&values[index..]);
            break;
        }
        let matched = option(raw).unwrap_or(None);
        let Some(matched) = matched else {
            unknown.push(raw);
            index += 1;
            continue;
        };
        let inline = raw.split_once('=').map(|(_, value)| value);
        if matched == "--help" {
            // argparse classifies a short-option cluster before invoking help.
            // An unknown letter ends the cluster, but '=' or another option
            // prefix is an explicit argument to the last recognized '-h'.
            let explicit = if let Some(tail) = raw.strip_prefix("-h") {
                let tail = tail.trim_start_matches('h');
                tail.strip_prefix('=')
                    .or_else(|| tail.starts_with('-').then_some(tail))
            } else {
                inline
            };
            if let Some(value) = explicit {
                return Some(Parsed::Error(format!(
                    "argument -h/--help: ignored explicit argument {}",
                    super::super::mode_repr(value)
                )));
            }
            return Some(Parsed::Help);
        }
        let job = match matched {
            "--schedule" => Some(Job::Schedule),
            "--unschedule" => Some(Job::Unschedule),
            "--due" => Some(Job::Due),
            _ => None,
        };
        if let Some(job) = job {
            if let Some(value) = inline {
                return Some(Parsed::Error(format!(
                    "argument {matched}: ignored explicit argument {}",
                    super::super::mode_repr(value)
                )));
            }
            if let Some(before) = args.job.filter(|before| *before != job) {
                return Some(Parsed::Error(format!(
                    "argument {matched}: not allowed with argument {}",
                    before.option()
                )));
            }
            args.job = Some(job);
            index += 1;
            continue;
        }
        let value = if let Some(value) = inline {
            value
        } else {
            index += 1;
            let Some(value) = values.get(index).filter(|value| !optional(value)) else {
                return Some(Parsed::Error(format!(
                    "argument {matched}: expected one argument"
                )));
            };
            value
        };
        match matched {
            "--data-dir" => args.data_dir = Some(pathlib(Path::new(value))),
            "--out" => args.out = Some(pathlib(Path::new(value))),
            "--container" => args.container = Some(value.to_owned()),
            "--daemon-container" => args.daemon_container = Some(value.to_owned()),
            "--db" => args.db = Some(value.to_owned()),
            "--user" => args.user = Some(value.to_owned()),
            "--db-port" => match integer(value) {
                Some(value) => args.db_port = Some(value),
                None => {
                    return Some(Parsed::Error(format!(
                        "argument --db-port: invalid int value: {}",
                        super::super::mode_repr(value)
                    )));
                }
            },
            "--keep-days" => match float(value) {
                // -0 and +inf pass, NaN does not.
                Some(days) if days >= 0.0 => args.keep_days = Some(days),
                Some(_) => {
                    return Some(Parsed::Error(format!(
                        "argument --keep-days: must be 0 or more: {}",
                        super::super::mode_repr(value)
                    )));
                }
                None => {
                    return Some(Parsed::Error(format!(
                        "argument --keep-days: invalid float value: {}",
                        super::super::mode_repr(value)
                    )));
                }
            },
            _ => unreachable!(),
        }
        index += 1;
    }
    Some(if unknown.is_empty() {
        Parsed::Args(args)
    } else {
        Parsed::Error(format!("unrecognized arguments: {}", unknown.join(" ")))
    })
}

fn decimal_digits(raw: &str) -> String {
    // Python 3.11 float accepts decimal Unicode digits and underscores only
    // between digits; compatibility normalization would also accept fractions
    // and superscripts, which Python rejects. These are its Unicode Nd zeros.
    const ZEROS: &[u32] = &[
        0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66,
        0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90,
        0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0,
        0xff10, 0x104a0, 0x10d30, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0,
        0x11650, 0x116c0, 0x11730, 0x118e0, 0x11950, 0x11c50, 0x11d50, 0x11da0, 0x16a60, 0x16ac0,
        0x16b50, 0x1d7ce, 0x1d7d8, 0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e950, 0x1fbf0,
    ];
    raw.chars()
        .map(|c| {
            ZEROS
                .iter()
                .find_map(|zero| {
                    let digit = (c as u32).checked_sub(*zero)?;
                    (digit < 10).then(|| char::from(b'0' + digit as u8))
                })
                .unwrap_or(c)
        })
        .collect()
}

fn normalized_number(raw: &str) -> Option<String> {
    let normalized = decimal_digits(raw.trim());
    let bytes = normalized.as_bytes();
    if bytes.iter().enumerate().any(|(index, c)| {
        *c == b'_'
            && (index == 0
                || index + 1 == bytes.len()
                || !bytes[index - 1].is_ascii_digit()
                || !bytes[index + 1].is_ascii_digit())
    }) {
        return None;
    }
    Some(normalized.replace('_', ""))
}

fn float(raw: &str) -> Option<f64> {
    let normalized = normalized_number(raw)?;
    let spelling = normalized.strip_prefix(['+', '-']).unwrap_or(&normalized);
    if !["nan", "inf", "infinity"]
        .iter()
        .any(|word| spelling.eq_ignore_ascii_case(word))
        && !regex::Regex::new(r"^(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$")
            .unwrap()
            .is_match(spelling)
    {
        return None;
    }
    normalized.parse().ok()
}
fn wrapped_parts(parts: &[&str], width: usize, indent: usize, first: usize) -> String {
    let mut output = String::new();
    let mut used = first;
    for (i, part) in parts.iter().enumerate() {
        if i > 0 && used + 1 + part.len() > width {
            output.push('\n');
            output.push_str(&" ".repeat(indent));
            used = indent;
        } else if i > 0 {
            output.push(' ');
            used += 1;
        }
        output.push_str(part);
        used += part.len();
    }
    output
}

pub(super) fn usage(width: usize) -> String {
    let prog = "pseudolife-mcp backup";
    let options = [
        "[-h]",
        "[--data-dir DATA_DIR]",
        "[--out OUT]",
        "[--keep-days KEEP_DAYS]",
        "[--container CONTAINER]",
        "[--daemon-container DAEMON_CONTAINER]",
        "[--db DB]",
        "[--user USER]",
        "[--db-port DB_PORT]",
        "[--schedule | --unschedule | --due]",
    ];
    if 7 + prog.len() + 1 + options.join(" ").len() <= width {
        format!("usage: {prog} {}\n", options.join(" "))
    } else if ((7 + prog.len()) as u128) * 4 <= (width as u128) * 3 {
        let mut parts = vec![prog];
        parts.extend(options);
        format!(
            "usage: {}\n",
            wrapped_parts(&parts, width, 7 + prog.len() + 1, 7)
        )
    } else {
        format!(
            "usage: {prog}\n       {}\n",
            wrapped_parts(&options, width, 7, 7)
        )
    }
}

fn help_lines(text: &str, width: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    for word in text.split_whitespace() {
        if matches!(word, "per-user" | "data-dir") || word.starts_with("<data-dir>/backups") {
            let (left, right) = word.split_once('-').unwrap();
            chunks.push(format!("{left}-"));
            chunks.push(right.into());
        } else {
            chunks.push(word.into());
        }
        chunks.push(" ".into());
    }
    chunks.pop();
    let mut lines = Vec::new();
    let mut line = String::new();
    for mut chunk in chunks {
        if chunk == " " && line.is_empty() {
            continue;
        }
        while line.len() + chunk.len() > width {
            let preserve_space = chunk.len() > width && line.len() == width;
            if chunk.len() > width {
                let count = width.saturating_sub(line.len());
                if count > 0 {
                    line.push_str(&chunk[..count]);
                    chunk = chunk[count..].into();
                }
            }
            if !line.is_empty() {
                // textwrap drops the empty long-word fragment in this case,
                // leaving the preceding whitespace chunk on the line.
                lines.push(if preserve_space {
                    line.clone()
                } else {
                    line.trim_end().into()
                });
                line.clear();
            }
            if chunk == " " {
                chunk.clear();
                break;
            }
        }
        line.push_str(&chunk);
    }
    if !line.is_empty() {
        lines.push(line.trim_end().into());
    }
    lines
}

pub(super) fn help(width: usize) -> String {
    if width == 78 {
        return super::HELP.into();
    }
    help_at(width)
}

fn help_at(width: usize) -> String {
    let descriptions = [
        ("-h, --help", "show this help message and exit"),
        (
            "--data-dir DATA_DIR",
            "bank data dir (default: PSEUDOLIFE_MCP_DATA_DIR, the lite tier's per-user dir, or ./data)",
        ),
        ("--out OUT", "destination dir (default: <data-dir>/backups)"),
        (
            "--keep-days KEEP_DAYS",
            "rotate this tool's own backups older than N days (default 7; on Docker, without this option, also one for each of the 4 weeks and 6 months before); 0 keeps only this run's files (Docker: the newest three pairs)",
        ),
        ("--container CONTAINER", "Docker PostgreSQL container"),
        (
            "--daemon-container DAEMON_CONTAINER",
            "Docker daemon container",
        ),
        (
            "--db DB",
            "Docker database name (default: daemon configuration)",
        ),
        (
            "--user USER",
            "Docker database role (default: daemon configuration)",
        ),
        (
            "--db-port DB_PORT",
            "PostgreSQL port inside the Docker container (default: daemon configuration)",
        ),
        (
            "--schedule",
            "back up this computer's bank every day from now on",
        ),
        ("--unschedule", "stop the daily backup; the backups stay"),
        (
            "--due",
            "back up only when the last good backup is a day old (what the daily job runs)",
        ),
    ];
    let position = 24.min(width.saturating_sub(20).max(4));
    let action_width = position.saturating_sub(4);
    let help_width = width.saturating_sub(position).max(11);
    let description = help_lines(
        "Back up the memory bank (pg_dump + state archive).",
        width.max(11),
    )
    .join("\n");
    let mut output = format!("{}\n{description}\n\noptions:\n", usage(width));
    for (action, description) in descriptions {
        if description.is_empty() {
            output.push_str(&format!("  {action}\n"));
            continue;
        }
        let lines = help_lines(description, help_width);
        if action.len() <= action_width {
            output.push_str(&format!("  {action:action_width$}  {}\n", lines[0]));
        } else {
            output.push_str(&format!(
                "  {action}\n{}{}\n",
                " ".repeat(position),
                lines[0]
            ));
        }
        for line in &lines[1..] {
            output.push_str(&format!("{}{line}\n", " ".repeat(position)));
        }
    }
    output
}

/// pathlib's spelling of a path, as Python's diagnostics print it:
/// components rejoined with the native separator, `.` components dropped
/// (an empty result is `.`), and on POSIX exactly two leading slashes kept.
pub(super) fn join(base: &Path, name: &str) -> PathBuf {
    #[cfg(windows)]
    if matches!(base.components().next(), Some(Component::Prefix(prefix)) if prefix.kind().is_verbatim())
    {
        use std::os::windows::ffi::OsStrExt;
        let mut raw = base.as_os_str().to_os_string();
        if !matches!(base.as_os_str().encode_wide().last(), Some(47 | 92)) {
            raw.push("\\");
        }
        raw.push(name);
        return pathlib(&PathBuf::from(raw));
    }
    pathlib(&base.join(name))
}

pub(in crate::cli) fn pathlib(path: &Path) -> PathBuf {
    #[cfg(windows)]
    let normalized = {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        // Prefix components retain their original spelling, so normalize the
        // UNC or extended prefix as well as the ordinary path components.
        PathBuf::from(OsString::from_wide(
            &path
                .as_os_str()
                .encode_wide()
                .map(|unit| {
                    if unit == u16::from(b'/') {
                        u16::from(b'\\')
                    } else {
                        unit
                    }
                })
                .collect::<Vec<_>>(),
        ))
    };
    #[cfg(windows)]
    let path = normalized.as_path();
    #[cfg(unix)]
    let mut spelled: PathBuf = path
        .components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect();
    #[cfg(windows)]
    let mut spelled = {
        // PathBuf::push normalizes parents under verbatim prefixes, whereas
        // pathlib preserves them. Rebuild the spelling as an OsString.
        let mut raw = OsString::new();
        let mut separator = false;
        for component in path.components() {
            match component {
                Component::CurDir => continue,
                Component::Prefix(_) | Component::RootDir => {
                    raw.push(component.as_os_str());
                    separator = false;
                }
                Component::Normal(_) | Component::ParentDir => {
                    if separator {
                        raw.push("\\");
                    }
                    raw.push(component.as_os_str());
                    separator = true;
                }
            }
        }
        PathBuf::from(raw)
    };
    if spelled.as_os_str().is_empty() {
        spelled = PathBuf::from(".");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let raw = path.as_os_str().as_bytes();
        if raw.starts_with(b"//") && !raw.starts_with(b"///") {
            let mut doubled = OsString::from("/");
            doubled.push(spelled.as_os_str());
            spelled = PathBuf::from(doubled);
        }
    }
    spelled
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn joins_match_pathlib_without_collapsing_verbatim_parents() {
        for (base, expected) in [
            (".", "state.tar.gz"),
            ("C:", "C:state.tar.gz"),
            (r"C:\bank", r"C:\bank\state.tar.gz"),
            (r"\\?\C:\bank\sub\..", r"\\?\C:\bank\sub\..\state.tar.gz"),
        ] {
            assert_eq!(join(Path::new(base), "state.tar.gz").as_os_str(), expected);
        }
    }

    #[test]
    fn pathlib_normalizes_prefix_separators() {
        for (input, expected) in [
            ("//server/share/missing", r"\\server\share\missing"),
            ("//?/C:/bank/./missing", r"\\?\C:\bank\missing"),
            (r"\\?\C:\bank\sub\..\missing", r"\\?\C:\bank\sub\..\missing"),
            ("C:/bank/./missing", r"C:\bank\missing"),
            ("/bank/./missing", r"\bank\missing"),
            ("", "."),
        ] {
            assert_eq!(pathlib(Path::new(input)).as_os_str(), expected);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_stored_help_is_the_rendered_one() {
        assert_eq!(super::help_at(78), super::super::HELP);
    }
}
