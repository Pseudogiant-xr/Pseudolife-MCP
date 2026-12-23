use super::{Result, UpdateError};
use std::{ffi::OsString, path::PathBuf};

/// Shadow mode ran a read-only Rust daemon beside the retired Python one
/// (retired by the maintainer, 2 December 2026); every spelling of the flag
/// gets this refusal, which points to the cleanup of a companion left behind
/// and says a writer update is a different command.
pub(crate) const SHADOW_RETIRED: &str = "--shadow was retired with the Python daemon: shadow mode ran a read-only Rust daemon beside a Python one, no host runs the Python daemon any more, and nothing replaces it. Nothing was changed. To remove a shadow companion an earlier version left behind, follow docs/dev/run-rust-beside-python.md; to update the daemon itself, run pseudolife-mcp update with neither --shadow nor --engine";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Default,
    Explicit,
    Saved,
}

#[derive(Clone, Debug)]
pub(crate) struct Options {
    pub rollback_return: Option<String>,
    pub return_to_release: bool,
    pub engine: Option<String>,
    pub checkout: Option<PathBuf>,
    pub tag: Option<String>,
    pub rollback_suffix: String,
    pub no_backup: bool,
    pub keep_rollbacks: usize,
    pub keep_cache_hours: u64,
    pub no_cache_prune: bool,
    pub force_rollback_tag: bool,
    pub allow_dirty: bool,
    pub allow_auth_change: bool,
    pub health_retries: usize,
    pub health_delay_ms: u64,
    pub all_clients: bool,
    pub no_test_login: bool,
    pub clients_only: bool,
    pub daemon_only: bool,
    pub reinstall: bool,
    pub allow_downgrade: bool,
    pub env_file: Option<PathBuf>,
    pub check: bool,
    pub result_file: Option<PathBuf>,
    pub unattended: bool,
    pub schedule: Option<String>,
    pub allow_no_bearer: bool,
    pub unschedule: bool,
    pub as_json: bool,
    pub daemon_url: String,
    pub origin: Origin,
    /// `--codex-hook-trust yes|no`: the answer recorded for this and later
    /// release updates, which approve PseudoLife's Codex hooks again for
    /// each release they install only after a yes
    /// (`setup::codex_hook_consent`).
    pub codex_hook_trust: Option<crate::setup::codex_hook_consent::Consent>,
    /// Set from the hand-off environment, never from the command line: the
    /// updater that handed this run its client steps (`clients::handoff`).
    pub handoff: super::clients::handoff::Inherited,
    /// The arguments as given, which a full hand-off passes to the target
    /// release's updater (`full_handoff`); never re-serialized from the
    /// parsed fields, which `execute` adjusts.
    pub argv: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        let daemon_url = std::env::var_os("PSEUDOLIFE_MCP_DAEMON_URL");
        Self {
            rollback_return: None,
            return_to_release: false,
            engine: None,
            checkout: None,
            tag: None,
            rollback_suffix: String::new(),
            no_backup: false,
            keep_rollbacks: 2,
            keep_cache_hours: 168,
            no_cache_prune: false,
            force_rollback_tag: false,
            allow_dirty: false,
            allow_auth_change: false,
            health_retries: 30,
            health_delay_ms: 1500,
            all_clients: false,
            no_test_login: false,
            clients_only: false,
            daemon_only: false,
            reinstall: false,
            allow_downgrade: false,
            env_file: None,
            check: false,
            result_file: None,
            unattended: false,
            schedule: None,
            allow_no_bearer: false,
            unschedule: false,
            as_json: false,
            origin: if daemon_url.is_some() {
                Origin::Explicit
            } else {
                Origin::Default
            },
            daemon_url: daemon_url
                .and_then(|s| s.into_string().ok())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| crate::daemon_url::DEFAULT_URL.into()),
            codex_hook_trust: None,
            handoff: Default::default(),
            argv: Vec::new(),
        }
    }
}

/// The options whose value may be the next argument (`--tag 1.2.3`), as
/// [`Options::parse`] reads them; the full hand-off rewrites the arguments
/// with the same boundaries.
pub(super) const VALUE_OPTIONS: &[&str] = &[
    "--engine",
    "--checkout",
    "--tag",
    "--rollback-return",
    "--rollback-tag",
    "--env-file",
    "--result-file",
    "--schedule",
    "--daemon-url",
    "--codex-hook-trust",
    "--keep-rollbacks",
    "--keep-cache-hours",
    "--health-retries",
    "--health-delay-ms",
];

impl Options {
    pub fn parse(arguments: Vec<OsString>) -> Result<Self> {
        let mut o = Self::default();
        let mut args = arguments.into_iter();
        while let Some(arg) = args.next() {
            let arg = arg
                .into_string()
                .map_err(|_| UpdateError::usage("arguments must be UTF-8"))?;
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(a, b)| (a, Some(b)));
            let mut value = || -> Result<String> {
                inline
                    .map(str::to_owned)
                    .or_else(|| args.next().and_then(|v| v.into_string().ok()))
                    .ok_or_else(|| UpdateError::usage(format!("{flag} needs a value")))
            };
            match flag {
                // Ahead of the inline check, so --shadow=<x> is told the same.
                "--shadow" => return Err(UpdateError::usage(SHADOW_RETIRED)),
                "--engine" => o.engine = Some(value()?),
                "--checkout" => o.checkout = Some(value()?.into()),
                "--tag" => o.tag = Some(value()?),
                "--rollback-return" => o.rollback_return = Some(value()?),
                "--rollback-tag" => o.rollback_suffix = value()?,
                "--env-file" => o.env_file = Some(value()?.into()),
                "--result-file" => o.result_file = Some(value()?.into()),
                "--schedule" => o.schedule = Some(value()?),
                "--daemon-url" => {
                    o.daemon_url = value()?;
                    o.origin = Origin::Explicit;
                }
                "--codex-hook-trust" if o.codex_hook_trust.is_none() => {
                    use crate::setup::codex_hook_consent::Consent;
                    o.codex_hook_trust = Some(match value()?.as_str() {
                        "yes" => Consent::Yes,
                        "no" => Consent::No,
                        other => {
                            return Err(UpdateError::usage(format!(
                                "--codex-hook-trust must be yes or no, not {other:?}"
                            )));
                        }
                    });
                }
                "--codex-hook-trust" => {
                    return Err(UpdateError::usage("--codex-hook-trust was given twice"));
                }
                "--keep-rollbacks" => o.keep_rollbacks = number(flag, &value()?)?,
                "--keep-cache-hours" => o.keep_cache_hours = number(flag, &value()?)?,
                "--health-retries" => o.health_retries = number(flag, &value()?)?,
                "--health-delay-ms" => o.health_delay_ms = number(flag, &value()?)?,
                _ if inline.is_some() => {
                    return Err(UpdateError::usage(format!("unrecognized argument: {arg}")));
                }
                "--return-to-release" => o.return_to_release = true,
                "--no-backup" => o.no_backup = true,
                "--no-cache-prune" => o.no_cache_prune = true,
                "--force-rollback-tag" => o.force_rollback_tag = true,
                "--allow-dirty" => o.allow_dirty = true,
                "--allow-auth-change" => o.allow_auth_change = true,
                "--all" => o.all_clients = true,
                "--no-test-login" => o.no_test_login = true,
                "--clients-only" => o.clients_only = true,
                "--daemon-only" => o.daemon_only = true,
                "--reinstall" => o.reinstall = true,
                "--allow-downgrade" => o.allow_downgrade = true,
                "--check" => o.check = true,
                "--unattended" => o.unattended = true,
                "--allow-no-bearer" => o.allow_no_bearer = true,
                "--unschedule" => o.unschedule = true,
                "--json" => o.as_json = true,
                _ => return Err(UpdateError::usage(format!("unrecognized argument: {arg}"))),
            }
        }
        o.validate()?;
        Ok(o)
    }

    pub fn validate(&self) -> Result<()> {
        if (self.return_to_release || self.rollback_return.is_some())
            && (match self.rollback_return.as_deref() {
                Some(id) => {
                    self.return_to_release
                        || self.tag.is_some()
                        || id.len() != 32
                        || !id.bytes().all(|b| b.is_ascii_hexdigit())
                }
                None => self.tag.as_deref().is_none_or(|v| !super::plain_release(v)),
            } || self.checkout.is_some()
                || self.engine.is_some()
                || self.clients_only
                || self.all_clients
                || self.unattended
                || self.schedule.is_some()
                || self.unschedule
                || self.no_backup
                || self.check
                || self.allow_auth_change
                || self.allow_no_bearer
                || self.force_rollback_tag
                || self.codex_hook_trust.is_some())
        {
            return Err(UpdateError::usage(
                "use pseudolife-mcp update --return-to-release --tag <version> for an attended daemon-only switch with a backup and unchanged authentication",
            ));
        }
        let checkout_handover = self.checkout.as_ref().is_some_and(|repo| {
            self.env_file.as_ref().is_some_and(|file| {
                std::fs::canonicalize(file)
                    .ok()
                    .zip(std::fs::canonicalize(repo.join("ops/.env")).ok())
                    .is_some_and(|(a, b)| a == b)
            }) && self.tag.is_none()
                && !self.reinstall
                && !self.allow_downgrade
                && !self.no_backup
        });
        let release_handover = self.checkout.is_none() && self.tag.is_some() && self.reinstall;
        if self.allow_auth_change
            && (!(checkout_handover || release_handover)
                || self.engine.is_some()
                || self.clients_only
                || self.all_clients
                || self.unattended
                || self.schedule.is_some()
                || self.unschedule
                || self.check
                || !self.daemon_only
                || !self.env_file.as_ref().is_some_and(|path| {
                    super::seams::env_file_sets_credentials(std::slice::from_ref(path))
                }))
        {
            return Err(UpdateError::usage(
                "--allow-auth-change requires an attended release recreation with --env-file <bearer file>, --tag, --reinstall and --daemon-only, or --checkout <repo> --daemon-only --env-file <repo>/ops/.env with bearer declarations. Nothing was changed",
            ));
        }
        if self.engine.is_some() && self.no_backup {
            return Err(UpdateError::usage(
                "engine changes require a backup; remove --no-backup and retry; nothing was changed",
            ));
        }
        if self.clients_only && self.daemon_only {
            return Err(UpdateError::usage(
                "--clients-only and --daemon-only exclude each other",
            ));
        }
        if self
            .engine
            .as_deref()
            .is_some_and(|s| !matches!(s, "rust" | "python"))
        {
            return Err(UpdateError::usage("--engine must be python or rust"));
        }
        // The Python daemon is retired (maintainer, 27 November 2026): a
        // release update keeps or moves a host to Rust. A checkout deploy, a
        // contributor tool, builds Python only from a checkout older than the
        // image's retirement (30 November 2026), which still has its build.
        if self.engine.as_deref() == Some("python") && self.checkout.is_none() {
            return Err(UpdateError::usage(
                "--engine python is retired for release updates: the Python daemon gets no more fixes, so pseudolife-mcp update keeps or moves this host to the Rust daemon. Drop --engine python. Nothing was changed",
            ));
        }
        if self.engine.is_some() && self.unattended {
            return Err(UpdateError::usage(
                "--engine cannot be combined with --unattended. Run pseudolife-mcp update --engine <engine> yourself to choose an engine",
            ));
        }
        if self.engine.is_some()
            && (self.clients_only || self.all_clients || self.unattended || self.schedule.is_some())
        {
            return Err(UpdateError::usage(
                "engine selection updates only the Docker daemon; remove client/schedule options and retry",
            ));
        }
        if self.codex_hook_trust.is_some() && self.check {
            return Err(UpdateError::usage(
                "--codex-hook-trust records your answer, which --check never writes; drop --check to record it. Nothing was changed",
            ));
        }
        if self.checkout.is_some() {
            for (flag, set) in [
                ("--clients-only", self.clients_only),
                ("--codex-hook-trust", self.codex_hook_trust.is_some()),
                ("--tag", self.tag.is_some()),
                ("--reinstall", self.reinstall),
                ("--allow-downgrade", self.allow_downgrade),
                (
                    "--env-file",
                    self.env_file.is_some() && !self.allow_auth_change,
                ),
            ] {
                if set {
                    return Err(UpdateError::usage(format!(
                        "{flag} is a release-mode option; a checkout deploy builds what the tree holds (for the clients alone: pseudolife-mcp update --clients-only)"
                    )));
                }
            }
        } else if self.no_test_login {
            return Err(UpdateError::usage(
                "--no-test-login is a checkout-mode option: a release update never creates the test suite's login",
            ));
        }
        if self.unattended {
            for (flag, set) in [
                ("--no-backup", self.no_backup),
                ("--clients-only", self.clients_only),
                ("--daemon-only", self.daemon_only),
                ("--force-rollback-tag", self.force_rollback_tag),
                ("--allow-downgrade", self.allow_downgrade),
                ("--checkout", self.checkout.is_some()),
                ("--reinstall", self.reinstall),
                ("--check", self.check),
            ] {
                if set {
                    return Err(UpdateError::usage(format!(
                        "{flag} cannot be combined with --unattended: the unattended run always backs up, tags a rollback and moves the daemon and the clients together"
                    )));
                }
            }
        }
        if self
            .tag
            .as_deref()
            .is_some_and(|v| !super::plain_release(v))
        {
            return Err(UpdateError::usage(
                "--tag must be a plain release number (N.N.N); nothing was changed",
            ));
        }
        if !self.rollback_suffix.is_empty() && !super::safe_tag(&self.rollback_suffix) {
            return Err(UpdateError::usage(
                "--rollback-tag must contain only letters, digits, dots, underscores or hyphens; nothing was deployed",
            ));
        }
        Ok(())
    }
}
fn number<T: std::str::FromStr>(flag: &str, value: &str) -> Result<T> {
    value
        .parse()
        .map_err(|_| UpdateError::usage(format!("{flag} needs a nonnegative integer")))
}

#[cfg(test)]
mod auth_transfer_tests {
    use super::*;

    #[test]
    fn auth_transfer_requires_a_declared_source_and_an_explicit_attended_recreation() {
        let source = std::env::temp_dir().join(format!(
            "pseudolife-auth-transfer-{}.env",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&source, "PSEUDOLIFE_MCP_TOKEN=fixture\n").unwrap();
        let valid = Options::parse(vec![
            "--allow-auth-change".into(),
            "--env-file".into(),
            source.clone().into_os_string(),
            "--tag".into(),
            "0.21.0".into(),
            "--reinstall".into(),
            "--daemon-only".into(),
        ])
        .unwrap();
        for case in 0..11 {
            let mut invalid = valid.clone();
            match case {
                0 => invalid.env_file = None,
                1 => invalid.tag = None,
                2 => invalid.reinstall = false,
                3 => invalid.daemon_only = false,
                4 => invalid.unattended = true,
                5 => invalid.clients_only = true,
                6 => invalid.check = true,
                7 => invalid.schedule = Some("07:05".into()),
                8 => invalid.checkout = Some(std::env::temp_dir()),
                9 => invalid.engine = Some("python".into()),
                _ => invalid.unschedule = true,
            }
            assert!(
                invalid
                    .validate()
                    .unwrap_err()
                    .message
                    .contains("--allow-auth-change requires")
            );
        }
        std::fs::write(&source, "# no bearer settings\n").unwrap();
        assert!(valid.validate().is_err());
        std::fs::remove_file(source).unwrap();
    }
}

#[cfg(test)]
mod checkout_handover_tests {
    use super::*;

    #[test]
    fn checkout_handover_requires_exact_env_file_and_daemon_only_authority() {
        let root = std::env::temp_dir().join(format!(
            "pseudolife-checkout-handover-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(root.join("ops")).unwrap();
        let env = root.join("ops/.env");
        std::fs::write(&env, "PSEUDOLIFE_MCP_TOKEN=\nPSEUDOLIFE_MCP_TOKENS=\n").unwrap();
        let valid = Options {
            checkout: Some(root.clone()),
            env_file: Some(env),
            allow_auth_change: true,
            daemon_only: true,
            ..Options::default()
        };
        assert!(valid.validate().is_ok());
        let other = root.join("other.env");
        std::fs::write(&other, "PSEUDOLIFE_MCP_TOKEN=fixture\n").unwrap();
        for case in 0..11 {
            let mut invalid = valid.clone();
            match case {
                0 => invalid.env_file = Some(other.clone()),
                1 => invalid.daemon_only = false,
                2 => invalid.no_backup = true,
                3 => invalid.engine = Some("python".into()),
                4 => invalid.all_clients = true,
                5 => invalid.unattended = true,
                6 => invalid.schedule = Some("07:05".into()),
                7 => invalid.check = true,
                8 => invalid.tag = Some("0.21.0".into()),
                9 => invalid.reinstall = true,
                _ => invalid.allow_downgrade = true,
            }
            assert!(
                invalid
                    .validate()
                    .unwrap_err()
                    .message
                    .contains("--allow-auth-change requires")
            );
        }
        std::fs::write(valid.env_file.as_ref().unwrap(), "# undeclared\n").unwrap();
        assert!(valid.validate().is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod retired_route_tests {
    use super::*;
    use crate::cli::update::names_retired_python_step;

    fn parse(args: &[&str]) -> Result<Options> {
        Options::parse(args.iter().map(OsString::from).collect())
    }

    #[test]
    fn shadow_is_refused_as_retired_in_every_form() {
        // The start, the removal, the bare flag and its inline spelling all
        // get one refusal, ahead of every other validation (the removal's
        // `--engine python` would otherwise be refused as a retired engine).
        for args in [
            &["--engine", "rust", "--shadow", "--checkout", "repo"][..],
            &["--engine", "python", "--shadow", "--checkout", "repo"],
            &["--engine", "python", "--shadow"],
            &["--shadow"],
            &["--shadow=1"],
            &["--clients-only", "--shadow"],
        ] {
            let error = parse(args).unwrap_err();
            assert_eq!(error.exit_code, 2, "{args:?}");
            assert_eq!(error.message, SHADOW_RETIRED, "{args:?}");
        }
        assert!(SHADOW_RETIRED.contains("Nothing was changed"));
        assert!(SHADOW_RETIRED.contains("nothing replaces it"));
        assert!(SHADOW_RETIRED.contains("follow docs/dev/run-rust-beside-python.md"));
        // Dropping only --shadow from the old start would deploy the writer,
        // so the writer update is named as its own command.
        assert!(SHADOW_RETIRED.contains("with neither --shadow nor --engine"));
        assert!(!names_retired_python_step(SHADOW_RETIRED));
    }

    #[test]
    fn updates_without_shadow_parse_as_before() {
        // The near misses: a plain update, the Rust checkout engine and a
        // flag that only starts with --shadow.
        let plain = parse(&[]).unwrap();
        assert!(plain.engine.is_none() && plain.checkout.is_none());
        let checkout = parse(&["--engine", "rust", "--checkout", "repo"]).unwrap();
        assert_eq!(checkout.engine.as_deref(), Some("rust"));
        assert_eq!(
            parse(&["--shadow-x"]).unwrap_err().message,
            "unrecognized argument: --shadow-x"
        );
        // --engine python alone in release mode is still refused as retired.
        let release = parse(&["--engine", "python"]).unwrap_err().message;
        assert!(
            release.starts_with("--engine python is retired"),
            "{release}"
        );
    }
}
