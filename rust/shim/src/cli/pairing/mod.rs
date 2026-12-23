//! Native invite and pair operators, including Docker transport, stopped-daemon
//! SQL, HTTPS pairing and owner-only local tokens. The lite bank remains outside
//! this operator transport slice.
mod invite;
mod invite_db;
mod net;
mod pair;
pub(in crate::cli) mod prompt;
use super::pyjson;
mod sqlstate;
mod token_file;
// Also console's (`normalize_origin`).
pub(super) mod url;

/// Shared pairing operations used by the native connect workflow.
#[allow(dead_code)] // The connect consumer lands independently of this transport seam.
pub(in crate::cli) async fn redeem_for_connect(
    url: &str,
    code: &str,
    token_file: Option<&str>,
    selection: &str,
) -> Result<serde_json::Value, ()> {
    pair::redeem_for_connect(url, code, token_file, selection).await
}

#[allow(dead_code)]
pub(in crate::cli) fn normalize_for_connect(text: &str) -> Option<String> {
    pair::normalize_for_connect(text)
}

use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;

/// A diagnostic assembled from trusted text, never from a code, DSN or URL.
#[derive(Debug, Clone, Copy)]
pub(super) struct Refusal {
    message: &'static str,
    exit: u8,
}

impl Refusal {
    const fn new(message: &'static str) -> Self {
        Self { message, exit: 4 }
    }
    const fn usage(message: &'static str) -> Self {
        Self { message, exit: 2 }
    }
}

/// Both pairing commands always answer natively, including setup failures.
pub(super) fn run(mode: &str) -> Option<ExitCode> {
    if !matches!(mode, "invite" | "pair") {
        return None;
    }
    let arguments: Vec<OsString> = std::env::args_os().skip(2).collect();
    let json = arguments.iter().any(|arg| arg == "--json");
    let emit = |error: Refusal| match mode {
        "invite" => invite::refusal(error, json),
        _ => pair::refusal(error, json),
    };
    if arguments
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--help" || arg == "-h")
    {
        let text = match mode {
            "invite" => include_str!("invite_help.txt"),
            "pair" => include_str!("pair_help.txt"),
            _ => return None,
        };
        print(text.replace("\r\n", "\n").trim_end_matches('\n'));
        return Some(ExitCode::SUCCESS);
    }
    let Some(arguments) = arguments
        .into_iter()
        .map(|argument| argument.into_string().ok())
        .collect::<Option<Vec<String>>>()
    else {
        return Some(ExitCode::from(emit(Refusal::usage(
            "an argument is not valid Unicode; supply UTF-8 arguments (use --read-code for a pairing code)",
        ))));
    };
    let worker_mode = mode.to_owned();
    // A daemon answer may nest up to CPython's recursion limit (~1000
    // levels); cloning, comparing and dropping such a value recurses that
    // deep, past a debug build's 1 MiB main-thread stack.
    let worker = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| Refusal::new("the pairing I/O runtime could not start; free operating-system resources and retry"))?;
            runtime.block_on(async {
                match worker_mode.as_str() {
                    "invite" => invite::run(&arguments).await,
                    _ => pair::run(&arguments).await,
                }
            })
        });
    let result = match worker {
        Ok(worker) => worker.join().unwrap_or(Err(Refusal::new("the pairing worker stopped unexpectedly; inspect invite --list and any local token file before retrying"))),
        Err(_) => Err(Refusal::new("the pairing worker could not start; free operating-system resources and retry")),
    };
    Some(ExitCode::from(result.unwrap_or_else(emit)))
}

/// `print(text)`: stdout as Python's text stream writes it. A stdout that
/// refuses the bytes is not answered differently (the work is done).
fn print(text: &str) {
    let mut line = text.to_owned();
    line.push('\n');
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&super::text_bytes(&line));
    let _ = stdout.flush();
}

/// `print(text, file=sys.stderr)`.
fn eprint(text: &str) {
    crate::stderrln!("{text}");
}

/// Python's `str.isprintable()` for one character (Unicode 14, as the
/// dispatcher's pinned repr table).
pub(super) fn printable(c: char) -> bool {
    !(crate::board::claims::forbidden(c)
        || matches!(
            c,
            '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
        ))
}

/// `principals.valid_principal_name`: `[a-z0-9][a-z0-9._-]{0,63}`.
fn valid_principal_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9')
        && bytes
            .iter()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// `principals.RESERVED_PRINCIPALS`.
const RESERVED: [&str; 3] = ["default", "daemon", "maintainer"];

/// `principals.secret_sha256`.
fn sha256_hex(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `count` bytes from the operating system's CSPRNG (the TLS stack's own
/// source), as `secrets` draws from `os.urandom`.
fn random_bytes(count: usize) -> Result<Vec<u8>, Refusal> {
    let mut buffer = vec![0; count];
    rustls::crypto::aws_lc_rs::default_provider()
        .secure_random
        .fill(&mut buffer)
        .map_err(|_| Refusal::new("the operating-system random source could not generate a pairing secret; restore the system random source before retrying"))?;
    Ok(buffer)
}

/// Whether stdin is a terminal (`sys.stdin.isatty()`).
fn stdin_is_terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn principal_names_follow_the_pattern() {
        for good in ["a", "laptop", "0", "a.b_c-d", &"a".repeat(64)] {
            assert!(valid_principal_name(good), "{good}");
        }
        for bad in [
            "",
            "Laptop",
            "_x",
            ".x",
            "-x",
            "a/b",
            "box x",
            "é",
            &"a".repeat(65),
        ] {
            assert!(!valid_principal_name(bad), "{bad}");
        }
    }

    #[test]
    fn printable_matches_python() {
        for c in ['a', ' ', 'é', '\u{1f600}'] {
            assert!(printable(c), "{c:?}");
        }
        for c in [
            '\n', '\t', '\u{7f}', '\u{a0}', '\u{2028}', '\u{200b}', '\u{ffff}',
        ] {
            assert!(!printable(c), "{c:?}");
        }
    }

    #[test]
    fn digests_are_lowercase_hex() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(random_bytes(32).unwrap().len(), 32);
    }
}
