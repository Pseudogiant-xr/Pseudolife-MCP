//! The model providers' settings in the stack's env file, beside the same
//! variables in the shell that runs Compose.
//!
//! Compose lets an exported variable win over its env file. For a provider's
//! key and address the file's line counts instead, so the daemon gets what the
//! user set there. An address and a key that are exported together stay
//! together: Compose gets both or neither, and the key's line in the file
//! decides. The model goes with its address when the file names one too.
use super::{Update, seams::Environment};
use std::path::PathBuf;

/// The variables of one provider that the shipped Compose files pass to the
/// daemon. The judges' addresses are not among them.
struct Provider {
    /// The address and the model asked there.
    address: Option<(&'static str, &'static str)>,
    key: &'static str,
}

const PROVIDERS: [Provider; 5] = [
    Provider {
        address: Some(("PSEUDOLIFE_DREAM_BASE_URL", "PSEUDOLIFE_DREAM_MODEL")),
        key: "PSEUDOLIFE_DREAM_API_KEY",
    },
    Provider {
        address: Some((
            "PSEUDOLIFE_DREAM_FALLBACK_BASE_URL",
            "PSEUDOLIFE_DREAM_FALLBACK_MODEL",
        )),
        key: "PSEUDOLIFE_DREAM_FALLBACK_API_KEY",
    },
    Provider {
        address: None,
        key: "PSEUDOLIFE_JUDGE_API_KEY",
    },
    Provider {
        address: None,
        key: "PSEUDOLIFE_JUDGE_SECOND_API_KEY",
    },
    Provider {
        address: None,
        key: "PSEUDOLIFE_JUDGE_THIRD_API_KEY",
    },
];

/// The variables Compose must not get from this process's environment,
/// because `files` (the env files Compose reads) decide them. Names only; a
/// key that is not exported may be among them.
pub(crate) fn left_to_file(files: &[PathBuf]) -> Vec<&'static str> {
    decided(&texts(files), &exported)
}

/// Takes the variables of [`left_to_file`] out of `env`.
pub(crate) fn leave_to_file(files: &[PathBuf], env: &mut Environment) {
    let names = left_to_file(files);
    env.retain(|key, _| !names.iter().any(|name| same(key, name)));
}

/// Tells the user, once in a run, of an exported address that is left out with
/// its key although no env file names an address.
pub(crate) fn note_unused(update: &mut Update, files: &[PathBuf]) {
    for line in unused(&texts(files), &exported) {
        if !update.report.steps.contains(&line) {
            update.step(line);
        }
    }
}

/// The lines to run before a printed `docker compose` command that creates
/// the daemon's container, so that it gets the same settings from any shell.
/// They depend on `files` alone, because they may be pasted into another one.
pub(crate) fn unset_lines(files: &[PathBuf]) -> Vec<String> {
    unset(&texts(files), cfg!(windows))
}

/// Whether this process has `name` (Windows ignores its case). An empty one
/// counts, because Compose lets it win over the file as well.
fn exported(name: &str) -> bool {
    std::env::var_os(name).is_some()
}

fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Compose reads bytes: a comment in another encoding, or a byte order mark
/// before the first line, does not hide the lines.
fn texts(files: &[PathBuf]) -> Vec<String> {
    files
        .iter()
        .filter_map(|path| std::fs::read(path).ok())
        .map(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned()
        })
        .collect()
}

fn decided(texts: &[String], exported: &dyn Fn(&str) -> bool) -> Vec<&'static str> {
    let mut names = Vec::new();
    for Provider { address, key } in PROVIDERS {
        let key_line = has_line(texts, key);
        if key_line {
            names.push(key);
        }
        if let Some((address, model)) = address
            && exported(address)
            && (if exported(key) {
                key_line
            } else {
                has_line(texts, address)
            })
        {
            names.push(address);
            if has_line(texts, model) {
                names.push(model);
            }
        }
    }
    names
}

fn unused(texts: &[String], exported: &dyn Fn(&str) -> bool) -> Vec<String> {
    let names = decided(texts, exported);
    PROVIDERS
        .iter()
        .filter_map(|provider| Some((provider.address?.0, provider.key)))
        .filter(|(address, _)| names.contains(address) && !has_line(texts, address))
        .map(|(address, key)| {
            let instead = if address == "PSEUDOLIFE_DREAM_BASE_URL" {
                "the address in the Compose files (the bundled extractor, if you did not change them), or else the one in the daemon's settings,"
            } else {
                "the fallback address in the Compose files or the daemon's settings, if there is one,"
            };
            format!(
                "the env file sets {key}, so {address} from this shell is not used either; without a line for it in the env file, {instead} counts. If that key belongs to another address, put the key's own address in the env file as {address}"
            )
        })
        .collect()
}

fn unset(texts: &[String], windows: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut keys = Vec::new();
    for Provider { address, key } in PROVIDERS {
        let key_line = has_line(texts, key);
        let Some((address, model)) = address else {
            keys.extend(key_line.then_some(key));
            continue;
        };
        // Which key, exported or not, lets the address go. The text can be
        // pasted into another shell than the update's (an unattended update's
        // notice), so that shell answers, before the keys themselves go.
        let beside = match (key_line, has_line(texts, address)) {
            (false, false) => continue,
            (true, true) => None,
            (with_key, _) => Some(with_key),
        };
        let mut names = vec![address];
        if has_line(texts, model) {
            names.push(model);
        }
        if windows {
            let names = removal(&names, windows);
            lines.push(match beside {
                None => format!("if (Test-Path Env:{address}) {{ {names} }}"),
                Some(with_key) => format!(
                    "if ((Test-Path Env:{address}) -and {}(Test-Path Env:{key})) {{ {names} }}",
                    if with_key { "" } else { "-not " }
                ),
            });
            keys.extend(key_line.then_some(key));
        } else {
            // `sh -c` sees what is exported, as Compose does; a variable that
            // is only set in the shell does not count. It asks whether the
            // address stays, so if it cannot run, address and key both go.
            let mut stays = format!("[ -z \"${{{address}+x}}\" ]");
            if let Some(with_key) = beside {
                let gone = if with_key { "-z" } else { "-n" };
                stays += &format!(" || [ {gone} \"${{{key}+x}}\" ]");
            }
            names.push(key);
            let mut line = format!("sh -c '{stays}' || {}", removal(&names, windows));
            if key_line {
                line += &format!("; {}", removal(&[key], windows));
            }
            lines.push(line);
        }
    }
    if !keys.is_empty() {
        lines.push(removal(&keys, windows));
    }
    lines
}

fn removal(names: &[&str], windows: bool) -> String {
    if windows {
        format!(
            "Remove-Item Env:{} -ErrorAction SilentlyContinue",
            names.join(",Env:")
        )
    } else {
        format!("unset {}", names.join(" "))
    }
}

fn has_line(texts: &[String], name: &str) -> bool {
    texts.iter().any(|text| sets(text, name))
}

/// Whether `text` has a line that gives `name` a value of its own, an empty
/// one included, as Compose reads env files (tried with Compose 5.7.1). The
/// bare name, or a value that refers to the variable itself, passes on what
/// the shell exports, so neither counts.
fn sets(text: &str, name: &str) -> bool {
    // The quote of a value that goes on over the next lines.
    let mut open = None;
    for line in text.split('\n') {
        if let Some(quote) = open {
            if closing(line, quote).is_some() {
                open = None;
            }
            continue;
        }
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let line = match line.strip_prefix("export") {
            Some(rest) if rest.starts_with(char::is_whitespace) => rest.trim_start(),
            _ => line,
        };
        let Some((key, value)) = line.split_once(['=', ':']) else {
            continue;
        };
        let value = value.trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '\'' | '"'));
        let value = match quote {
            Some(quote) => {
                let inner = &value[1..];
                match closing(inner, quote) {
                    Some(end) => &inner[..end],
                    None => {
                        open = Some(quote);
                        inner
                    }
                }
            }
            None => value.split(" #").next().unwrap_or(value),
        };
        if same(key.trim_end(), name) && (quote == Some('\'') || !refers(value, name)) {
            return true;
        }
    }
    false
}

/// Where the value ends: the first `quote` with no backslash before it.
fn closing(text: &str, quote: char) -> Option<usize> {
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        if c == quote && !escaped {
            return Some(at);
        }
        escaped = c == '\\' && !escaped;
    }
    None
}

/// `$NAME` or `${NAME...}` in `value`.
fn refers(value: &str, name: &str) -> bool {
    value.match_indices('$').any(|(at, _)| {
        let rest = &value[at + 1..];
        rest.strip_prefix('{')
            .unwrap_or(rest)
            .strip_prefix(name)
            .is_some_and(|after| {
                !after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            })
    })
}

#[cfg(test)]
#[path = "provider_env_tests.rs"]
mod tests;
