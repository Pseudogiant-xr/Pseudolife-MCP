//! What `connect` needs from the unattended-update schedule: the schedules
//! installed here, read back beside the code that writes them, and their
//! re-creation for a new daemon URL through `--schedule` itself.
use super::*;
use crate::cli::update::Options;

/// One installed schedule, as `connect` reports and re-creates it.
pub(crate) struct Installed {
    /// The client schedule (what `--schedule` writes on a shim runtime with
    /// no daemon container) rather than the daemon's.
    pub client: bool,
    /// Where it lives, as a report names it.
    pub place: String,
    /// Its daily time, `HH:MM`, when it can be read.
    pub time: Option<String>,
    /// The daemon URL its command names.
    pub url: Option<String>,
    /// It is exactly what `--schedule` writes here for `url` at `time`:
    /// the command, and (systemd) the unit, its environment and its timer,
    /// enabled; (Task Scheduler) one daily trigger, enabled, interactive.
    pub shaped: bool,
    /// Why that cannot be told (no launcher to compare with, a description
    /// that cannot be read), when it cannot.
    pub why: Option<String>,
    /// Why `connect` leaves it as it is because of what systemd reads beyond
    /// the base files (a drop-in that sets anything not known to be
    /// harmless, one it cannot read or parse, a unit file loaded from
    /// elsewhere) or because the unit itself cannot be read: the cause and
    /// the step that resolves it. The schedule is then never current and
    /// never re-created.
    pub overridden: Option<Blocker>,
    /// A task setting `--schedule` never writes, named ("an end date"):
    /// re-registering the task would drop it.
    pub differs: Option<String>,
    /// The task's command is `--schedule`'s `-EncodedCommand` layout
    /// wrapper, so Task Scheduler shows its daemon URL only as base64.
    pub encoded: bool,
    /// What differs from what `--schedule` writes from this shell, when it
    /// is not shaped and that can be shown cheaply (the first differing
    /// line, a timer not enabled, a second action). `None` when it is
    /// shaped, or (a task) when only a named `differs` setting differs.
    pub mismatch: Option<String>,
    /// The one command that removes exactly this schedule.
    pub remove: String,
    /// The token file its run uses: its own, or on Windows, for a task from
    /// an earlier release, the one of the User-scope environment.
    pub token_file: Option<String>,
    /// The unit's files are exactly what `--schedule` writes, and systemd's
    /// user manager has not loaded the service yet.
    pub unloaded: bool,
}

/// Why `connect` cannot vouch for a schedule, and the step that resolves it,
/// kept apart so a row that has its own next step (the daemon moved away)
/// can name the cause without a fix that does not apply there.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Blocker {
    pub cause: String,
    pub fix: String,
    /// systemd's user manager still runs the service as it was before.
    unloaded: bool,
}

impl Blocker {
    pub(crate) fn new(cause: impl Into<String>, fix: impl Into<String>) -> Self {
        Blocker {
            cause: cause.into(),
            fix: fix.into(),
            unloaded: false,
        }
    }

    /// The whole sentence a row prints.
    pub(crate) fn sentence(&self) -> String {
        format!(
            "{}, so connect cannot vouch for it and leaves it as it is: {}",
            self.cause, self.fix
        )
    }
}

/// Where a row's repair command names the daemon URL `connect` moves to,
/// which only `connect` knows: it replaces this with that URL.
pub(crate) const TARGET: &str = "{the new daemon URL}";

/// What discovery reads the schedules through: the platform, the unit
/// directory `--schedule` writes to, the environment and home the drop-in
/// search path is built from, and the commands it runs (`schtasks`,
/// `systemctl`). `Host::here` is this machine; tests pass a fake one.
struct Host<'a> {
    windows: bool,
    linux: bool,
    dir: PathBuf,
    env: &'a dyn Fn(&str) -> Option<String>,
    home: PathBuf,
    run: &'a dyn Fn(&[String]) -> (i32, String),
}

fn run_here(argv: &[String]) -> (i32, String) {
    seams::run_cli(argv, None, 30, false)
}

fn env_here(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

impl Host<'static> {
    fn here() -> Self {
        Host {
            windows: cfg!(windows),
            linux: cfg!(target_os = "linux"),
            dir: systemd_dir(),
            env: &env_here,
            home: seams::home(),
            run: &run_here,
        }
    }
}

/// The daemon and client schedules installed on this machine. On Linux one
/// that exists but cannot be read is shown with that cause; on Windows one
/// whose query failed is left out, as it always was.
pub(crate) fn installed(names: &Names) -> Vec<Installed> {
    installed_with(names, &|url: &str| command(url))
}

fn installed_with(names: &Names, expected: &dyn Fn(&str) -> Result<Vec<String>>) -> Vec<Installed> {
    installed_on(&Host::here(), names, expected)
}

fn installed_on(
    host: &Host,
    names: &Names,
    expected: &dyn Fn(&str) -> Result<Vec<String>>,
) -> Vec<Installed> {
    [false, true]
        .into_iter()
        .filter_map(|client| {
            let name = if client {
                names.client_unit
            } else {
                names.unit
            };
            discovered(
                installed_kind_on(host, names, client, expected),
                host.linux,
                &host.dir,
                name,
                client,
            )
        })
        .collect()
}

/// What discovery reports for one kind's read. On Linux a unit or timer
/// that exists but cannot be read stays visible, as a schedule connect
/// cannot vouch for, with the read error and the real fix (repair or remove
/// the file: `--schedule` would fail on the same read), so a move never
/// leaves it behind unreported. On Windows a failed query cannot be told
/// from a task that does not exist (schtasks exits 1 for both), so it is
/// left out, as it always was.
fn discovered(
    read: std::result::Result<Option<Installed>, String>,
    linux: bool,
    dir: &Path,
    name: &str,
    client: bool,
) -> Option<Installed> {
    match read {
        Ok(found) => found,
        Err(cause) if linux => Some(unvouched(dir, name, client, &|remove| {
            Blocker::new(
                format!("{cause} (`update --schedule` would fail on the same read)"),
                format!(
                    "repair that file's permissions, or remove the schedule with `{remove}`, then re-run connect"
                ),
            )
        })),
        Err(_) => None,
    }
}

/// `path` as one POSIX shell word, so a command a row names works for any
/// path (an apostrophe in `$XDG_CONFIG_HOME` included).
fn shell_quoted(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// A systemd schedule connect cannot vouch for, shown with `said`, which is
/// given the command that removes it.
fn unvouched(dir: &Path, name: &str, client: bool, said: &dyn Fn(&str) -> Blocker) -> Installed {
    let file = |suffix: &str| shell_quoted(&dir.join(format!("{name}.{suffix}")));
    let remove = format!(
        "systemctl --user disable --now {name}.timer; rm -f {} {}; systemctl --user daemon-reload",
        file("service"),
        file("timer")
    );
    Installed {
        client,
        place: dir.join(format!("{name}.service")).display().to_string(),
        time: None,
        url: None,
        shaped: false,
        why: None,
        overridden: Some(said(&remove)),
        differs: None,
        encoded: false,
        mismatch: None,
        remove,
        token_file: None,
        unloaded: false,
    }
}

/// The schedule of one kind, read again: `None` when it is not installed,
/// and why when it could not be read (a failed, timed-out or interrupted
/// query, an unreadable unit).
pub(crate) fn installed_kind(
    names: &Names,
    client: bool,
) -> std::result::Result<Option<Installed>, String> {
    installed_kind_with(names, client, &|url: &str| command(url))
}

fn installed_kind_with(
    names: &Names,
    client: bool,
    expected: &dyn Fn(&str) -> Result<Vec<String>>,
) -> std::result::Result<Option<Installed>, String> {
    installed_kind_on(&Host::here(), names, client, expected)
}

fn installed_kind_on(
    host: &Host,
    names: &Names,
    client: bool,
    expected: &dyn Fn(&str) -> Result<Vec<String>>,
) -> std::result::Result<Option<Installed>, String> {
    if host.windows {
        let task = if client {
            names.client_task
        } else {
            names.task
        };
        let (code, xml) = (host.run)(&[
            "schtasks".into(),
            "/Query".into(),
            "/TN".into(),
            task.into(),
            "/XML".into(),
        ]);
        if code != 0 {
            // schtasks exits 1 both for a task that is gone and for a query
            // that failed or timed out, so the cause names all of them.
            return Err(format!(
                "Task Scheduler did not return it (`schtasks /Query` exited {code}: it is gone, or the query failed or timed out)"
            ));
        }
        let parse = |xml: &str| {
            // Which token file it names is not a question of its shape.
            let own = between(xml, "<Arguments>", "</Arguments>")
                .map(xml_unescape)
                .and_then(|arguments| windows_script(&arguments))
                .and_then(|script| script_token_file(&script));
            let mut found = windows_parse(task, client, xml, &|url| {
                schedule_windows(&expected(url)?, own.as_deref())
            });
            found.token_file = own.or_else(|| {
                let url = found.url.as_deref().filter(|_| !client)?;
                inherited_token_file(url, user_environment())
            });
            found
        };
        let found = parse(&xml);
        // A letter that the console's code page lacks can be all that differs.
        if !found.shaped
            && let Some(whole) = windows_definition(host, task)
        {
            return Ok(Some(parse(&whole)));
        }
        Ok(Some(found))
    } else if host.linux {
        let name = if client {
            names.client_unit
        } else {
            names.unit
        };
        let roots = systemd_roots(&host.dir, host.env, &host.home);
        // Which token file it names is not a question of its shape.
        let own = fs::read_to_string(host.dir.join(format!("{name}.service")))
            .ok()
            .and_then(|unit| unit_token_file(&unit));
        let systemctl = |args: &[&str]| {
            let mut argv: Vec<String> = vec!["systemctl".into(), "--user".into()];
            argv.extend(args.iter().map(|arg| (*arg).to_owned()));
            let result = (host.run)(&argv);
            if crate::cli::update::schedules::cancelled() {
                return Err("interrupted".to_owned());
            }
            Ok(result)
        };
        systemd_installed(
            &host.dir,
            &roots,
            name,
            client,
            &|| Ok(systemctl(&["is-enabled", "--quiet", &format!("{name}.timer")])?.0 == 0),
            &|unit| {
                let (code, out) = systemctl(&[
                    "show",
                    "--property=FragmentPath,DropInPaths,NeedDaemonReload",
                    unit,
                ])?;
                if code != 0 {
                    return Err(format!("`systemctl --user show {unit}` exited {code}"));
                }
                Ok(out)
            },
            &|url| {
                let lines = environment_lines(client, own.as_deref())?;
                service_body(name, &expected(url)?, &lines)
            },
        )
        .map(|found| {
            found.map(|found| Installed {
                token_file: own.clone(),
                ..found
            })
        })
    } else {
        Ok(None)
    }
}

/// A systemd unit `name` in `dir`, its timer, whether the timer is enabled
/// and what systemd reads beyond the base files for either: the drop-ins
/// under `roots` (`systemd_dropins`), checked against what systemd's own
/// user manager reports for each unit (`show`: its `FragmentPath` and
/// `DropInPaths`), so a file systemd applies that this search did not read
/// leaves the schedule alone rather than passing.
fn systemd_installed(
    dir: &Path,
    roots: &[PathBuf],
    name: &str,
    client: bool,
    enabled: &dyn Fn() -> std::result::Result<bool, String>,
    show: &dyn Fn(&str) -> std::result::Result<String, String>,
    expected: &dyn Fn(&str) -> Result<String>,
) -> std::result::Result<Option<Installed>, String> {
    let unit = dir.join(format!("{name}.service"));
    // `--schedule` saves and replaces these files as bytes, so one that is
    // not UTF-8 text is something it repairs; one that cannot be read at all
    // is not.
    let not_text = |path: &Path| {
        Ok(Some(unvouched(dir, name, client, &|remove| {
            Blocker::new(
                format!(
                    "{} is not UTF-8 text, so connect cannot compare it with what `update --schedule` writes",
                    path.display()
                ),
                format!(
                    "re-create it with `pseudolife-mcp update --schedule HH:MM --daemon-url {TARGET}` at your time (which replaces the file), or remove it with `{remove}`, then re-run connect"
                ),
            )
        })))
    };
    // A unit path that is a directory cannot be read, repaired by
    // permissions or removed by `rm`, so the row says to replace it.
    let timer_file = unit.with_extension("timer");
    for path in [&unit, &timer_file] {
        if path.is_dir() {
            return Ok(Some(unvouched(dir, name, client, &|_| {
                Blocker::new(
                    format!(
                        "{} is a directory, not a unit file, so connect cannot read the schedule",
                        path.display()
                    ),
                    format!(
                        "remove that directory (`rm -r {}`) and run `systemctl --user daemon-reload`, then re-create the schedule with `pseudolife-mcp update --schedule HH:MM --daemon-url {TARGET}` at your time, then re-run connect",
                        shell_quoted(path)
                    ),
                )
            })));
        }
    }
    // A unit or timer that is a symbolic link: `--schedule` refuses to write
    // through one (`atomic_unit`), so re-creating it would fail having
    // written nothing; the row says to replace the link first.
    for path in [&unit, &timer_file] {
        if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Ok(Some(unvouched(dir, name, client, &|_| {
                Blocker::new(
                    format!(
                        "{} is a symbolic link, which `update --schedule` will not write through",
                        path.display()
                    ),
                    format!(
                        "replace it with a regular file: remove the link (`rm {}`), then re-create the schedule with `pseudolife-mcp update --schedule HH:MM --daemon-url {TARGET}` at your time, then re-run connect",
                        shell_quoted(path)
                    ),
                )
            })));
        }
    }
    let service = match fs::read_to_string(&unit) {
        Ok(service) => service,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => return not_text(&unit),
        Err(error) => return Err(format!("{} cannot be read ({error})", unit.display())),
    };
    let timer = match fs::read_to_string(&timer_file) {
        Ok(timer) => timer,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return not_text(&timer_file);
        }
        Err(error) => {
            return Err(format!("{} cannot be read ({error})", timer_file.display()));
        }
    };
    // By presence, without interpreting them: a same-named unit file in any
    // other search root, or dependency links for the unit or its timer.
    if let Some(blocker) =
        systemd_shadows(dir, roots, name).or_else(|| systemd_dependencies(roots, name))
    {
        return Ok(Some(unvouched(dir, name, client, &|_| blocker.clone())));
    }
    let enabled = enabled()?;
    let overridden = match systemd_dropins(roots, name) {
        Err(blocked) => Some(blocked),
        Ok([service_read, timer_read]) => [("service", service_read), ("timer", timer_read)]
            .into_iter()
            .find_map(|(kind, read)| {
                let unit = format!("{name}.{kind}");
                match show(&unit) {
                    Err(cause) => Some(unasked(&cause)),
                    Ok(out) => systemd_disagrees(dir, &unit, &out, &read),
                }
            }),
    };
    Ok(Some(systemd_parse(
        dir, name, client, &service, &timer, enabled, overridden, expected,
    )))
}

/// The unit's own name and its dash prefixes, longest first
/// (`pseudolife-update`, `pseudolife-`), as systemd looks them up.
fn unit_stems(name: &str) -> Vec<String> {
    let mut stems: Vec<String> = name
        .match_indices('-')
        .map(|(at, _)| name[..=at].to_owned())
        .collect();
    stems.push(name.to_owned());
    stems.reverse();
    stems
}

/// A unit or timer file of the same name as the one `--schedule` writes, in
/// any search root but `dir`, loaded or not, ranking above or below it: by
/// presence, it can be what systemd runs now or after the next reload.
fn systemd_shadows(dir: &Path, roots: &[PathBuf], name: &str) -> Option<Blocker> {
    let own = canonical(dir);
    roots
        .iter()
        .filter(|root| canonical(root) != own)
        .flat_map(|root| ["service", "timer"].map(|kind| root.join(format!("{name}.{kind}"))))
        .find(|path| fs::symlink_metadata(path).is_ok())
        .map(|path| {
            Blocker::new(
                format!(
                    "systemd's search path also holds {}, a unit file of the same name as the one `update --schedule` writes, which systemd can load instead of it, now or at the next reload",
                    path.display()
                ),
                "remove or rename that file and run `systemctl --user daemon-reload`, then re-run connect; while it is there, connect leaves this schedule to you",
            )
        })
}

/// Dependency links for the unit or its timer (`<name>.<kind>.wants/`,
/// `.requires/`, `.upholds/`, their dash-prefix and top-level forms, in any
/// search root): by presence, without reading the links, whatever they are
/// (a dependency or a mask).
fn systemd_dependencies(roots: &[PathBuf], name: &str) -> Option<Blocker> {
    let stems = unit_stems(name);
    for kind in ["service", "timer"] {
        for dependency in ["wants", "requires", "upholds"] {
            let directories = roots.iter().flat_map(|root| {
                stems
                    .iter()
                    .map(|stem| format!("{stem}.{kind}.{dependency}"))
                    .chain([format!("{kind}.{dependency}")])
                    .map(move |leaf| root.join(leaf))
            });
            for directory in directories {
                let held = match fs::read_dir(&directory) {
                    Ok(mut entries) => entries.next().is_some(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                    Err(error) => {
                        return Some(Blocker::new(
                            format!(
                                "connect cannot read the systemd dependency directory {} ({error}), so it cannot tell whether anything was added there",
                                directory.display()
                            ),
                            "fix that directory's permissions or remove it, then re-run connect",
                        ));
                    }
                };
                if held {
                    return Some(Blocker::new(
                        format!(
                            "{} holds entries for the unit (dependency links, or a mask), additions to the schedule connect does not read",
                            directory.display()
                        ),
                        "remove the links you do not need and run `systemctl --user daemon-reload`, then re-run connect; while they are there, connect leaves this schedule to you",
                    ));
                }
            }
        }
    }
    None
}

fn unasked(cause: &str) -> Blocker {
    Blocker::new(
        format!(
            "connect could not ask systemd's user manager which files make up the unit ({cause}), so it cannot tell whether a drop-in changes the run"
        ),
        "re-run connect where the user manager runs (a login session), or manage this schedule by hand",
    )
}

/// The path as systemd would name it (`chase`, which resolves symlinks),
/// or as given when it cannot be resolved.
fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Where systemd's report for `unit` (`show --property=FragmentPath,
/// DropInPaths`) disagrees with this search: a unit file loaded from
/// anywhere but `dir`, or a drop-in it applies that `read` (the files this
/// search read as applying) does not hold. Either leaves the schedule alone.
fn systemd_disagrees(
    dir: &Path,
    unit: &str,
    out: &str,
    read: &std::collections::BTreeSet<PathBuf>,
) -> Option<Blocker> {
    let mut fragment = None;
    let mut dropins = Vec::new();
    let mut stale = true;
    for line in out.lines() {
        if let Some(value) = line.strip_prefix("FragmentPath=") {
            fragment = Some(value.trim().to_owned());
        } else if let Some(value) = line.strip_prefix("DropInPaths=") {
            match show_paths(value) {
                Some(paths) => dropins.extend(paths),
                None => {
                    return Some(Blocker::new(
                        format!(
                            "connect cannot decode the drop-in paths systemd's user manager reports for {unit} (`{value}`), so it cannot tell whether one changes the run"
                        ),
                        "move its drop-ins to a path without unusual characters and run `systemctl --user daemon-reload`, then re-run connect, or manage this schedule by hand",
                    ));
                }
            }
        } else if let Some(value) = line.strip_prefix("NeedDaemonReload=") {
            stale = value.trim() != "no";
        }
    }
    // What runs is what the user manager loaded: a file changed on disk
    // since then (or a report that does not say) is not yet in force, so
    // what connect read is not what runs.
    if stale {
        return Some(Blocker {
            // A move changes the service, and never the time alone.
            unloaded: unit.ends_with(".service"),
            ..Blocker::new(
                format!(
                    "systemd's user manager has not loaded {unit}'s files as they are on disk (it reports NeedDaemonReload), so what runs may differ from what connect reads"
                ),
                "run `systemctl --user daemon-reload`, then re-run connect",
            )
        });
    }
    let written = canonical(&dir.join(unit));
    match fragment.as_deref() {
        Some(path) if !path.is_empty() && canonical(Path::new(path)) == written => {}
        Some(path) if !path.is_empty() => {
            return Some(Blocker::new(
                format!(
                    "systemd's user manager loads {unit} from {path}, not from {} that `update --schedule` writes",
                    written.display()
                ),
                "remove the other unit file and run `systemctl --user daemon-reload`, or manage this schedule by hand",
            ));
        }
        _ if dir.join(unit).exists() => {
            return Some(Blocker::new(
                format!(
                    "systemd's user manager does not find {unit} although {} exists, so it searches other directories than this shell's environment names (its `XDG_CONFIG_HOME` differs; `systemctl --user show-environment` shows it)",
                    dir.join(unit).display()
                ),
                "re-run connect with the manager's environment, or move the schedule's files to a directory the manager searches and run `systemctl --user daemon-reload`",
            ));
        }
        _ => {
            return Some(Blocker::new(
                format!(
                    "systemd's user manager has no unit file for {unit} ({} is gone), so the schedule is incomplete",
                    written.display()
                ),
                format!(
                    "re-create it with `pseudolife-mcp update --schedule HH:MM --daemon-url {TARGET}` at your time, or remove what is left of it, then re-run connect"
                ),
            ));
        }
    }
    let read: std::collections::BTreeSet<PathBuf> =
        read.iter().map(|path| canonical(path)).collect();
    // A drop-in only the manager's search path reaches (a vendor,
    // portable-service or `user.attached` directory) is one connect never
    // reads: even a harmless one leaves the schedule hand-managed while it
    // applies, and the row says so.
    dropins.into_iter().find(|path| !read.contains(&canonical(path))).map(|path| {
        Blocker::new(
            format!(
                "systemd's user manager applies the drop-in {}, which connect's own search did not read (the manager's search path can differ from this shell's), so connect cannot tell whether it changes the run",
                path.display()
            ),
            "if it should not apply, remove it and run `systemctl --user daemon-reload`, then re-run connect; if it must stay (a vendor or system file), connect cannot manage this schedule while it applies, so it stays hand-managed: re-schedule it yourself when the daemon moves",
        )
    })
}

/// A `show` value listing paths, as systemd v259 prints a string array
/// (`bus-print-properties.c` through `shell_maybe_quote(…, 0)`, escape.c):
/// space-separated, each either bare or in double quotes with `\`, `"`,
/// `` ` `` and `$` backslash-escaped and control bytes C-escaped by
/// `cescape_char` (the named escapes `\a\b\f\n\r\t\v`, otherwise three
/// octal digits: `c\001d.conf`, as a real `systemctl --user show` printed it
/// on a Linux dev box, systemd 259, 15 November 2026). An octal byte of 0x80
/// or more is part of a name that is not UTF-8, which a Rust string cannot
/// hold. `None` for anything else, which the caller treats as unknown.
fn show_paths(value: &str) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let mut chars = value.trim().chars().peekable();
    loop {
        while chars.peek() == Some(&' ') {
            chars.next();
        }
        let Some(first) = chars.next() else {
            return Some(paths);
        };
        let mut path = String::new();
        if first == '"' {
            loop {
                match chars.next()? {
                    '"' => break,
                    '\\' => match chars.next()? {
                        c @ ('\\' | '"' | '`' | '$' | '\'') => path.push(c),
                        'n' => path.push('\n'),
                        't' => path.push('\t'),
                        'r' => path.push('\r'),
                        'a' => path.push('\u{7}'),
                        'b' => path.push('\u{8}'),
                        'f' => path.push('\u{c}'),
                        'v' => path.push('\u{b}'),
                        first @ '0'..='3' => {
                            let mut byte = first.to_digit(8)?;
                            for _ in 0..2 {
                                byte = byte * 8 + chars.next()?.to_digit(8)?;
                            }
                            if byte > 0x7f {
                                return None;
                            }
                            path.push(char::from(byte as u8));
                        }
                        _ => return None,
                    },
                    c => path.push(c),
                }
            }
            if chars.peek().is_some_and(|c| *c != ' ') {
                return None;
            }
        } else {
            if matches!(first, '\'' | '\\') {
                return None;
            }
            path.push(first);
            while let Some(c) = chars.peek().copied() {
                if c == ' ' {
                    break;
                }
                if matches!(c, '"' | '\'' | '\\') {
                    return None;
                }
                path.push(c);
                chars.next();
            }
        }
        paths.push(PathBuf::from(path));
    }
}

/// The user unit search path of systemd.unit(5) ("User Unit Search Path"),
/// highest priority first, with its XDG variables read through `env`;
/// `dir` is `$XDG_CONFIG_HOME/systemd/user`. The XDG lists follow what
/// `systemd-analyze --user unit-paths` printed (systemd 259, WSL Ubuntu, 15
/// November 2026): an unset `XDG_CONFIG_DIRS` adds nothing, and a set
/// `XDG_DATA_DIRS` keeps the vendor share directories after their `lib`
/// siblings. A relative or empty XDG entry is ignored, and a repeated
/// directory is listed once.
fn systemd_roots(dir: &Path, env: &dyn Fn(&str) -> Option<String>, home: &Path) -> Vec<PathBuf> {
    let absolute = |value: &str| Some(PathBuf::from(value)).filter(|path| path.is_absolute());
    let set = |key: &str| env(key).filter(|value| !value.is_empty());
    let list = |value: &str| -> Vec<PathBuf> {
        value
            .split(':')
            .filter_map(absolute)
            .map(|entry| entry.join("systemd/user"))
            .collect()
    };
    let runtime = set("XDG_RUNTIME_DIR").as_deref().and_then(absolute);
    let run = |leaf: &str| {
        runtime
            .iter()
            .map(|run| run.join("systemd").join(leaf))
            .collect::<Vec<_>>()
    };
    let data_home = set("XDG_DATA_HOME")
        .as_deref()
        .and_then(absolute)
        .unwrap_or_else(|| home.join(".local/share"));
    let vendor = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<Vec<_>>();
    let mut roots = vec![dir.with_file_name("user.control")];
    roots.extend(run("user.control"));
    roots.extend(run("transient"));
    roots.extend(run("generator.early"));
    roots.push(dir.to_path_buf());
    roots.extend(
        set("XDG_CONFIG_DIRS")
            .as_deref()
            .map(list)
            .unwrap_or_default(),
    );
    roots.push(PathBuf::from("/etc/systemd/user"));
    roots.extend(run("user"));
    roots.push(PathBuf::from("/run/systemd/user"));
    roots.extend(run("generator"));
    roots.push(data_home.join("systemd/user"));
    match set("XDG_DATA_DIRS") {
        Some(value) => {
            roots.extend(list(&value));
            roots.extend(vendor(&[
                "/usr/local/lib/systemd/user",
                "/usr/local/share/systemd/user",
                "/usr/lib/systemd/user",
                "/usr/share/systemd/user",
            ]));
        }
        None => roots.extend(vendor(&[
            "/usr/local/share/systemd/user",
            "/usr/share/systemd/user",
            "/usr/local/lib/systemd/user",
            "/usr/lib/systemd/user",
        ])),
    }
    roots.extend(run("generator.late"));
    let mut seen = std::collections::BTreeSet::new();
    roots.retain(|root| seen.insert(root.clone()));
    roots
}

/// The keys a drop-in may set while `connect` still vouches for the
/// schedule: only keys that cannot change what runs, which daemon it
/// targets, or when. Every other key, in any section (`[Unit]` keys such as
/// `OnSuccess=` or `Wants=` that start other units, namespace keys such as
/// `RootDirectory=` or `BindPaths=`, anything unknown), blocks, so the rule
/// fails closed by construction. The list holds only what a known harmless
/// vendor drop-in needs.
fn harmless_key(kind: &str, section: &str, key: &str) -> bool {
    match (kind, section, key) {
        // Fedora ships /usr/lib/systemd/user/service.d/10-timeout-abort.conf
        // (the reviewer's report, not verified here) with only this key: what
        // systemd does when a stop times out (abort, which dumps core,
        // instead of SIGKILL). It runs after the command and changes neither
        // the command, its URL nor when it runs.
        ("service", "Service", "TimeoutStopFailureMode") => true,
        _ => false,
    }
}

/// `text` split into lines as systemd's `read_line` splits a file
/// (src/basic/fileio.c, v259): a line ends at `\n`, `\r` or NUL, and at a
/// run of them in which no marker repeats (`\r\n`, `\n\r`, each optionally
/// followed by NUL), so a lone CR ends a line too.
fn systemd_lines(text: &str) -> Vec<&str> {
    const NUL: u8 = 1;
    const LF: u8 = 2;
    const CR: u8 = 4;
    let marker = |byte: u8| match byte {
        b'\0' => NUL,
        b'\n' => LF,
        b'\r' => CR,
        _ => 0,
    };
    let bytes = text.as_bytes();
    let (mut lines, mut start, mut at) = (Vec::new(), 0, 0);
    while at < bytes.len() {
        if marker(bytes[at]) == 0 {
            at += 1;
            continue;
        }
        lines.push(&text[start..at]);
        let mut seen = 0u8;
        while at < bytes.len() {
            let eol = marker(bytes[at]);
            if eol == 0 || seen & NUL != 0 || seen & eol != 0 {
                break;
            }
            seen |= eol;
            at += 1;
        }
        start = at;
    }
    if start < bytes.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Why a drop-in cannot be read as systemd reads it.
enum Unreadable {
    /// systemd cannot parse the line (an unterminated section header, or one
    /// with characters it refuses): it stops reading that file and loads the
    /// unit without it.
    Rejected(usize, &'static str),
}

/// The keys `text`, a drop-in for a unit of `kind`, sets that are not
/// harmless (`harmless_key`), in order (none: it is harmless), read exactly as systemd's `config_parse` and
/// `parse_line` read a file
/// (src/shared/conf-parser.c, v259):
/// - a line whose first non-whitespace character is `#` or `;` is a
///   comment, skipped whole, also in the middle of a continuation, before
///   anything else is decided about it;
/// - a UTF-8 byte-order mark is dropped from the first line that has one;
/// - a line continues onto the next when the text so far ends in an
///   unescaped backslash (an odd run of trailing backslashes, nothing after
///   it, decided on the raw line: `x \` followed by a space does not
///   continue, nor does `x\\`); the backslash becomes a space;
/// - the joined line is trimmed; a `[...]` line opens a section (an
///   unterminated one, or one with unsafe characters, makes systemd reject
///   the file); a line with no `=`, or an empty key, is ignored, as is a key
///   outside any section;
/// - a continuation still open at the end of the file is a last line.
///
/// A line systemd rejects ends the reading; it is the cause only when no
/// key before it was already one connect cannot vouch for.
fn dropin_sets(kind: &str, text: &str) -> std::result::Result<Vec<String>, Unreadable> {
    let whitespace = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r');
    let mut section: Option<String> = None;
    let mut continuation: Option<String> = None;
    let mut bom_seen = false;
    let mut line_number = 0;
    let mut keys = Vec::new();
    let mut handle =
        |line: &str, number: usize| -> std::result::Result<Option<String>, Unreadable> {
            let line = line.trim_matches(whitespace);
            if line.is_empty() {
                return Ok(None);
            }
            if let Some(rest) = line.strip_prefix('[') {
                let Some(name) = rest.strip_suffix(']') else {
                    return Err(Unreadable::Rejected(
                        number,
                        "an unterminated section header",
                    ));
                };
                // systemd's string_is_safe (src/basic/string-util.c, v259),
                // byte for byte: no ASCII control byte, DEL, quote or
                // backslash; bytes above 0x7f (a signed char) pass.
                if name
                    .bytes()
                    .any(|b| (1..b' ').contains(&b) || matches!(b, b'"' | b'\'' | b'\\' | 0x7f))
                {
                    return Err(Unreadable::Rejected(
                        number,
                        "a section header with characters systemd refuses",
                    ));
                }
                section = Some(name.to_owned());
                return Ok(None);
            }
            let Some(section) = &section else {
                return Ok(None);
            };
            let Some((key, _)) = line.split_once('=') else {
                return Ok(None);
            };
            let key = key.trim_matches(whitespace);
            if key.is_empty() {
                return Ok(None);
            }
            Ok((!harmless_key(kind, section, key)).then(|| format!("{key}=")))
        };
    for raw in systemd_lines(text) {
        line_number += 1;
        if raw.trim_start_matches(whitespace).starts_with(['#', ';']) {
            continue;
        }
        let mut line = raw;
        if !bom_seen && let Some(rest) = raw.strip_prefix('\u{feff}') {
            line = rest;
            bom_seen = true;
        }
        let mut joined = continuation.take().unwrap_or_default();
        joined.push_str(line);
        let mut escaped = false;
        for c in joined.chars() {
            escaped = if escaped { false } else { c == '\\' };
        }
        if escaped {
            joined.pop();
            joined.push(' ');
            continuation = Some(joined);
            continue;
        }
        match handle(&joined, line_number) {
            Ok(Some(key)) => keys.push(key),
            Ok(None) => {}
            Err(_) if !keys.is_empty() => return Ok(keys),
            Err(error) => return Err(error),
        }
    }
    if let Some(rest) = continuation {
        match handle(&rest, line_number + 1) {
            Ok(Some(key)) => keys.push(key),
            Ok(None) => {}
            Err(_) if !keys.is_empty() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(keys)
}

/// The drop-ins for the unit and its timer, as connect reads them: every
/// `.conf` file in the unit's own `<name>.<kind>.d`, its dash-prefix ones
/// (`pseudolife-update.service.d`, `pseudolife-.service.d`) and the
/// top-level `<kind>.d`, under each of `roots`. Every file is read and none
/// hides another: systemd lets a same-named file in an earlier directory
/// mask a later one (`conf_files_list_strv`), but whether it applies the
/// one that blocks or the one that does not depends on its loaded state,
/// so a blocking file blocks wherever it is, and its row says when systemd
/// may be ignoring it. The files read, the service's and the timer's apart
/// (each was checked only for its own unit's keys), or the sentence that
/// leaves the schedule alone: a blocking key set, or a directory or file
/// that cannot be read or that systemd rejects.
fn systemd_dropins(
    roots: &[PathBuf],
    name: &str,
) -> std::result::Result<[std::collections::BTreeSet<PathBuf>; 2], Blocker> {
    let mut stems: Vec<String> = name
        .match_indices('-')
        .map(|(at, _)| name[..=at].to_owned())
        .collect();
    stems.push(name.to_owned());
    let mut read: [std::collections::BTreeSet<PathBuf>; 2] = Default::default();
    for (index, kind) in ["service", "timer"].into_iter().enumerate() {
        let specific = roots.iter().flat_map(|root| {
            stems
                .iter()
                .rev()
                .map(move |stem| root.join(format!("{stem}.{kind}.d")))
        });
        let generic = roots.iter().map(|root| root.join(format!("{kind}.d")));
        let mut files = Vec::new();
        for directory in specific.chain(generic) {
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(Blocker::new(
                        format!(
                            "connect cannot read the systemd drop-in directory {} ({error}), so it cannot tell whether a drop-in there changes the run",
                            directory.display()
                        ),
                        "fix that directory's permissions or remove it, then re-run connect",
                    ));
                }
            };
            let mut found: Vec<_> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|file| file.extension().is_some_and(|ext| ext == "conf"))
                .collect();
            found.sort();
            files.extend(found);
        }
        // A name that appears in more than one directory: systemd applies
        // only one of them.
        let shared = |file: &Path| {
            files
                .iter()
                .filter(|other| other.file_name() == file.file_name())
                .count()
                > 1
        };
        for file in &files {
            let masked = if shared(file) {
                " (systemd may be ignoring this file because a same-named one takes precedence, but connect reads it either way)"
            } else {
                ""
            };
            let text = match fs::read_to_string(file) {
                Ok(text) => text,
                Err(error) => {
                    return Err(Blocker::new(
                        format!(
                            "connect cannot read the systemd drop-in {}{masked} ({error}), so it cannot tell whether that file changes the run",
                            file.display()
                        ),
                        "fix or remove the file, then re-run connect",
                    ));
                }
            };
            match dropin_sets(kind, &text) {
                Ok(keys) if keys.is_empty() => {
                    read[index].insert(file.clone());
                }
                Ok(keys) if kind == "timer" => {
                    let key = shown_key(&keys[0]);
                    // A timer key can change when the run happens, and one
                    // such as `Unit=` (or a `[Unit]` dependency) can start a
                    // service other than the one `--schedule` writes, so
                    // keeping the drop-in beside a re-created schedule is not
                    // a fix that works: the row offers removal only.
                    return Err(Blocker::new(
                        format!(
                            "the systemd drop-in {}{masked} sets {key}, which is not on the short list of keys connect knows cannot change what runs, which daemon it targets or when",
                            file.display()
                        ),
                        "remove the drop-in and run `systemctl --user daemon-reload` for connect to re-create the schedule on its next run; the schedule stays hand-managed while the drop-in applies",
                    ));
                }
                Ok(keys) => {
                    // Only a command or environment key can name a daemon;
                    // a drop-in setting anything else is kept by
                    // re-scheduling the base files beside it. Every key the
                    // file sets decides the advice, not only the first.
                    let key = shown_key(&keys[0]);
                    let names_daemon = keys.iter().any(|key| {
                        key.starts_with("Exec")
                            || matches!(
                                key.as_str(),
                                "Environment="
                                    | "EnvironmentFile="
                                    | "PassEnvironment="
                                    | "UnsetEnvironment="
                            )
                    });
                    // A key that names another unit starts or stops it
                    // beside the schedule, and connect never reads that one.
                    let names_unit = keys.iter().any(|key| {
                        matches!(
                            key.as_str(),
                            "OnSuccess="
                                | "OnFailure="
                                | "Wants="
                                | "Requires="
                                | "Requisite="
                                | "BindsTo="
                                | "PartOf="
                                | "Upholds="
                                | "PropagatesReloadTo="
                                | "PropagatesStopTo="
                                | "ReloadPropagatedFrom="
                                | "StopPropagatedFrom="
                                | "JoinsNamespaceOf="
                        )
                    });
                    let mut keep = if names_daemon {
                        "or keep it and point it at the new daemon yourself".to_owned()
                    } else {
                        format!(
                            "or keep it and re-schedule the base files yourself with `pseudolife-mcp update --schedule HH:MM --daemon-url {TARGET}`"
                        )
                    };
                    if names_unit {
                        keep.push_str("; the unit it names is not one connect reads, so check yourself that it does not run against the old daemon");
                    }
                    return Err(Blocker::new(
                        format!(
                            "the systemd drop-in {}{masked} sets {key}, which is not on the short list of keys connect knows cannot change what runs, which daemon it targets or when, and systemd applies it on top of the files `update --schedule` writes",
                            file.display()
                        ),
                        format!(
                            "the schedule stays hand-managed while that drop-in applies: remove the drop-in and run `systemctl --user daemon-reload` for connect to re-create the schedule on its next run, {keep}"
                        ),
                    ));
                }
                Err(Unreadable::Rejected(line, what)) => {
                    return Err(Blocker::new(
                        format!(
                            "systemd stops reading the drop-in {}{masked} at line {line} ({what}) and loads the unit without it, so what that file was meant to change is not in force and connect cannot tell what it applies",
                            file.display()
                        ),
                        "fix or remove that file, run `systemctl --user daemon-reload`, then re-run connect",
                    ));
                }
            }
        }
    }
    Ok(read)
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let end = text[start..].find(close)?;
    Some(&text[start..start + end])
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// `HH:MM` from the start of `text`, when it is one.
fn clock(text: &str) -> Option<String> {
    let time = text.get(..5)?;
    let bytes = time.as_bytes();
    (bytes[2] == b':'
        && [0, 1, 3, 4].iter().all(|&i| bytes[i].is_ascii_digit())
        && at(time).is_ok())
    .then(|| time.to_owned())
}

/// The value after `flag` in a command line that quotes each argument with
/// `quote`, as `--schedule` writes it.
fn flag_value(text: &str, quote: char) -> Option<String> {
    let open = format!("{quote}--daemon-url{quote} {quote}");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(quote)?;
    Some(text[start..start + end].to_owned())
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let bytes = text.trim().as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::new();
    let last = bytes.len() / 4;
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        // At most two pad characters, and only at the very end.
        if pad > 2 || (pad > 0 && index + 1 != last) {
            return None;
        }
        let mut n = 0u32;
        for &c in &chunk[..4 - pad] {
            n = (n << 6) | value(c)?;
        }
        n <<= 6 * pad as u32;
        let decoded = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(&decoded[..3 - pad]);
    }
    Some(out)
}

/// The script of the encoded wrapper `--schedule` writes.
fn windows_script(arguments: &str) -> Option<String> {
    let (_, encoded) = arguments.split_once("-EncodedCommand ")?;
    let units: Vec<u16> = decode_base64(encoded)?
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

/// The daemon URL a task's arguments name: plain, or inside the encoded
/// wrapper `--schedule` writes when the run needs settings of its own.
fn windows_url(arguments: &str) -> Option<String> {
    match windows_script(arguments) {
        Some(script) => flag_value(&script, '\''),
        None => flag_value(arguments, '"'),
    }
}

/// The token file the wrapper's script sets for its run.
fn script_token_file(script: &str) -> Option<String> {
    let (_, value) = script.split_once("$env:PSEUDOLIFE_MCP_TOKEN_FILE=")?;
    // Where the text ends before the statement does, the script names no file.
    let (file, rest) = powershell_text(value)?;
    rest.starts_with(';').then_some(file)
}

/// The quoted text that `script` starts with, as PowerShell reads what
/// `powershell_quoted` writes, and what stands behind it.
fn powershell_text(script: &str) -> Option<(String, &str)> {
    let mut text = String::new();
    let mut rest = script.strip_prefix('\'')?.chars();
    while let Some(letter) = rest.next() {
        if !single_quote(letter) {
            text.push(letter);
            continue;
        }
        let behind = rest.as_str();
        match rest.next() {
            Some(second) if single_quote(second) => text.push(second),
            _ => return Some((text, behind)),
        }
    }
    None
}

/// The address and the token file in a task's action, when `--schedule` writes
/// exactly this action. Its parts are read, and what the same functions make of
/// them must be the action again: anything a person changed in it could mean
/// something else to the run than to this look. The launcher and the folders
/// are the ones of the shell that wrote it, so they are not compared with this
/// one's.
fn own_action(xml: &str) -> Option<(String, Option<String>)> {
    own_task(xml).map(|(_, url, file)| (url, file))
}

/// The launcher that a task starts, when `--schedule` writes exactly this
/// action.
pub(crate) fn own_launcher(xml: &str) -> Option<PathBuf> {
    own_task(xml).map(|(launcher, _, _)| PathBuf::from(launcher))
}

/// Whether a task does one thing, in no folder of its own, as every task that
/// we write.
pub(crate) fn one_action(xml: &str) -> bool {
    actions(xml) == (1, 0) && !xml.contains("<WorkingDirectory>")
}

fn own_task(xml: &str) -> Option<(String, String, Option<String>)> {
    if !one_action(xml) {
        return None;
    }
    let program = xml_unescape(between(xml, "<Command>", "</Command>")?);
    let arguments = xml_unescape(between(xml, "<Arguments>", "</Arguments>")?);
    let url = windows_url(&arguments)?;
    // By its name: Task Scheduler's text does not have every letter of a path.
    let ours = |launcher: &str| launcher.ends_with("\\pseudolife-mcp.exe");
    let Some(script) = windows_script(&arguments) else {
        let same = windows_arguments(&scheduled(&program, &url)).ok()? == arguments;
        return (ours(&program) && same).then_some((program, url, None));
    };
    let keys = LAYOUT.iter().chain(&["PSEUDOLIFE_MCP_TOKEN_FILE"]);
    let (mut set, launcher) = wrapped(&script, keys)?;
    let chosen =
        |(key, value): &(&str, String)| *key == "PSEUDOLIFE_SHIM_LAUNCHER" && *value == launcher;
    let same = !set.is_empty()
        && program.ends_with(crate::windows_powershell::PROGRAM)
        && (ours(&launcher) || set.iter().any(chosen))
        && windows_wrapper(&set, &scheduled(&launcher, &url)).ok()? == script
        && wrapper_arguments(&script) == arguments;
    let file = set.pop().filter(|(key, _)| !LAYOUT.contains(key));
    same.then_some((launcher, url, file.map(|(_, file)| file)))
}

/// The variables that a wrapper's script sets, of `keys` in their order, and
/// the program that it starts.
fn wrapped<'k>(
    script: &str,
    keys: impl Iterator<Item = &'k &'static str>,
) -> Option<(Vec<(&'static str, String)>, String)> {
    let mut rest = script;
    let mut set = Vec::new();
    for key in keys {
        let value = rest.strip_prefix("$env:").and_then(|r| r.strip_prefix(key));
        if let Some(value) = value.and_then(|value| value.strip_prefix('=')) {
            let (value, behind) = powershell_text(value)?;
            rest = behind.strip_prefix(';')?;
            set.push((*key, value));
        }
    }
    let (launcher, _) = powershell_text(rest.strip_prefix("& ")?)?;
    Some((set, launcher))
}

/// The launcher that a task starts, when `backup --schedule` writes exactly
/// this action, looked at as [`own_action`] does.
pub(crate) fn own_backup(xml: &str) -> Option<PathBuf> {
    use backup_job::{DOCKER, HEADLESS, job};
    if !one_action(xml) {
        return None;
    }
    let host = xml_unescape(between(xml, "<Command>", "</Command>")?);
    let arguments = xml_unescape(between(xml, "<Arguments>", "</Arguments>")?);
    let (program, rest) = arguments
        .strip_prefix(HEADLESS)?
        .strip_prefix('"')?
        .split_once("\" ")?;
    let (launcher, written) = match windows_script(rest) {
        None => (
            program.to_owned(),
            windows_arguments(&job(program)).ok()? == rest,
        ),
        Some(script) => {
            let keys = LAYOUT.iter().chain(DOCKER).chain(&["PSEUDOLIFE_DOCKER"]);
            let (set, launcher) = wrapped(&script, keys)?;
            let same = !set.is_empty()
                && program.ends_with(crate::windows_powershell::PROGRAM)
                && windows_wrapper(&set, &job(&launcher)).ok()? == script
                && wrapper_arguments(&script) == rest;
            (launcher, same)
        }
    };
    let host = host.to_lowercase().ends_with(r"\system32\conhost.exe");
    (host && written).then(|| PathBuf::from(launcher))
}

/// The script of a task that starts PowerShell with it and does nothing else,
/// as the scripts in `ops/` register one.
pub(crate) fn powershell_alone(xml: &str) -> Option<String> {
    if !one_action(xml) {
        return None;
    }
    let program = xml_unescape(between(xml, "<Command>", "</Command>")?).to_lowercase();
    let arguments = xml_unescape(between(xml, "<Arguments>", "</Arguments>")?);
    let (words, _) = arguments.split_once(" -EncodedCommand ")?;
    let ours = matches!(
        words,
        "-NoProfile -NonInteractive -WindowStyle Hidden" | "-NoProfile -WindowStyle Hidden"
    ) && (program.ends_with("pwsh.exe") || program.ends_with("powershell.exe"));
    // Words after the script are no Base64, so then there is no script.
    ours.then(|| windows_script(&arguments))?
}

/// How many programs a task starts, and how many other actions it has. Every
/// one counts, whatever its attributes (`<Exec id="x">`).
fn actions(xml: &str) -> (usize, usize) {
    let actions = between(xml, "<Actions", "</Actions>").unwrap_or_default();
    let opens = |element: &str| {
        actions
            .match_indices(&format!("<{element}"))
            .filter(|(at, _)| {
                matches!(
                    actions.as_bytes().get(at + element.len() + 1),
                    Some(b'>' | b' ' | b'/' | b'\t' | b'\r' | b'\n')
                )
            })
            .count()
    };
    let others = ["ComHandler", "SendEmail", "ShowMessage"].map(opens);
    (opens("Exec"), others.iter().sum())
}

/// The token file a unit sets for its run, as [`unit_quote`] wrote it.
fn unit_token_file(unit: &str) -> Option<String> {
    let value = unit.lines().find_map(|line| {
        line.strip_prefix("Environment=\"PSEUDOLIFE_MCP_TOKEN_FILE=")?
            .strip_suffix('"')
    })?;
    let mut file = String::new();
    let mut rest = value.chars();
    while let Some(c) = rest.next() {
        match c {
            '\\' => file.push(rest.next()?),
            '%' => {
                rest.next().filter(|next| *next == '%')?;
                file.push('%');
            }
            _ => file.push(c),
        }
    }
    Some(file)
}

/// What Task Scheduler does without a setting of the user's own. A task that
/// `--schedule` registers has these values, and an export leaves some of them
/// out.
const TASK_DEFAULTS: [(&str, &[&str]); 21] = [
    ("AllowHardTerminate", &["true"]),
    ("AllowStartOnDemand", &["true"]),
    ("DisallowStartIfOnBatteries", &["true"]),
    ("DisallowStartOnRemoteAppSession", &["false"]),
    ("Duration", &["PT10M"]),
    ("ExecutionTimeLimit", &["PT72H", "P3D"]),
    ("Hidden", &["false"]),
    ("IdleSettings", &[""]),
    ("MultipleInstancesPolicy", &["IgnoreNew"]),
    ("Priority", &["7"]),
    ("RestartOnIdle", &["false"]),
    ("RunOnlyIfIdle", &["false"]),
    ("RunOnlyIfNetworkAvailable", &["false"]),
    ("StartWhenAvailable", &["false"]),
    ("StopIfGoingOnBatteries", &["true"]),
    ("StopOnIdleEnd", &["true"]),
    ("UseUnifiedSchedulingEngine", &["true", "false"]),
    ("Volatile", &["false"]),
    ("WaitTimeout", &["PT1H"]),
    ("WakeToRun", &["false"]),
    // Whether the task is on is told apart.
    ("Enabled", &["true", "false"]),
];

/// The settings in a task's `<Settings>` that somebody changed: every one that
/// is not known to have the value `--schedule` gives it.
fn changed_settings(settings: &str) -> Vec<String> {
    let mut found = Vec::new();
    for part in settings.split('<').skip(1) {
        let (tag, text) = part.split_once('>').unwrap_or((part, ""));
        if tag.starts_with(['/', '!']) {
            continue;
        }
        let name = tag.trim_end_matches('/').trim();
        let known = TASK_DEFAULTS
            .iter()
            .any(|(known, values)| *known == name && values.contains(&text.trim()));
        if !known {
            found.push(if plain(name) {
                format!("a changed {name} setting")
            } else {
                "a setting that cannot be read".into()
            });
        }
    }
    found
}

/// The definition of `task` with every letter as it is: `schtasks` writes in
/// the console's code page, and this comes as base64, which none changes.
fn windows_definition(host: &Host, task: &str) -> Option<String> {
    let script = format!(
        "$ErrorActionPreference='Stop';[Console]::Out.Write([Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes((Export-ScheduledTask -TaskName {}))))",
        powershell_literal(task).ok()?
    );
    let (code, text) = (host.run)(&crate::windows_powershell::encoded(&script).ok()?);
    String::from_utf8(decode_base64(&text)?)
        .ok()
        .filter(|xml| code == 0 && !xml.is_empty())
}

/// What Task Scheduler says a task is.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Definition {
    Xml(String),
    /// It is there, and its definition could not be read.
    Unreadable,
    /// It is there, and Windows does not let this account see it.
    Hidden,
}

/// The name and definition of every task in the root folder of Task Scheduler
/// that this user can see, as [`windows_definition`] reads one. The list
/// leaves a hidden task out, so each of `names` that is not in it is asked
/// for by itself. An empty folder is not an error, though PowerShell reports
/// it as one.
pub(crate) type WindowsTasks = Vec<(String, Definition)>;
pub(crate) fn windows_tasks(names: &[&str]) -> std::result::Result<WindowsTasks, String> {
    // 0x80070002 and 0x80070003 say that there is no such task, 0x80070005
    // that this account may not see it.
    const SCRIPT: &str = "$ErrorActionPreference='Stop';$e={param($s)[Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($s))};try{$all=@(Get-ScheduledTask -TaskPath '\\')}catch{if($_.FullyQualifiedErrorId -like 'CmdletizationQuery_NotFound*'){$all=@()}else{throw}};foreach($t in $all){try{$x=Export-ScheduledTask -TaskPath '\\' -TaskName $t.TaskName}catch{$x=''};[Console]::Out.WriteLine((& $e $t.TaskName)+' '+(& $e $x))};$seen=@($all|ForEach-Object{$_.TaskName});$s=New-Object -ComObject Schedule.Service;$s.Connect();$f=$s.GetFolder('\\');foreach($n in @(NAMES)){if($seen -contains $n){continue};try{$null=$f.GetTask($n);$k='?'}catch{$c=$_.Exception.HResult;for($i=$_.Exception;$i;$i=$i.InnerException){if($i -is [Runtime.InteropServices.COMException]){$c=$i.HResult;break}};if($c -eq -2147024894 -or $c -eq -2147024893){continue};$k=if($c -eq -2147024891){'!'}else{'?'}};[Console]::Out.WriteLine((& $e $n)+' '+$k)}";
    let names = names
        .iter()
        .map(|name| powershell_literal(name))
        .collect::<Result<Vec<_>>>()
        .map_err(|why| why.to_string())?;
    let (code, said) = seams::run_cli(
        &crate::windows_powershell::encoded(&SCRIPT.replace("NAMES", &names.join(",")))?,
        None,
        60,
        false,
    );
    if code != 0 {
        let why = said.lines().next().unwrap_or_default();
        return Err(format!("Task Scheduler did not list its tasks ({why})"));
    }
    listed_tasks(&said).ok_or_else(|| "the list of scheduled tasks could not be read".to_owned())
}

/// The lines that [`windows_tasks`] has PowerShell write.
fn listed_tasks(said: &str) -> Option<WindowsTasks> {
    let text = |encoded: &str| String::from_utf8(decode_base64(encoded)?).ok();
    said.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| match line.split_once(' ') {
            Some((name, "!")) => Some((text(name)?, Definition::Hidden)),
            Some((name, "?")) => Some((text(name)?, Definition::Unreadable)),
            Some((name, xml)) => Some((text(name)?, Definition::Xml(text(xml)?))),
            None => Some((text(line)?, Definition::Unreadable)),
        })
        .collect()
}

/// What a task runs, in clear text: all of its actions, with every script
/// that they hold in an encoded form.
pub(crate) fn task_text(xml: &str) -> String {
    let actions = between(xml, "<Actions", "</Actions>").unwrap_or(xml);
    let mut text = xml_unescape(actions);
    let scripts: Vec<String> = text
        .split("-EncodedCommand ")
        .skip(1)
        // Also when the user added something behind it.
        .filter_map(|rest| rest.split(|c: char| c.is_whitespace() || c == '<').next())
        .filter_map(|encoded| windows_script(&format!("-EncodedCommand {encoded}")))
        .collect();
    for script in scripts {
        text.push('\n');
        text.push_str(&script);
    }
    text
}

/// Whether a daily task that starts at `start` misses a run that one of
/// `--schedule`'s would make: that one runs the next time it is that time of
/// day, as `start` writes it. Days are compared as a clock on the wall shows
/// them, also in a week when the clocks change. A start in another time zone is
/// on two days, there and here, and the later one counts.
fn starts_later(start: &str, now: chrono::NaiveDateTime) -> bool {
    use chrono::{DateTime, Local, NaiveDateTime};
    let start = DateTime::parse_from_rfc3339(start)
        .ok()
        .map(|at| (at.naive_local(), at.with_timezone(&Local).naive_local()))
        .or_else(|| {
            let at = NaiveDateTime::parse_from_str(start, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
            Some((at, at))
        });
    start.is_some_and(|(written, here)| {
        let next = if written.time() > now.time() {
            Some(now.date())
        } else {
            now.date().succ_opt()
        };
        next.is_some_and(|next| written.max(here).date() > next)
    })
}

/// A scheduled task's `/XML`, as `--schedule` registers it: one action
/// exactly as it registers it for the URL it names (`expected` gives that),
/// one daily calendar trigger, nothing disabled, an interactive logon.
fn windows_parse(
    task: &str,
    client: bool,
    xml: &str,
    expected: &dyn Fn(&str) -> Result<(String, String)>,
) -> Installed {
    let executable = between(xml, "<Command>", "</Command>").map(xml_unescape);
    let arguments = between(xml, "<Arguments>", "</Arguments>").map(xml_unescape);
    let start = between(xml, "<StartBoundary>", "</StartBoundary>");
    let time = start
        .and_then(|start| start.split_once('T'))
        .and_then(|(_, time)| clock(time));
    let url = arguments.as_deref().and_then(windows_url);
    let triggers = between(xml, "<Triggers>", "</Triggers>").unwrap_or_default();
    // Settings `--schedule` never writes, which re-registering would drop:
    // an end date would revive an expired task, a start date that is still to
    // come would be forgotten, a repetition or delay would
    // change when it runs, and elevation would be lost. `RunLevel` is read
    // only for `HighestAvailable`: the task `--schedule` registers
    // (`-RunLevel Limited`) exports no `RunLevel` at all (Windows dev VM,
    // 15 November 2026), and an absent element means least privilege.
    let mut found: Vec<String> = [
        ("<EndBoundary>", "an end date"),
        ("<Repetition>", "a repetition"),
        ("<RandomDelay>", "a random delay"),
        ("<Delay>", "a start delay"),
        (
            "<ExecutionTimeLimit>",
            "an execution time limit on its trigger",
        ),
    ]
    .iter()
    .filter(|(element, _)| triggers.contains(element))
    .map(|(_, setting)| (*setting).to_owned())
    .collect();
    let now = chrono::Local::now().naive_local();
    if start.is_some_and(|start| starts_later(start, now)) {
        found.insert(0, "a start date that is still to come".into());
    }
    if xml.contains("<RunLevel>HighestAvailable</RunLevel>") {
        found.push("highest privileges".into());
    }
    for (element, setting) in [
        ("<Description>", "a description"),
        ("<WorkingDirectory>", "a folder to start in"),
    ] {
        if xml.contains(element) {
            found.push(setting.into());
        }
    }
    match between(xml, "<Settings>", "</Settings>") {
        Some(settings) => found.extend(changed_settings(settings)),
        None if xml.contains("<Settings") => found.push("settings that cannot be read".into()),
        None => {}
    }
    let differs = match found.as_slice() {
        [] => None,
        [one] => Some(one.clone()),
        [rest @ .., last] => Some(format!("{} and {last}", rest.join(", "))),
    };
    // The one action `--schedule` registers is a single `Exec`.
    let (programs, other_actions) = actions(xml);
    let one_action = programs == 1 && other_actions == 0;
    let one_trigger = triggers.matches("Trigger>").count() == 2
        && triggers.contains("<CalendarTrigger>")
        && triggers.contains("<DaysInterval>1</DaysInterval>");
    let enabled = !xml.contains("<Enabled>false</Enabled>");
    let interactive = xml.contains("<LogonType>InteractiveToken</LogonType>");
    let as_registered = differs.is_none()
        && one_action
        && triggers.matches("Trigger>").count() == 2
        && triggers.contains("<CalendarTrigger>")
        && triggers.contains("<DaysInterval>1</DaysInterval>")
        && !xml.contains("<Enabled>false</Enabled>")
        && xml.contains("<LogonType>InteractiveToken</LogonType>");
    let mut why = None;
    // Where only schtasks could be asked, which writes in the console code
    // page: a path outside it arrives as replacement characters and cannot be
    // compared.
    if xml.contains('\u{fffd}') {
        why = Some("Task Scheduler's description of it holds characters connect cannot read, such as a path outside the console code page".to_owned());
    }
    let shaped = why.is_none()
        && as_registered
        && match (&executable, &arguments, &url) {
            (Some(executable), Some(arguments), Some(url)) => match expected(url) {
                Ok((want, args)) => &want == executable && &args == arguments,
                Err(error) => {
                    why = Some(error.message);
                    false
                }
            },
            _ => false,
        };
    // What differs, cheaply: the first thing a task registered by
    // `--schedule` from this shell would not have. Never the command or its
    // arguments themselves, which can carry a secret; and a comparison
    // connect cannot make is not an equality.
    let command_differs = match (&executable, &arguments, &url) {
        (Some(executable), Some(arguments), Some(url)) => match expected(url) {
            Ok((want, args)) => match (&want != executable, &args != arguments) {
                (true, true) => Some("its action's program and arguments are not the ones `update --schedule` from this shell registers".to_owned()),
                (true, false) => Some("its action's program is not the one `update --schedule` from this shell registers".to_owned()),
                (false, true) => Some("its action's arguments are not the ones `update --schedule` from this shell registers".to_owned()),
                (false, false) => None,
            },
            Err(error) => Some(format!(
                "connect cannot work out the action `update --schedule` from this shell registers, to compare: {}",
                error.message
            )),
        },
        _ => None,
    };
    let mismatch = if shaped || why.is_some() {
        None
    } else if !one_action {
        Some(format!(
            "it has {} actions where `update --schedule` registers one",
            programs + other_actions
        ))
    } else if !one_trigger {
        Some(
            "its trigger is not the one daily calendar trigger `update --schedule` registers"
                .to_owned(),
        )
    } else if !enabled {
        Some("it is disabled".to_owned())
    } else if !interactive {
        Some(
            "it does not run as the logged-on user, as `update --schedule` registers it".to_owned(),
        )
    } else {
        // With only a named `differs` setting different, `mismatch` is
        // `None`, so the row can say nothing else in it differs.
        command_differs
    };
    Installed {
        client,
        place: format!("the scheduled task '{task}'"),
        time,
        url,
        shaped,
        why,
        overridden: None,
        differs,
        mismatch,
        encoded: arguments
            .as_deref()
            .is_some_and(|arguments| arguments.contains("-EncodedCommand ")),
        remove: format!("schtasks /Delete /TN \"{task}\" /F"),
        token_file: None,
        unloaded: false,
    }
}

/// A key or section name a report may show: letters, digits, `_` and `-`
/// only. systemd reads anything before the first `=` as a key, so a
/// malformed line's "key" can hold a command and its secret arguments.
fn plain(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// A drop-in key (`Key=`) as a row shows it.
fn shown_key(key: &str) -> String {
    match key.strip_suffix('=') {
        Some(name) if plain(name) => key.to_owned(),
        _ => "a key connect does not show (not a plain name)".to_owned(),
    }
}

/// A unit file line as a report may show it: its key or section, never its
/// value, which can be a secret.
fn line_label(line: &str) -> String {
    let line = line.trim();
    if line.is_empty() {
        "an empty line".to_owned()
    } else if line.starts_with('#') || line.starts_with(';') {
        "a comment line".to_owned()
    } else if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if plain(section) {
            format!("the section header `[{section}]`")
        } else {
            "a section header connect does not show".to_owned()
        }
    } else {
        match line.split_once('=') {
            Some((key, _)) if plain(key.trim()) => format!("a `{}=` line", key.trim()),
            _ => "a line connect does not show".to_owned(),
        }
    }
}

/// A systemd unit and its timer, as `--schedule` installs them: the service
/// file exactly as it writes it for the URL it names (`expected` gives it),
/// the timer exactly as it writes it for the time it names, enabled.
#[allow(clippy::too_many_arguments)]
fn systemd_parse(
    dir: &Path,
    name: &str,
    client: bool,
    service: &str,
    timer: &str,
    enabled: bool,
    overridden: Option<Blocker>,
    expected: &dyn Fn(&str) -> Result<String>,
) -> Installed {
    let url = service
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart="))
        .and_then(|exec| flag_value(exec, '"'));
    let time = timer
        .lines()
        .filter_map(|line| line.strip_prefix("OnCalendar="))
        .find_map(|calendar| calendar.split_whitespace().nth(1).and_then(clock));
    let timer_shaped = time
        .as_deref()
        .and_then(|time| at(time).ok())
        .is_some_and(|(hour, minute)| timer == timer_body(name, hour, minute));
    let mut why = None;
    let exact = enabled
        && timer_shaped
        && match url.as_deref() {
            Some(url) => match expected(url) {
                Ok(want) => want == service,
                Err(error) => {
                    why = Some(error.message);
                    false
                }
            },
            None => false,
        };
    let shaped = overridden.is_none() && exact;
    if overridden.is_some() {
        why = None;
    }
    let unloaded = exact && overridden.as_ref().is_some_and(|blocker| blocker.unloaded);
    // What differs, cheaply: the first line that is not what `--schedule`
    // writes from this shell (its command, environment or timer), named by
    // its key alone, because a value (an `Environment=` token, a command's
    // arguments) can be a secret.
    let first_difference = |file: &str, have: &str, want: &str| -> Option<String> {
        let (have, want): (Vec<&str>, Vec<&str>) = (have.lines().collect(), want.lines().collect());
        (0..have.len().max(want.len())).find_map(|line| match (have.get(line), want.get(line)) {
            (Some(a), Some(b)) if a == b => None,
            (Some(a), Some(b)) if line_label(a) == line_label(b) => Some(format!(
                "its {file} has {} that differs from the one `update --schedule` from this shell writes",
                line_label(a)
            )),
            (a, b) => Some(format!(
                "its {file} has {} where `update --schedule` from this shell writes {}",
                a.map_or("nothing".to_owned(), |a| line_label(a)),
                b.map_or("nothing".to_owned(), |b| line_label(b))
            )),
        })
    };
    let mismatch = if shaped || why.is_some() || overridden.is_some() {
        None
    } else if !enabled {
        Some("its timer is not enabled".to_owned())
    } else if !timer_shaped {
        match time.as_deref().and_then(|time| at(time).ok()) {
            Some((hour, minute)) => {
                first_difference("timer", timer, &timer_body(name, hour, minute))
            }
            None => Some("its timer has no daily time connect can read".to_owned()),
        }
    } else {
        url.as_deref()
            .and_then(|url| expected(url).ok())
            .and_then(|want| first_difference("service", service, &want))
    };
    let file = |suffix: &str| shell_quoted(&dir.join(format!("{name}.{suffix}")));
    Installed {
        client,
        place: dir.join(format!("{name}.service")).display().to_string(),
        time,
        url,
        shaped,
        why,
        overridden,
        differs: None,
        encoded: false,
        mismatch,
        remove: format!(
            "systemctl --user disable --now {name}.timer; rm -f {} {}; systemctl --user daemon-reload",
            file("service"),
            file("timer")
        ),
        token_file: None,
        unloaded,
    }
}

fn options(url: &str) -> Update {
    Update::new(Options {
        daemon_url: url.to_owned(),
        as_json: true,
        ..Options::default()
    })
}

/// Why `--schedule` here would not re-create a schedule: `other_kind` when
/// it would write the other kind of schedule instead.
pub(crate) struct Refusal {
    pub other_kind: bool,
    pub reason: String,
}

fn same_kind(update: &Update, client: bool) -> std::result::Result<(), Refusal> {
    let other = |reason: &str| Refusal {
        other_kind: true,
        reason: reason.to_owned(),
    };
    match client_kind(update) {
        Ok(here) if here == client => Ok(()),
        Ok(true) => Err(other(
            "this machine runs no daemon container, so `update --schedule` here writes the client schedule instead",
        )),
        Ok(false) => Err(other(
            "this machine runs the daemon container, so `update --schedule` here writes the daemon's schedule instead",
        )),
        Err(error) => Err(Refusal {
            other_kind: false,
            reason: error.message,
        }),
    }
}

/// Why `--schedule` here would not re-create the schedule of this kind for
/// `url` (a different kind, an unlocatable launcher, no bearer for the
/// daemon's run), checked before anything is written.
pub(crate) fn preflight(client: bool, url: &str) -> std::result::Result<(), Refusal> {
    let update = options(url);
    same_kind(&update, client)?;
    let refuse = |reason: String| Refusal {
        other_kind: false,
        reason,
    };
    command(url).map_err(|error| refuse(error.message))?;
    if !client && !credential(url, &token_source()) {
        return Err(refuse(no_bearer_text(url, cfg!(windows))));
    }
    Ok(())
}

/// What the daemon's task of Windows runs with, for a look that changes
/// nothing: whatever else somebody set in it does not matter here.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Task {
    /// The time of a trigger that still starts it.
    pub time: Option<String>,
    /// `None` when its action is not one that `--schedule` writes.
    pub url: Option<String>,
    /// The token file that the task names itself. Without one, what the
    /// User-scope environment has for its address: a file, or a token.
    pub file: Option<String>,
    pub token: Option<String>,
    /// It is off, or each of its triggers is or has an end date that has
    /// passed: it starts no more by itself.
    pub ended: bool,
}

/// The daemon's task here, when Task Scheduler shows one.
pub(crate) fn task(names: &Names) -> Option<Task> {
    let query = ["schtasks", "/Query", "/TN", names.task, "/XML"].map(str::to_owned);
    let (code, xml) = run_here(&query);
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S");
    (code == 0).then(|| task_in(&xml, &now.to_string(), user_environment))
}

/// What each trigger of a task holds. One that sets nothing stands without a
/// closing tag, and is empty here.
fn triggers(xml: &str) -> Vec<&str> {
    let all = between(xml, "<Triggers>", "</Triggers>").unwrap_or_default();
    let mut found = Vec::new();
    // Every tag of a trigger ends its name so: `<CalendarTrigger>`,
    // `<LogonTrigger id="x">`, `<LogonTrigger />`, `</CalendarTrigger>`.
    for part in all.split("Trigger>") {
        found.extend(part.matches("Trigger />").map(|_| ""));
        found.extend(part.rsplit_once("</").map(|(held, _)| held));
    }
    found
}

fn task_in(xml: &str, now: &str, user: impl FnOnce() -> Source) -> Task {
    let (url, file) = own_action(xml).unzip();
    // Local time, as Task Scheduler writes it.
    let past = |end: &str| end.get(..now.len()).unwrap_or(end) < now;
    let off = |part: &str| part.contains("<Enabled>false</Enabled>");
    let ended = |part: &str| between(part, "<EndBoundary>", "</EndBoundary>").is_some_and(past);
    let time = |part: &str| {
        between(part, "<StartBoundary>", "</StartBoundary>")
            .and_then(|start| clock(start.split_once('T')?.1))
    };
    let mut live = triggers(xml);
    live.retain(|part| !off(part) && !ended(part));
    let mut found = Task {
        time: live.iter().find_map(|part| time(part)),
        url,
        file: file.flatten(),
        token: None,
        ended: live.is_empty() || between(xml, "<Settings>", "</Settings>").is_some_and(off),
    };
    if let (Some(url), None) = (&found.url, &found.file) {
        let user = user();
        if token_for_another(url, &user).is_none() {
            // The file wins, as in the client itself.
            found.token = user.token.filter(|_| user.file.is_none());
            found.file = user.file;
        }
    }
    found
}

/// What a person runs in PowerShell to set the daemon's task up again, for
/// `url` and with this token file.
pub(crate) fn task_again(url: &str, file: &str, time: Option<&str>) -> String {
    let (url, file) = (powershell_quoted(url), powershell_quoted(file));
    let time = time.unwrap_or("HH:MM");
    format!(
        "$env:PSEUDOLIFE_MCP_DAEMON_URL={url}; $env:PSEUDOLIFE_MCP_TOKEN_FILE={file}; pseudolife-mcp update --schedule {time} --daemon-url {url}"
    )
}

/// Have systemd's user manager load the unit files that are on disk, as the
/// last step of a write that was stopped before it.
pub(crate) fn load_units() -> bool {
    run_here(&["systemctl", "--user", "daemon-reload"].map(str::to_owned)).0 == 0
}

/// Write the daemon's schedule again, daily at `when` against `url`, for a
/// run that uses `token_file`; `check` runs immediately before the write, and
/// nothing is written when it refuses.
pub(crate) fn retoken(
    names: &Names,
    when: &str,
    url: &str,
    token_file: &str,
    check: &dyn Fn() -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    let mut update = options(url);
    let text = |error: UpdateError| error.message;
    let (hour, minute) = at(when).map_err(text)?;
    let argv = command(url).map_err(text)?;
    check()?;
    write(
        &mut update,
        names,
        false,
        hour,
        minute,
        &argv,
        Some(token_file),
    )
    .map_err(text)
}

/// Why a re-creation stopped.
pub(crate) enum Stop {
    /// `check`, run immediately before the write, refused: nothing was
    /// written.
    Changed(String),
    /// `--schedule` itself refused or failed.
    Failed(String),
}

/// Re-create the schedule of this kind daily at `when` against `url`
/// through `--schedule`, running `check` after its own checks (the machine
/// kind, the daemon's `/health` for a client) and immediately before it
/// writes; the steps it reports, or why it stopped.
pub(crate) fn reschedule(
    names: &Names,
    client: bool,
    when: &str,
    url: &str,
    check: &dyn Fn() -> std::result::Result<(), String>,
) -> std::result::Result<Vec<String>, Stop> {
    let mut update = options(url);
    update.o.schedule = Some(when.to_owned());
    // The kind is worked out once: `same_kind` asks `client_kind`, and the
    // verified answer is what `schedule_for` writes ([`schedule`] would
    // ask again, and a daemon container started or stopped in between would
    // make it write the other kind).
    same_kind(&update, client).map_err(|refusal| Stop::Failed(refusal.reason))?;
    let changed = std::cell::RefCell::new(None);
    let gate = || -> Result<()> {
        check().map_err(|cause| {
            let error = UpdateError::usage(cause.clone());
            *changed.borrow_mut() = Some(cause);
            error
        })
    };
    match schedule_for(
        &mut update,
        when,
        names,
        client,
        &command,
        &token_source(),
        &gate,
    ) {
        Ok(()) => Ok(update.report.steps),
        Err(error) => Err(match changed.take() {
            Some(cause) => Stop::Changed(cause),
            None => Stop::Failed(error.message),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "http://127.0.0.1:8765";
    const NAME: &str = "pseudolife-update";

    fn argv(url: &str) -> Result<Vec<String>> {
        Ok(vec![
            r"C:\fixture\bin\pseudolife-mcp.exe".into(),
            "update".into(),
            "--unattended".into(),
            "--daemon-url".into(),
            url.into(),
        ])
    }

    /// A task's `/XML` as `--schedule` registers it, with `edit` applied:
    /// the shape `schtasks /Query /XML` exported on the Windows dev VM on 15
    /// November 2026 for a task registered as `--schedule` registers it (no
    /// `RunLevel`, no `Enabled` element), its user id redacted.
    fn task_xml(command: &str, arguments: &str, edit: impl Fn(String) -> String) -> String {
        let escape = |text: &str| text.replace('&', "&amp;").replace('"', "&quot;");
        edit(format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n<Task version=\"1.3\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n  <RegistrationInfo>\n    <URI>\\T</URI>\n  </RegistrationInfo>\n  <Principals>\n    <Principal id=\"Author\">\n      <UserId>user</UserId>\n      <LogonType>InteractiveToken</LogonType>\n    </Principal>\n  </Principals>\n  <Settings>\n    <DisallowStartIfOnBatteries>true</DisallowStartIfOnBatteries>\n    <StopIfGoingOnBatteries>true</StopIfGoingOnBatteries>\n    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n    <IdleSettings>\n      <Duration>PT10M</Duration>\n      <WaitTimeout>PT1H</WaitTimeout>\n      <StopOnIdleEnd>true</StopOnIdleEnd>\n      <RestartOnIdle>false</RestartOnIdle>\n    </IdleSettings>\n    <UseUnifiedSchedulingEngine>true</UseUnifiedSchedulingEngine>\n  </Settings>\n  <Triggers>\n    <CalendarTrigger>\n      <StartBoundary>2026-11-14T03:07:00+11:00</StartBoundary>\n      <ScheduleByDay>\n        <DaysInterval>1</DaysInterval>\n      </ScheduleByDay>\n    </CalendarTrigger>\n  </Triggers>\n  <Actions Context=\"Author\">\n    <Exec>\n      <Command>{}</Command>\n      <Arguments>{}</Arguments>\n    </Exec>\n  </Actions>\n</Task>\n",
            escape(command),
            escape(arguments)
        ))
    }

    fn windows_expected(url: &str) -> Result<(String, String)> {
        let argv = argv(url)?;
        let arguments = argv[1..]
            .iter()
            .map(|s| windows_quote(s))
            .collect::<Result<Vec<_>>>()?
            .join(" ");
        Ok((argv[0].clone(), arguments))
    }

    /// A task whose definition cannot be read is one that is there.
    #[test]
    fn a_task_that_cannot_be_read_is_listed_without_its_definition() {
        let listed = listed_tasks("YQ== PHgvPg==\r\nYg== \r\n").unwrap();
        let task = |name: &str, definition| (name.to_owned(), definition);
        assert_eq!(
            listed,
            [
                task("a", Definition::Xml("<x/>".into())),
                task("b", Definition::Unreadable)
            ]
        );
        // One that only an answer to its own name shows.
        assert_eq!(
            listed_tasks("YQ== !\nYg== ?\n").unwrap(),
            [
                task("a", Definition::Hidden),
                task("b", Definition::Unreadable)
            ]
        );
        assert_eq!(listed_tasks(""), Some(Vec::new()));
        assert_eq!(listed_tasks("not base64"), None);
    }

    #[test]
    fn a_task_as_schedule_registers_it_reads_back_its_url_and_time() {
        let (command, arguments) = windows_expected(URL).unwrap();
        let found = windows_parse(
            "T",
            true,
            &task_xml(&command, &arguments, |x| x),
            &windows_expected,
        );
        assert!(found.shaped);
        assert!(found.client);
        assert!(found.why.is_none());
        assert_eq!(found.url.as_deref(), Some(URL));
        assert_eq!(found.time.as_deref(), Some("03:07"));
        assert_eq!(found.place, "the scheduled task 'T'");
        assert_eq!(found.remove, "schtasks /Delete /TN \"T\" /F");
    }

    #[test]
    fn a_task_that_starts_on_a_later_day_is_named_and_not_written_again() {
        use chrono::{Duration, Local, SecondsFormat::Secs};
        let (command, arguments) = windows_expected(URL).unwrap();
        let read = |start: &str| {
            let xml = task_xml(&command, &arguments, |x| {
                let old = between(&x, "<StartBoundary>", "</StartBoundary>").unwrap();
                x.replace(old, start)
            });
            windows_parse("T", true, &xml, &windows_expected)
        };
        let now = Local::now();
        let (local, zone) = ("%Y-%m-%dT%H:%M:%S", |at: chrono::DateTime<Local>| {
            at.to_rfc3339_opts(Secs, false)
        });
        // What `--schedule` writes starts today, at a time that can be ahead.
        for hours in [-24 * 400, -1, 1, 23] {
            let start = now + Duration::hours(hours);
            for start in [start.format(local).to_string(), zone(start)] {
                let found = read(&start);
                assert!(found.shaped && found.differs.is_none(), "{start}");
            }
        }
        for hours in [24 * 2, 24 * 60] {
            let start = now + Duration::hours(hours);
            let utc = start.to_utc().to_rfc3339_opts(Secs, true);
            for start in [start.format(local).to_string(), zone(start), utc] {
                let found = read(&start);
                assert_eq!(
                    found.differs.as_deref(),
                    Some("a start date that is still to come"),
                    "{start}"
                );
                assert!(!found.shaped && found.mismatch.is_none(), "{start}");
            }
        }
    }

    /// One of `--schedule`'s runs the next time it is that time of day, so a task
    /// that starts then loses nothing when it is written again.
    #[test]
    fn a_task_that_misses_the_next_run_starts_later() {
        let day = |day, hour, minute| {
            chrono::NaiveDate::from_ymd_opt(2026, 12, day)
                .and_then(|day| day.and_hms_opt(hour, minute, 0))
                .unwrap()
        };
        for (now, start, later) in [
            // It is not that time yet: the next run is today.
            (day(28, 9, 0), "2026-12-28T09:30:00", false),
            (day(28, 9, 0), "2026-12-29T09:30:00", true),
            (day(28, 0, 1), "2026-12-29T23:59:00", true),
            // It has been that time: the next run is tomorrow.
            (day(28, 9, 30), "2026-12-29T09:30:00", false),
            (day(28, 10, 0), "2026-12-29T09:30:00", false),
            (day(28, 10, 0), "2026-12-30T09:30:00", true),
            (day(31, 23, 0), "2027-01-01T03:07:00", false),
            (day(28, 9, 0), "2020-01-01T09:30:00", false),
            (day(28, 9, 0), "no date", false),
        ] {
            assert_eq!(starts_later(start, now), later, "{now} {start}");
        }
    }

    /// The time of day is written again as it stands there, also when the start
    /// is in another time zone than this computer. So that one is compared with
    /// the next run, and nothing of the days before the start is made up.
    #[test]
    fn a_start_in_another_time_zone_is_compared_by_the_time_that_is_written() {
        use chrono::{FixedOffset, Local, NaiveDate, TimeZone};
        let at = |(day, hour, minute): (u32, u32, u32)| {
            let day = NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
            day.and_hms_opt(hour, minute, 0).unwrap()
        };
        for (now, written, ahead, later) in [
            // One hour ahead of here: 09:30 there is 08:30 here.
            ((28, 9, 0), (29, 9, 30), 1, true),
            ((28, 10, 0), (29, 9, 30), 1, false),
            ((28, 10, 0), (30, 9, 30), 1, true),
            // It is the day before here, and the next 00:30 is a day early.
            ((28, 0, 10), (29, 0, 30), 1, true),
            // One hour behind: 09:30 there is 10:30 here.
            ((28, 9, 0), (29, 9, 30), -1, true),
            ((28, 10, 0), (29, 9, 30), -1, false),
            // Far behind: 20:00 there is the next morning here.
            ((28, 19, 0), (28, 20, 0), -11, true),
        ] {
            let (now, written) = (at(now), at(written));
            let here = Local.offset_from_local_datetime(&written).unwrap();
            let offset = FixedOffset::east_opt(here.local_minus_utc() + ahead * 3600).unwrap();
            let start = offset.from_local_datetime(&written).unwrap().to_rfc3339();
            assert_eq!(starts_later(&start, now), later, "{now} {start}");
        }
    }

    /// `schtasks` writes in the console's code page, which spoils a letter; the
    /// second read does not. Where that one fails, the first one counts.
    #[cfg(windows)]
    #[test]
    fn a_task_whose_path_has_any_letter_is_read_as_it_is() {
        let path = "C:\\Jos\u{e9} Pawe\u{142}\\bin\\pseudolife-mcp.exe";
        let expected = |url: &str| {
            let mut argv = argv(url)?;
            argv[0] = path.into();
            Ok(argv)
        };
        let (_, arguments) = windows_expected(URL).unwrap();
        let xml = task_xml(path, &arguments, |x| x);
        let whole = crate::windows_powershell::base64(xml.as_bytes());
        for (spoiled, second, shaped, reads) in [
            (
                xml.replace('\u{e9}', "\u{fffd}"),
                (0, whole.clone()),
                true,
                2,
            ),
            (xml.replace('\u{142}', "l"), (0, whole.clone()), true, 2),
            (
                xml.replace('\u{e9}', "\u{fffd}"),
                (1, "no such cmdlet".to_owned()),
                false,
                2,
            ),
            (
                xml.replace('\u{e9}', "\u{fffd}"),
                (0, String::new()),
                false,
                2,
            ),
            // One read is enough where nothing differs.
            (xml.clone(), (1, String::new()), true, 1),
        ] {
            let count = std::cell::Cell::new(0);
            let run = |argv: &[String]| {
                count.set(count.get() + 1);
                match argv[0].as_str() {
                    "schtasks" => (0, spoiled.clone()),
                    _ => second.clone(),
                }
            };
            let host = Host {
                windows: true,
                linux: false,
                dir: PathBuf::new(),
                env: &|_| None,
                home: PathBuf::new(),
                run: &run,
            };
            let found = installed_kind_on(&host, &NAMES, true, &expected)
                .unwrap()
                .unwrap();
            assert_eq!(
                (found.shaped, count.get()),
                (shaped, reads),
                "{second:?}: {:?}",
                found.why
            );
            assert_eq!(found.url.as_deref(), Some(URL));
        }
    }

    #[test]
    fn a_task_changed_from_what_schedule_registers_is_not_shaped() {
        let (command, arguments) = windows_expected(URL).unwrap();
        let shaped = |xml: String| windows_parse("T", false, &xml, &windows_expected).shaped;
        // Near misses: unchanged, and with the least-privilege default
        // written out, it is shaped.
        assert!(shaped(task_xml(&command, &arguments, |x| x)));
        assert!(shaped(task_xml(&command, &arguments, |x| x.replace(
            "</LogonType>",
            "</LogonType>\n      <RunLevel>LeastPrivilege</RunLevel>"
        ))));
        // The same URL, with an argument added by hand.
        let edited = windows_parse(
            "T",
            false,
            &task_xml(
                &command,
                &format!("{arguments} \"--tag\" \"0.23.1\""),
                |x| x,
            ),
            &windows_expected,
        );
        assert_eq!(edited.url.as_deref(), Some(URL));
        assert!(!edited.shaped);
        assert!(!shaped(task_xml(
            r"C:\elsewhere\pseudolife-mcp.exe",
            &arguments,
            |x| x
        )));
        for (what, edit) in [
            (
                "a second action",
                Box::new(|x: String| {
                    x.replace("</Actions>", "<Exec><Command>x</Command></Exec></Actions>")
                }) as Box<dyn Fn(String) -> String>,
            ),
            (
                "disabled",
                Box::new(|x: String| {
                    x.replace("<Settings>", "<Settings>\n    <Enabled>false</Enabled>")
                }),
            ),
            (
                "weekly",
                Box::new(|x: String| {
                    x.replace("ScheduleByDay>", "ScheduleByWeek>").replace(
                        "<DaysInterval>1</DaysInterval>",
                        "<WeeksInterval>1</WeeksInterval>",
                    )
                }),
            ),
            (
                "a second trigger",
                Box::new(|x: String| {
                    x.replace(
                        "</Triggers>",
                        "<LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers>",
                    )
                }),
            ),
            (
                "run whether logged on or not",
                Box::new(|x: String| x.replace("InteractiveToken", "Password")),
            ),
        ] {
            assert!(!shaped(task_xml(&command, &arguments, edit)), "{what}");
        }
    }

    #[test]
    fn a_task_setting_schedule_never_writes_is_named_and_not_shaped() {
        let (command, arguments) = windows_expected(URL).unwrap();
        let read = |edit: &dyn Fn(String) -> String| {
            windows_parse(
                "T",
                false,
                &task_xml(&command, &arguments, edit),
                &windows_expected,
            )
        };
        let plain = read(&|x| x);
        assert!(plain.shaped && plain.differs.is_none());
        let start = "</StartBoundary>";
        for (setting, edit) in [
            (
                "an end date",
                Box::new(move |x: String| {
                    x.replace(
                        start,
                        "</StartBoundary><EndBoundary>2026-11-20T00:00:00</EndBoundary>",
                    )
                }) as Box<dyn Fn(String) -> String>,
            ),
            (
                "a repetition",
                Box::new(move |x: String| {
                    x.replace(
                        start,
                        "</StartBoundary><Repetition><Interval>PT1H</Interval></Repetition>",
                    )
                }),
            ),
            (
                "a random delay",
                Box::new(|x: String| {
                    x.replace(
                        "</ScheduleByDay>",
                        "</ScheduleByDay><RandomDelay>PT1H</RandomDelay>",
                    )
                }),
            ),
            (
                "a start delay",
                Box::new(move |x: String| x.replace(start, "</StartBoundary><Delay>PT5M</Delay>")),
            ),
            (
                "an execution time limit on its trigger",
                Box::new(move |x: String| {
                    x.replace(
                        start,
                        "</StartBoundary><ExecutionTimeLimit>PT1H</ExecutionTimeLimit>",
                    )
                }),
            ),
            (
                "highest privileges",
                Box::new(|x: String| {
                    x.replace(
                        "</LogonType>",
                        "</LogonType><RunLevel>HighestAvailable</RunLevel>",
                    )
                }),
            ),
        ] {
            let found = read(&edit);
            assert!(!found.shaped, "{setting}");
            assert_eq!(found.differs.as_deref(), Some(setting));
        }
        // What a person can change for the whole task.
        let settings = |from: &'static str, to: &'static str| {
            let found = read(&move |x: String| {
                assert!(x.contains(from));
                x.replacen(from, to, 1)
            });
            (found.shaped, found.differs)
        };
        let end = "</Settings>";
        for (from, to, name) in [
            (
                end,
                "<StartWhenAvailable>true</StartWhenAvailable></Settings>",
                "StartWhenAvailable",
            ),
            (end, "<WakeToRun>true</WakeToRun></Settings>", "WakeToRun"),
            (
                end,
                "<ExecutionTimeLimit>PT1H</ExecutionTimeLimit></Settings>",
                "ExecutionTimeLimit",
            ),
            (end, "<Priority>4</Priority></Settings>", "Priority"),
            (end, "<Unheard>x</Unheard></Settings>", "Unheard"),
            (
                "<DisallowStartIfOnBatteries>true<",
                "<DisallowStartIfOnBatteries>false<",
                "DisallowStartIfOnBatteries",
            ),
            (
                "<StopIfGoingOnBatteries>true<",
                "<StopIfGoingOnBatteries>false<",
                "StopIfGoingOnBatteries",
            ),
        ] {
            let wanted = format!("a changed {name} setting");
            assert_eq!(settings(from, to), (false, Some(wanted)));
        }
        let restart = "<RestartOnFailure><Interval>PT1M</Interval><Count>3</Count></RestartOnFailure></Settings>";
        let (shaped, differs) = settings(end, restart);
        assert!(!shaped && differs.unwrap().contains("RestartOnFailure"));
        for (from, to, wanted) in [
            (
                "<Settings>",
                "<Settings lang=\"x\">",
                "settings that cannot be read",
            ),
            (
                "<URI>",
                "<Description>nightly</Description><URI>",
                "a description",
            ),
            (
                "</Arguments>",
                "</Arguments><WorkingDirectory>C:\\x</WorkingDirectory>",
                "a folder to start in",
            ),
        ] {
            assert_eq!(settings(from, to), (false, Some(wanted.to_owned())));
        }
        // The same values written out are no change.
        let written = "<AllowHardTerminate>true</AllowHardTerminate><StartWhenAvailable>false</StartWhenAvailable><RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable><AllowStartOnDemand>true</AllowStartOnDemand><Enabled>true</Enabled><Hidden>false</Hidden><RunOnlyIfIdle>false</RunOnlyIfIdle><WakeToRun>false</WakeToRun><ExecutionTimeLimit>P3D</ExecutionTimeLimit><Priority>7</Priority></Settings>";
        assert_eq!(settings(end, written), (true, None));
        // Several are listed together.
        let both = read(&|x: String| {
            x.replace(
                start,
                "</StartBoundary><EndBoundary>2026-11-20T00:00:00</EndBoundary><Delay>PT5M</Delay>",
            )
            .replace(
                "</LogonType>",
                "</LogonType><RunLevel>HighestAvailable</RunLevel>",
            )
        });
        assert_eq!(
            both.differs.as_deref(),
            Some("an end date, a start delay and highest privileges")
        );
        // Settings' own ExecutionTimeLimit (outside the trigger) is the
        // default every registration carries, not a trigger setting.
        let settings_limit = read(&|x: String| {
            x.replace(
                "</Settings>",
                "<ExecutionTimeLimit>PT72H</ExecutionTimeLimit></Settings>",
            )
        });
        assert!(settings_limit.shaped && settings_limit.differs.is_none());
    }

    #[test]
    fn a_task_that_cannot_be_compared_says_why() {
        let (command, arguments) = windows_expected(URL).unwrap();
        let no_launcher = |_: &str| -> Result<(String, String)> {
            Err(UpdateError::usage("no verified stable native launcher"))
        };
        let found = windows_parse(
            "T",
            false,
            &task_xml(&command, &arguments, |x| x),
            &no_launcher,
        );
        assert!(!found.shaped);
        assert_eq!(
            found.why.as_deref(),
            Some("no verified stable native launcher")
        );
        // With a named setting too, a comparison connect cannot make is not
        // an equality: what differs says so, so no row says "no change".
        let end_date = task_xml(&command, &arguments, |x| {
            x.replace(
                "</StartBoundary>",
                "</StartBoundary><EndBoundary>2026-11-20T00:00:00</EndBoundary>",
            )
        });
        let found = windows_parse("T", false, &end_date, &no_launcher);
        assert_eq!(found.differs.as_deref(), Some("an end date"));
        assert_eq!(
            found.mismatch.as_deref(),
            Some(
                "connect cannot work out the action `update --schedule` from this shell registers, to compare: no verified stable native launcher"
            )
        );
        // What differs never shows the action's program or arguments, which
        // can carry a secret.
        let secret = "PSEUDOLIFE_MCP_TOKEN=s3cr3t";
        let edited = task_xml(&command, &format!("{arguments} {secret}"), |x| x);
        let found = windows_parse("T", false, &edited, &windows_expected);
        assert_eq!(
            found.mismatch.as_deref(),
            Some(
                "its action's arguments are not the ones `update --schedule` from this shell registers"
            )
        );
        let edited = task_xml(&format!("{command}{secret}"), &arguments, |x| x);
        let shown = windows_parse("T", false, &edited, &windows_expected)
            .mismatch
            .unwrap();
        assert!(!shown.contains("s3cr3t"), "{shown}");
        let lossy = task_xml(&command.replace("fixture", "Zo\u{fffd}"), &arguments, |x| x);
        let found = windows_parse("T", false, &lossy, &windows_expected);
        assert!(!found.shaped);
        assert!(found.why.unwrap().contains("console code page"));
    }

    fn encoded(script: &str) -> String {
        let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        format!(
            "-NoLogo -NoProfile -NonInteractive -EncodedCommand {}",
            base64(&bytes)
        )
    }

    /// The daemon's task tells its address, its login and whether it runs on,
    /// whatever else a person set in it.
    #[test]
    fn a_task_tells_what_it_runs_with() {
        const NOW: &str = "2026-12-28T04:00:00";
        let (command, plain) = windows_expected(URL).unwrap();
        let text = |text: &str| Some(text.to_owned());
        let user = |url, file, token| {
            Source::of([url, file, token].map(|v: Option<&str>| v.map(str::to_owned)))
        };
        let read = |arguments: &str, edit: &dyn Fn(String) -> String, user: Source| {
            task_in(&task_xml(&command, arguments, edit), NOW, || user)
        };
        let same = |xml: String| xml;
        let far = "https://bank.example.com:8765";
        // The login that the user's environment has for this address.
        for (user, file, token) in [
            (user(None, Some("/f"), None), text("/f"), None),
            (user(Some(URL), None, Some("t")), None, text("t")),
            (user(Some(URL), Some("/f"), Some("t")), text("/f"), None),
            (user(Some(far), Some("/f"), Some("t")), None, None),
            (user(None, None, None), None, None),
        ] {
            let found = read(&plain, &same, user);
            assert!(!found.ended);
            assert_eq!((found.time, found.url), (text("03:07"), text(URL)));
            assert!((found.file, found.token) == (file, token));
        }
        // A task with a file of its own does not take the environment's.
        let script = format!(
            "$env:PSEUDOLIFE_MCP_TOKEN_FILE='C:\\it''s\\x.token';& 'C:\\b\\pseudolife-mcp.exe' 'update' '--unattended' '--daemon-url' '{URL}';exit $LASTEXITCODE"
        );
        let xml = task_xml(POWERSHELL, &encoded(&script), same);
        let found = task_in(&xml, NOW, || panic!("the environment was read"));
        assert_eq!(
            (found.url, found.file),
            (text(URL), text("C:\\it's\\x.token"))
        );
        // Whether it still runs.
        let end = |end: &str| {
            let end = format!("</StartBoundary><EndBoundary>{end}</EndBoundary>");
            move |xml: String| xml.replace("</StartBoundary>", &end)
        };
        let off = |xml: String| xml.replace("</Settings>", "<Enabled>false</Enabled></Settings>");
        let on = |xml: String| xml.replace("</Settings>", "<Enabled>true</Enabled></Settings>");
        let later = |xml: String| xml.replace("2026-11-14T03", "2027-06-01T03");
        // Beside the daily one another trigger, before it or after it.
        let trigger = |held: &str| format!("<TimeTrigger>{held}</TimeTrigger>");
        let first = |other: String| {
            move |xml: String| xml.replace("<Triggers>", &format!("<Triggers>{other}"))
        };
        let last = |other: String| {
            move |xml: String| xml.replace("</Triggers>", &format!("{other}</Triggers>"))
        };
        const OFF: &str =
            "<StartBoundary>2026-11-14T09:00:00</StartBoundary><Enabled>false</Enabled>";
        const OVER: &str = "<StartBoundary>2026-11-14T09:00:00</StartBoundary><EndBoundary>2026-12-01T00:00:00</EndBoundary>";
        // The daily one is off, and this is what stands beside it.
        let alone = |other: &'static str| {
            move |xml: String| {
                xml.replace(
                    "</CalendarTrigger>",
                    "<Enabled>false</Enabled></CalendarTrigger>",
                )
                .replace("</Triggers>", &format!("{other}</Triggers>"))
            }
        };
        let none = |xml: String| {
            let (start, rest) = xml.split_once("<Triggers>").unwrap();
            format!(
                "{start}<Triggers />{}",
                rest.split_once("</Triggers>").unwrap().1
            )
        };
        for (what, edit, ended) in [
            ("off", &off as &dyn Fn(String) -> String, true),
            ("on", &on, false),
            ("it ended", &end("2026-12-27T00:00:00"), true),
            ("it ends later", &end("2027-01-01T00:00:00+11:00"), false),
            ("it ends, by date", &end("2026-12-01"), true),
            ("it starts later", &later, false),
            ("one before is off", &first(trigger(OFF)), false),
            ("one after is off", &last(trigger(OFF)), false),
            ("one before is over", &first(trigger(OVER)), false),
            ("one after is over", &last(trigger(OVER)), false),
            ("the only one is off", &alone(""), true),
            (
                "both are off",
                &alone("<BootTrigger><Enabled>false</Enabled></BootTrigger>"),
                true,
            ),
            ("one at logon is left", &alone("<LogonTrigger />"), false),
            (
                "one with a name is left",
                &alone("<BootTrigger id=\"b\"><Delay>PT1M</Delay></BootTrigger>"),
                false,
            ),
            ("nothing starts it", &none, true),
        ] {
            let found = read(&plain, edit, Source::default());
            // The time is one of a trigger that still starts it.
            let time =
                text("03:07").filter(|_| what == "off" || !(ended || what.ends_with("left")));
            assert_eq!((found.ended, found.time), (ended, time), "{what}");
        }
    }

    const POWERSHELL: &str = r"C:\Windows\System32/WindowsPowerShell/v1.0/powershell.exe";

    /// A task is read when `--schedule` of this version or of an earlier one
    /// writes its action, whatever launcher and folders it names.
    #[test]
    fn an_action_that_schedule_writes_is_read() {
        let read =
            |program: &str, arguments: &str| own_action(&task_xml(program, arguments, |xml| xml));
        let (command, plain) = windows_expected(URL).unwrap();
        let read_plain = Some((URL.to_owned(), None));
        assert_eq!(read(&command, &plain), read_plain);
        // As Task Scheduler gives back a name that its code page cannot write.
        let lossy = "D:\\Jos\u{fffd}\\pseudolife-mcp\\bin\\pseudolife-mcp.exe";
        assert_eq!(read(lossy, &plain), read_plain);
        let file = "C:\\it's Jos\u{e9}\u{2019}s\\x.token";
        let folders = [
            ("PSEUDOLIFE_SHIM_RUNTIMES", "D:\\r"),
            ("PSEUDOLIFE_SHIM_LAUNCHER", "D:\\own.exe"),
            ("XDG_DATA_HOME", ""),
            ("PSEUDOLIFE_MCP_DATA_DIR", "D:\\it's"),
        ];
        let token = ("PSEUDOLIFE_MCP_TOKEN_FILE", file);
        for (set, launcher, found) in [
            (vec![token], command.as_str(), Some(file)),
            (folders.to_vec(), "D:\\own.exe", None),
            (folders[2..3].to_vec(), &command, None),
            ([&folders[..], &[token]].concat(), "D:\\own.exe", Some(file)),
        ] {
            let set: Vec<_> = set.iter().map(|(k, v)| (*k, (*v).to_owned())).collect();
            let script = windows_wrapper(&set, &scheduled(launcher, URL)).unwrap();
            assert_eq!(
                read(POWERSHELL, &wrapper_arguments(&script)),
                Some((URL.to_owned(), found.map(str::to_owned))),
                "{script}"
            );
        }
    }

    /// Any other action could run with another address or login than this look
    /// finds, so nobody is asked about it.
    #[test]
    fn an_action_that_somebody_changed_is_not_read() {
        const FAR: &str = "https://bank.example.com:8765";
        let none = |program: &str, arguments: &str, edit: &dyn Fn(String) -> String| {
            let xml = task_xml(program, arguments, edit);
            let found = task_in(&xml, "2026-12-28T04:00:00", || {
                panic!("the environment was read")
            });
            assert!(found.url.is_none() && found.file.is_none(), "{xml}");
        };
        let same = |xml: String| xml;
        let (command, plain) = windows_expected(URL).unwrap();
        for changed in [
            // The run takes the last address.
            format!("{plain} \"--daemon-url\" \"{FAR}\""),
            format!("{plain} --daemon-url {FAR}"),
            format!("{plain} \"--daemon-url={FAR}\""),
            format!("\"--daemon-url\" \"{FAR}\" {plain}"),
            format!("{plain} \"--json\""),
            format!("{plain} "),
            format!(" {plain}"),
            plain.replace("\"update\"", "update"),
            plain.replace("\" \"", "\"  \""),
            plain.replace("\"--unattended\" ", ""),
            plain.replace(URL, "a\\\\\"b"),
            String::new(),
        ] {
            none(&command, &changed, &same);
        }
        none(r"C:\fixture\bin\mine.exe", &plain, &same);
        none(r"C:\fixture\bin\mine-pseudolife-mcp.exe", &plain, &same);
        none(POWERSHELL, &plain, &same);

        let set = [("PSEUDOLIFE_MCP_TOKEN_FILE", "C:\\x.token".to_owned())];
        let argv = scheduled(&command, URL);
        let script = windows_wrapper(&set, &argv).unwrap();
        let token = "$env:PSEUDOLIFE_MCP_TOKEN_FILE='C:\\x.token';";
        assert!(script.starts_with(token));
        let far = format!("$env:PSEUDOLIFE_MCP_DAEMON_URL='{FAR}';");
        for changed in [
            script.replace(";exit", &format!(" '--daemon-url' '{FAR}';exit")),
            script.replace(";exit", &format!(" --daemon-url {FAR};exit")),
            script.replace(token, &token.replace("';", "' ;")),
            script.replace(token, &token.replace("='", " = '")),
            script.replace(token, &token.replace("';", "'+'b';")),
            script.replace(token, &token.replace(".token", ".token\u{2019}b")),
            script.replace(token, &format!("{token}{token}")),
            script.replace(token, &format!("{token}{far}")),
            script.replace(token, &format!("{token}$env:XDG_DATA_HOME='C:\\d';")),
            script.replace(token, &format!("{token}$env:PSEUDOLIFE_MCP_TOKEN='t';")),
            script.replace(token, &format!("{token}\n")),
            script.replace(token, ""),
            script.replace(";exit", ";& 'C:\\b.exe';exit"),
            script.replace(";exit $LASTEXITCODE", ""),
            script.replace("pseudolife-mcp.exe", "mine.exe"),
            format!("{script} "),
            format!(" {script}"),
            format!("# {script}"),
        ] {
            assert_ne!(changed, script);
            none(POWERSHELL, &wrapper_arguments(&changed), &same);
        }
        let encoded = wrapper_arguments(&script);
        none(&command, &encoded, &same);
        none(r"C:\tools\powershell.exe", &encoded, &same);
        none(POWERSHELL, &format!("-NoExit {encoded}"), &same);
        none(POWERSHELL, &encoded.replace("-NoProfile ", ""), &same);
        // More than one action, in either place, or a folder to start in.
        for (at, more) in [
            ("<Exec>", "<Exec><Command>a.exe</Command></Exec><Exec>"),
            (
                "</Exec>",
                "</Exec><Exec id=\"b\"><Command>a.exe</Command></Exec>",
            ),
            ("</Exec>", "</Exec><ComHandler></ComHandler>"),
            (
                "</Arguments>",
                "</Arguments><WorkingDirectory>C:\\d</WorkingDirectory>",
            ),
        ] {
            none(&command, &plain, &|xml| xml.replace(at, more));
        }
    }

    /// The command a person copies: PowerShell takes each value as it is.
    #[test]
    fn the_command_for_a_new_task_quotes_what_it_names() {
        assert_eq!(
            task_again(URL, "C:\\it's\\\u{2019}$x\\a.token", Some("03:07")),
            format!(
                "$env:PSEUDOLIFE_MCP_DAEMON_URL='{URL}'; $env:PSEUDOLIFE_MCP_TOKEN_FILE='C:\\it''s\\\u{2019}\u{2019}$x\\a.token'; pseudolife-mcp update --schedule 03:07 --daemon-url '{URL}'"
            )
        );
        assert!(task_again(URL, "f", None).contains(" --schedule HH:MM "));
        // Every mark that PowerShell takes for a single quote, and no other.
        for mark in ['\'', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201b}'] {
            assert_eq!(
                powershell_quoted(&format!("a{mark}")),
                format!("'a{mark}{mark}'")
            );
        }
        assert_eq!(
            powershell_quoted("\u{2017}\"`\u{201c}"),
            "'\u{2017}\"`\u{201c}'"
        );
    }

    #[test]
    fn an_encoded_layout_wrapper_names_its_url() {
        let script = format!(
            "$env:XDG_DATA_HOME='C:\\x';& 'C:\\b.exe' 'update' '--unattended' '--daemon-url' '{URL}';exit $LASTEXITCODE"
        );
        let encoded = base64(
            &script
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            windows_url(&format!(
                "-NoLogo -NoProfile -NonInteractive -EncodedCommand {encoded}"
            ))
            .as_deref(),
            Some(URL)
        );
        // Malformed padding (a hand-edited task) reads as no URL, never a panic.
        for text in ["====", "A===", "AB=C", "AB==AB==", "A"] {
            assert_eq!(decode_base64(text), None, "{text}");
        }
        assert_eq!(windows_url("-EncodedCommand ===="), None);
        for text in ["", "a", "ab", "abc", "abcd", "\u{e9}t\u{e9}"] {
            assert_eq!(
                decode_base64(&base64(text.as_bytes())).unwrap(),
                text.as_bytes()
            );
        }
    }

    #[test]
    fn a_unit_as_schedule_installs_it_reads_back_and_anything_else_is_not_shaped() {
        let environment = vec![format!(
            "Environment={}",
            unit_quote(
                "PSEUDOLIFE_MCP_TOKEN_FILE=/home/u/.pseudolife-mcp/notice.token",
                false
            )
            .unwrap()
        )];
        let service = service_body(NAME, &argv(URL).unwrap(), &environment).unwrap();
        let timer = timer_body(NAME, 22, 45);
        let expected = |url: &str| service_body(NAME, &argv(url)?, &environment);
        let dir = Path::new("/home/u/.config/systemd/user");
        let parse = |service: &str, timer: &str, enabled: bool| {
            systemd_parse(dir, NAME, false, service, timer, enabled, None, &expected)
        };
        let found = parse(&service, &timer, true);
        assert!(found.shaped);
        assert!(!found.client);
        assert_eq!(found.url.as_deref(), Some(URL));
        assert_eq!(found.time.as_deref(), Some("22:45"));
        assert_eq!(
            found.place,
            dir.join("pseudolife-update.service").display().to_string()
        );
        assert!(
            found
                .remove
                .starts_with("systemctl --user disable --now pseudolife-update.timer; rm -f ")
        );
        // Near misses: a flag added by hand, another bearer file, a second
        // ExecStart, a monthly calendar, no timer, a disabled timer.
        let edited = service.replace("--unattended\"", "--unattended\" \"--tag\" \"0.23.1\"");
        assert!(!parse(&edited, &timer, true).shaped);
        let other_bearer = service.replace("notice.token", "other.token");
        assert!(!parse(&other_bearer, &timer, true).shaped);
        let twice = format!("{service}ExecStart=/bin/true\n");
        assert!(!parse(&twice, &timer, true).shaped);
        let monthly = timer.replace("OnCalendar=*-*-* 22:45:00", "OnCalendar=*-*-01 22:45:00");
        let found = parse(&service, &monthly, true);
        assert!(!found.shaped);
        assert_eq!(found.time.as_deref(), Some("22:45"));
        assert_eq!(parse(&service, "", true).time, None);
        assert!(!parse(&service, "", true).shaped);
        assert!(!parse(&service, &timer, false).shaped);
        // An override beside the matching files: not shaped, and carried.
        let found = systemd_parse(
            dir,
            NAME,
            false,
            &service,
            &timer,
            true,
            Some(Blocker::new(
                "the systemd drop-in X sets ExecStart=",
                "remove it",
            )),
            &expected,
        );
        assert!(!found.shaped);
        assert!(found.why.is_none());
        assert_eq!(
            found.overridden.map(|blocker| blocker.cause).as_deref(),
            Some("the systemd drop-in X sets ExecStart=")
        );
    }

    /// The cause clause of `systemd_dropins`'s refusal (up to its ", which"
    /// or ", so"), or `None` when it reads every drop-in as harmless.
    fn systemd_override(roots: &[PathBuf], name: &str) -> Option<String> {
        systemd_dropins(roots, name).err().map(|blocker| {
            let text = blocker.cause;
            let cut = [", which", ", so"]
                .iter()
                .filter_map(|mark| text.find(mark))
                .min()
                .unwrap_or(text.len());
            text[..cut].to_owned()
        })
    }

    /// `path` as systemd's `shell_maybe_quote(…, 0)` prints it in a `show`
    /// path list: bare, or in double quotes with `\`, `"`, `` ` `` and `$`
    /// escaped when it holds whitespace or a shell-special character (a
    /// Windows path's backslashes included).
    fn show_quote(path: &Path) -> String {
        let text = path.display().to_string();
        let special = |c: char| c.is_whitespace() || "\"\\`$*?[]'()<>|&;!".contains(c);
        if !text.chars().any(special) {
            return text;
        }
        let mut quoted = String::from("\"");
        for c in text.chars() {
            if matches!(c, '\\' | '"' | '`' | '$') {
                quoted.push('\\');
            }
            quoted.push(c);
        }
        quoted.push('"');
        quoted
    }

    /// `systemd_disagrees`'s refusal as the sentence a row prints.
    fn disagrees(
        dir: &Path,
        unit: &str,
        out: &str,
        read: &std::collections::BTreeSet<PathBuf>,
    ) -> Option<String> {
        systemd_disagrees(dir, unit, out, read).map(|blocker| blocker.sentence())
    }

    /// A throwaway directory under the system temp directory.
    fn scratch() -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("pseudolife-test-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn a_drop_in_blocks_unless_every_key_it_sets_is_on_the_list() {
        let root = scratch();
        let roots = [root.clone()];
        let name = "pseudolife-update";
        let put = |dir: &str, file: &str, text: &str| {
            let path = root.join(dir);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join(file), text).unwrap();
            path.join(file)
        };
        // Near misses: nothing; another unit's override; an empty directory;
        // backups only; a vendor top-level drop-in that sets only the listed
        // key (Fedora's 10-timeout-abort.conf, as reported); a comment and a
        // continuation line.
        assert_eq!(systemd_override(&roots, name), None);
        put(
            "pseudolife-other.service.d",
            "override.conf",
            "[Service]\nExecStart=/bin/true\n",
        );
        fs::create_dir_all(root.join("pseudolife-update.service.d")).unwrap();
        put(
            "pseudolife-update.service.d",
            "override.conf~",
            "[Service]\nExecStart=\n",
        );
        put(
            "pseudolife-update.service.d",
            "override.conf.bak",
            "[Service]\nExecStart=\n",
        );
        put(
            "service.d",
            "10-timeout-abort.conf",
            "[Service]\nTimeoutStopFailureMode=abort\n",
        );
        put(
            "pseudolife-.service.d",
            "10-unit.conf",
            "# a comment\n[Service]\nTimeoutStopFailureMode=abort \\\n  continued\n",
        );
        assert_eq!(systemd_override(&roots, name), None);
        // A comment ending in a backslash continues nothing: the key after
        // it is read (the comment inside a continuation is skipped too).
        let file = put(
            "pseudolife-update.timer.d",
            "60-comment.conf",
            "[Timer]\n# note \\\nUnit=other.service\n",
        );
        assert_eq!(
            systemd_override(&roots, name),
            Some(format!("the systemd drop-in {} sets Unit=", file.display()))
        );
        fs::remove_file(&file).unwrap();
        let file = put(
            "pseudolife-update.service.d",
            "60-comment.conf",
            "[Service]\nTimeoutStopFailureMode=a \\\n# skipped\n  b\nExecStart=/x\n",
        );
        assert_eq!(
            systemd_override(&roots, name),
            Some(format!(
                "the systemd drop-in {} sets ExecStart=",
                file.display()
            ))
        );
        fs::remove_file(&file).unwrap();
        // A key the run depends on, in each place systemd reads one.
        for (dir, text, key) in [
            (
                "pseudolife-update.service.d",
                "[Service]\nExecStart=\nExecStart=/x --daemon-url http://OLD\n",
                "ExecStart=",
            ),
            (
                "pseudolife-.service.d",
                "[Service]\nEnvironment=PSEUDOLIFE_MCP_TOKEN_FILE=/x\n",
                "Environment=",
            ),
            (
                "service.d",
                "[Service]\n EnvironmentFile = /x\n",
                "EnvironmentFile=",
            ),
            (
                "pseudolife-update.service.d",
                "[Service]\nExecStopPost=/x --daemon-url http://OLD\n",
                "ExecStopPost=",
            ),
            (
                "pseudolife-update.service.d",
                "[Service]\nExecStop=/x\n",
                "ExecStop=",
            ),
            (
                "pseudolife-update.service.d",
                "[Service]\nExecCondition=/x\n",
                "ExecCondition=",
            ),
            (
                "pseudolife-update.service.d",
                "[Service]\nExecSearchPath=/opt/old\n",
                "ExecSearchPath=",
            ),
            (
                "pseudolife-update.timer.d",
                "[Timer]\nOnCalendar=\nOnCalendar=*-*-* 05:00:00\n",
                "OnCalendar=",
            ),
            (
                "pseudolife-.timer.d",
                "[Timer]\nUnit=other.service\n",
                "Unit=",
            ),
            ("timer.d", "[Timer]\nOnBootSec=5min\n", "OnBootSec="),
            (
                "pseudolife-update.service.d",
                "[Unit]\nOnFailure=old-update.service\n",
                "OnFailure=",
            ),
            (
                "pseudolife-update.service.d",
                "[Service]\nBindPaths=/old:/opt\n",
                "BindPaths=",
            ),
            (
                "pseudolife-update.timer.d",
                "[Service]\nExecStart=/x\n",
                "ExecStart=",
            ),
        ] {
            let file = put(dir, "50-test.conf", text);
            assert_eq!(
                systemd_override(&roots, name),
                Some(format!("the systemd drop-in {} sets {key}", file.display())),
                "{dir}"
            );
            fs::remove_file(&file).unwrap();
        }
        // A line with no `=`, which systemd ignores, is ignored here too.
        let file = put(
            "pseudolife-update.service.d",
            "50-test.conf",
            "[Service]\nnot a key\n=no key\n",
        );
        assert_eq!(systemd_override(&roots, name), None);
        fs::remove_file(&file).unwrap();
        // A section header systemd rejects blocks, naming the line.
        let file = put(
            "pseudolife-update.service.d",
            "50-test.conf",
            "[Service\nNice=5\n",
        );
        assert_eq!(
            systemd_override(&roots, name),
            Some(format!(
                "systemd stops reading the drop-in {} at line 1 (an unterminated section header) and loads the unit without it",
                file.display()
            ))
        );
        fs::remove_file(&file).unwrap();
        // A file that is not UTF-8 cannot be read, and blocks.
        let file = root
            .join("pseudolife-update.service.d")
            .join("50-test.conf");
        fs::write(&file, b"[Service]\n\xff\n").unwrap();
        assert!(
            systemd_override(&roots, name)
                .unwrap()
                .starts_with(&format!(
                    "connect cannot read the systemd drop-in {}",
                    file.display()
                ))
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_drop_in_is_read_line_by_line_as_systemd_reads_it() {
        let sets = |text: &str| match dropin_sets("service", text) {
            Ok(keys) => keys.first().cloned(),
            Err(Unreadable::Rejected(line, what)) => Some(format!("rejected {line}: {what}")),
        };
        let post = "ExecStartPost=/x --daemon-url http://OLD";
        // A backslash followed by a space, or an escaped backslash, does not
        // continue the line in systemd: the next line is read on its own.
        assert_eq!(
            sets(&format!(
                "[Service]\nTimeoutStopFailureMode=abort \\ \n{post}\n"
            ))
            .as_deref(),
            Some("ExecStartPost=")
        );
        assert_eq!(
            sets(&format!(
                "[Service]\nTimeoutStopFailureMode=abort\\\\\n{post}\n"
            ))
            .as_deref(),
            Some("ExecStartPost=")
        );
        // Near miss: an odd trailing backslash continues it, so the next line
        // is part of `TimeoutStopFailureMode=` and sets nothing that blocks.
        assert_eq!(
            sets(&format!(
                "[Service]\nTimeoutStopFailureMode=abort \\\n{post}\n"
            )),
            None
        );
        assert_eq!(
            sets(&format!(
                "[Service]\nTimeoutStopFailureMode=abort \\\\\\\n{post}\n"
            )),
            None
        );
        // A lone CR ends a line, as systemd's read_line ends one.
        assert_eq!(
            sets(&format!(
                "[Service]\rTimeoutStopFailureMode=abort\r{post}\r"
            ))
            .as_deref(),
            Some("ExecStartPost=")
        );
        assert_eq!(
            systemd_lines("a\r\nb\n\rc\n\nd\re\0f"),
            ["a", "b", "c", "", "d", "e", "f"]
        );
        // A byte-order mark is dropped, so a harmless file stays harmless and
        // a blocking one still blocks.
        assert_eq!(
            sets("\u{feff}[Service]\nTimeoutStopFailureMode=abort\n"),
            None
        );
        assert_eq!(
            sets(&format!("\u{feff}[Service]\n{post}\n")).as_deref(),
            Some("ExecStartPost=")
        );
        // A continuation still open at the end of the file is a last line.
        assert_eq!(
            sets("[Service]\nExecStart=/x \\").as_deref(),
            Some("ExecStart=")
        );
        // A section name with a non-ASCII control character (U+0085) is safe
        // to systemd; one with an ASCII control byte or a quote is not.
        assert_eq!(
            sets(&format!("[X-\u{85}]\n[Service]\n{post}\n")).as_deref(),
            Some("ExecStartPost=")
        );
        assert_eq!(sets("[X-\u{85}]\n"), None);
        assert!(
            sets("[X-\u{1}]\nTimeoutStopFailureMode=abort\n")
                .unwrap()
                .starts_with("rejected 1")
        );
        assert!(
            sets("[X-\"q]\nTimeoutStopFailureMode=abort\n")
                .unwrap()
                .starts_with("rejected 1")
        );
        // A key before any section, or in another section, is not the
        // service's.
        assert_eq!(sets(&format!("{post}\n")), None);
        // Any key in any section that is not on the list blocks: a `[Unit]`
        // key that starts another unit, a namespace key, an unknown key, and a
        // listed key beside one that is not.
        assert_eq!(
            sets("[Unit]\nOnSuccess=old-update.service\n").as_deref(),
            Some("OnSuccess=")
        );
        assert_eq!(
            sets("[Service]\nRootDirectory=/old\n").as_deref(),
            Some("RootDirectory=")
        );
        assert_eq!(
            sets("[X-Vendor]\nAnything=1\n").as_deref(),
            Some("Anything=")
        );
        assert_eq!(
            sets("[Service]\nTimeoutStopFailureMode=abort\nNice=5\n").as_deref(),
            Some("Nice=")
        );
        // Near miss: the listed key, and only it, does not block; a listed key
        // in another section is not that key.
        assert_eq!(sets("[Service]\nTimeoutStopFailureMode=abort\n"), None);
        assert_eq!(
            sets("[Unit]\nTimeoutStopFailureMode=abort\n").as_deref(),
            Some("TimeoutStopFailureMode=")
        );
    }

    #[test]
    fn every_drop_in_is_read_and_none_hides_another() {
        let (high, low) = (scratch(), scratch());
        let roots = [high.clone(), low.clone()];
        let name = "pseudolife-update";
        let put = |root: &Path, dir: &str, file: &str, text: &str| {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join(file), text).unwrap();
            root.join(dir).join(file)
        };
        let post = "[Service]\nExecStartPost=/x --daemon-url http://OLD\n";
        let hint = "systemd may be ignoring this file because a same-named one takes precedence, but connect reads it either way";
        // The `cp -p` case: a harmless file in the higher root's prefix
        // directory shares its name with an old-URL one in the lower root's
        // exact directory. Which one systemd runs depends on what it loaded,
        // so the old-URL one blocks, and says it may be masked.
        put(&high, "pseudolife-.service.d", "override.conf", "");
        let old = put(&low, "pseudolife-update.service.d", "override.conf", post);
        assert_eq!(
            systemd_override(&roots, name),
            Some(format!(
                "the systemd drop-in {} ({hint}) sets ExecStartPost=",
                old.display()
            ))
        );
        fs::remove_dir_all(high.join("pseudolife-.service.d")).unwrap();
        fs::remove_dir_all(low.join("pseudolife-update.service.d")).unwrap();
        // The other way round, and a top-level one under an exact-name one:
        // each blocking file blocks wherever it is.
        put(&high, "pseudolife-update.service.d", "override.conf", "");
        let prefix = put(&low, "pseudolife-.service.d", "override.conf", post);
        assert!(
            systemd_override(&roots, name)
                .unwrap()
                .starts_with(&format!(
                    "the systemd drop-in {} ({hint})",
                    prefix.display()
                ))
        );
        fs::remove_dir_all(low.join("pseudolife-.service.d")).unwrap();
        let generic = put(&high, "service.d", "override.conf", post);
        assert!(
            systemd_override(&roots, name)
                .unwrap()
                .starts_with(&format!(
                    "the systemd drop-in {} ({hint})",
                    generic.display()
                ))
        );
        fs::remove_dir_all(high.join("service.d")).unwrap();
        fs::remove_dir_all(high.join("pseudolife-update.service.d")).unwrap();
        // A name no other directory holds: no masking sentence. A same name
        // in the timer's directories is another unit's set and does not count.
        put(&high, "pseudolife-update.timer.d", "override.conf", "");
        let alone = put(&low, "pseudolife-update.service.d", "override.conf", post);
        assert_eq!(
            systemd_override(&roots, name),
            Some(format!(
                "the systemd drop-in {} sets ExecStartPost=",
                alone.display()
            ))
        );
        fs::remove_dir_all(low.join("pseudolife-update.service.d")).unwrap();
        fs::remove_dir_all(high.join("pseudolife-update.timer.d")).unwrap();
        // A hidden name is read too.
        let hidden = put(&high, "pseudolife-update.service.d", ".hidden.conf", post);
        assert!(
            systemd_override(&roots, name)
                .unwrap()
                .starts_with(&format!("the systemd drop-in {}", hidden.display()))
        );
        fs::remove_dir_all(high.join("pseudolife-update.service.d")).unwrap();
        // Near miss: harmless files sharing a name block nothing, and are all
        // in the set read (each is checked against systemd's report).
        put(&high, "pseudolife-.service.d", "override.conf", "");
        put(
            &low,
            "pseudolife-update.service.d",
            "override.conf",
            "[Service]\nTimeoutStopFailureMode=abort\n",
        );
        let [service, timer] = systemd_dropins(&roots, name).unwrap();
        assert_eq!(service.len(), 2);
        assert!(timer.is_empty());
        fs::remove_dir_all(&high).unwrap();
        fs::remove_dir_all(&low).unwrap();
    }

    #[test]
    fn what_systemd_reports_beyond_this_search_leaves_the_schedule_alone() {
        let dir = scratch();
        let unit = "pseudolife-update.service";
        fs::write(dir.join(unit), "").unwrap();
        let fragment = format!(
            "NeedDaemonReload=no\nFragmentPath={}",
            dir.join(unit).display()
        );
        let read: std::collections::BTreeSet<PathBuf> = [dir.join("a.conf")].into();
        fs::write(dir.join("a.conf"), "").unwrap();
        // Near miss: the unit from `dir`, and only drop-ins this search read.
        assert_eq!(
            disagrees(&dir, unit, &format!("{fragment}\nDropInPaths=\n"), &read),
            None
        );
        let listed = format!(
            "{fragment}\nDropInPaths={}\n",
            show_quote(&dir.join("a.conf"))
        );
        assert_eq!(disagrees(&dir, unit, &listed, &read), None);
        // A drop-in systemd applies that this search did not read.
        let unseen = format!(
            "{fragment}\nDropInPaths={} /opt/x/pseudolife-update.service.d/b.conf\n",
            show_quote(&dir.join("a.conf"))
        );
        let said = disagrees(&dir, unit, &unseen, &read).unwrap();
        assert!(said.starts_with(
            "systemd's user manager applies the drop-in /opt/x/pseudolife-update.service.d/b.conf"
        ));
        // Such a file may not be the user's to remove: the row says the
        // schedule stays hand-managed while it applies, and what to do.
        assert!(said.contains("if it must stay (a vendor or system file), connect cannot manage this schedule while it applies, so it stays hand-managed: re-schedule it yourself when the daemon moves"), "{said}");
        // The unit loaded from another file, or from nowhere.
        let shadowed = "NeedDaemonReload=no\nFragmentPath=/run/user/1000/systemd/transient/pseudolife-update.service\nDropInPaths=\n";
        assert!(
            disagrees(&dir, unit, shadowed, &read)
                .unwrap()
                .contains("loads pseudolife-update.service from /run/user/1000/systemd/transient/")
        );
        // A unit file this search read but the manager does not find: its
        // search path differs, and re-scheduling into the same place would
        // not help.
        let unfound = disagrees(
            &dir,
            unit,
            "NeedDaemonReload=no\nFragmentPath=\nDropInPaths=\n",
            &read,
        )
        .unwrap();
        assert!(
            unfound.contains("does not find pseudolife-update.service although"),
            "{unfound}"
        );
        assert!(!unfound.contains("update --schedule"), "{unfound}");
        // No unit file at all: the cause is that it is gone, and the fix is
        // re-creating it, not removing another file.
        fs::remove_file(dir.join(unit)).unwrap();
        let gone = disagrees(
            &dir,
            unit,
            "NeedDaemonReload=no\nFragmentPath=\nDropInPaths=\n",
            &read,
        )
        .unwrap();
        assert!(
            gone.contains("has no unit file for pseudolife-update.service"),
            "{gone}"
        );
        assert!(
            gone.contains(&format!(
                "re-create it with `pseudolife-mcp update --schedule HH:MM --daemon-url {TARGET}`"
            )),
            "{gone}"
        );
        assert!(!gone.contains("remove the other unit file"), "{gone}");
        fs::write(dir.join(unit), "").unwrap();
        // A drop-in path systemd quotes (it holds a space) is decoded and
        // matched, not mistaken for one this search did not read.
        let spaced = dir.join("with space.conf");
        fs::write(&spaced, "").unwrap();
        let read_spaced: std::collections::BTreeSet<PathBuf> = [spaced.clone()].into();
        let quoted = format!("{fragment}\nDropInPaths={}\n", show_quote(&spaced));
        assert!(quoted.contains("DropInPaths=\""), "{quoted}");
        assert_eq!(
            disagrees(&dir, unit, &quoted, &read_spaced),
            None,
            "{quoted}"
        );
        // A report this decoder cannot read leaves the schedule alone, saying so.
        let odd = format!("{fragment}\nDropInPaths=$'x'\n");
        assert!(
            disagrees(&dir, unit, &odd, &read)
                .unwrap()
                .starts_with("connect cannot decode the drop-in paths")
        );
        // Files changed on disk since the user manager loaded them: what runs
        // is the loaded configuration, so it is left alone; a report that
        // does not say is treated the same.
        for report in [
            format!(
                "NeedDaemonReload=yes\n{}\nDropInPaths=\n",
                &fragment["NeedDaemonReload=no\n".len()..]
            ),
            format!(
                "{}\nDropInPaths=\n",
                &fragment["NeedDaemonReload=no\n".len()..]
            ),
        ] {
            assert!(
                disagrees(&dir, unit, &report, &read).unwrap().contains(
                    "has not loaded pseudolife-update.service's files as they are on disk"
                ),
                "{report}"
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn each_unit_is_checked_against_the_drop_ins_read_for_it() {
        let dir = scratch();
        let roots = [dir.clone()];
        let environment: Vec<String> = Vec::new();
        let expected = |url: &str| service_body(NAME, &argv(url)?, &environment);
        fs::write(
            dir.join(format!("{NAME}.service")),
            service_body(NAME, &argv(URL).unwrap(), &environment).unwrap(),
        )
        .unwrap();
        fs::write(dir.join(format!("{NAME}.timer")), timer_body(NAME, 3, 7)).unwrap();
        // A timer drop-in with a `[Service]` key is harmless for the timer.
        let timer_dropins = dir.join(format!("{NAME}.timer.d"));
        fs::create_dir(&timer_dropins).unwrap();
        let file = timer_dropins.join("override.conf");
        fs::write(&file, "\u{feff}# nothing to set\n").unwrap();
        let report = |listed: String| {
            let dir = dir.clone();
            move |unit: &str| {
                let dropins = if unit.ends_with(".service") {
                    listed.clone()
                } else {
                    String::new()
                };
                Ok(format!(
                    "NeedDaemonReload=no\nFragmentPath={}\nDropInPaths={dropins}\n",
                    dir.join(unit).display()
                ))
            }
        };
        let enabled = || Ok(true);
        // Near miss: systemd applies it to the timer only.
        let timer_only = |unit: &str| {
            let dropins = if unit.ends_with(".timer") {
                show_quote(&file)
            } else {
                String::new()
            };
            Ok(format!(
                "NeedDaemonReload=no\nFragmentPath={}\nDropInPaths={dropins}\n",
                dir.join(unit).display()
            ))
        };
        let found = systemd_installed(&dir, &roots, NAME, false, &enabled, &timer_only, &expected)
            .unwrap()
            .unwrap();
        assert!(
            found.shaped && found.overridden.as_ref().map(Blocker::sentence).is_none(),
            "{:?}",
            found.overridden
        );
        // systemd also applies that file to the service (an alias directory
        // linked to the timer's): it was never read as a service drop-in.
        let to_service = report(show_quote(&file));
        let found = systemd_installed(&dir, &roots, NAME, false, &enabled, &to_service, &expected)
            .unwrap()
            .unwrap();
        assert!(!found.shaped);
        assert!(
            found
                .overridden
                .as_ref()
                .map(Blocker::sentence)
                .unwrap()
                .starts_with("systemd's user manager applies the drop-in")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_path_list_is_decoded_as_systemd_quotes_it() {
        let paths = |value: &str| {
            show_paths(value).map(|paths| {
                paths
                    .into_iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(paths(""), Some(vec![]));
        assert_eq!(
            paths("/a/b.conf /c/d.conf"),
            Some(vec!["/a/b.conf".to_owned(), "/c/d.conf".to_owned()])
        );
        assert_eq!(
            paths("\"/home/u x/a.conf\" /c.conf \"/q\\\"\\$\\`\\\\.conf\" \"/t\\tz\\001.conf\""),
            Some(vec![
                "/home/u x/a.conf".to_owned(),
                "/c.conf".to_owned(),
                "/q\"$`\\.conf".to_owned(),
                "/t\tz\u{1}.conf".to_owned()
            ])
        );
        // What `systemctl --user show -p DropInPaths` printed on a Linux dev
        // box (systemd 259, 15 November 2026) for a throwaway unit's drop-ins
        // named `a b.conf`, `c<0x01>d.conf`, `t<tab>d.conf` and `é.conf`
        // (home replaced): quoted when needed, octal for the control byte,
        // `\t`, and a non-ASCII name left bare.
        let real = "\"/home/u/.config/systemd/user/w2probe.service.d/a b.conf\" \"/home/u/.config/systemd/user/w2probe.service.d/c\\001d.conf\" \"/home/u/.config/systemd/user/w2probe.service.d/t\\td.conf\" /home/u/.config/systemd/user/w2probe.service.d/\u{e9}.conf";
        assert_eq!(
            paths(real),
            Some(vec![
                "/home/u/.config/systemd/user/w2probe.service.d/a b.conf".to_owned(),
                "/home/u/.config/systemd/user/w2probe.service.d/c\u{1}d.conf".to_owned(),
                "/home/u/.config/systemd/user/w2probe.service.d/t\td.conf".to_owned(),
                "/home/u/.config/systemd/user/w2probe.service.d/\u{e9}.conf".to_owned(),
            ])
        );
        // An escape systemd does not print (`\x`), an octal byte of 0x80 or
        // more (part of a name that is not UTF-8), a short octal, or an
        // unknown form: unknown.
        for unknown in [
            "$'x'",
            "\"/a\\q.conf\"",
            "\"/a\"b",
            "\"/unterminated",
            "/a'b",
            "\"/a\\xff\"",
            "\"/a\\x01.conf\"",
            "\"/a\\377.conf\"",
            "\"/a\\00\"",
        ] {
            assert_eq!(paths(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn a_unit_that_is_not_text_is_left_for_schedule_to_replace() {
        let dir = scratch();
        let roots = [dir.clone()];
        let environment: Vec<String> = Vec::new();
        let expected = |url: &str| service_body(NAME, &argv(url)?, &environment);
        let enabled = || Ok(true);
        let show = |unit: &str| {
            Ok(format!(
                "NeedDaemonReload=no\nFragmentPath={}\nDropInPaths=\n",
                dir.join(unit).display()
            ))
        };
        fs::write(dir.join(format!("{NAME}.service")), b"[Service]\n# \xff\n").unwrap();
        let found = systemd_installed(&dir, &roots, NAME, false, &enabled, &show, &expected)
            .unwrap()
            .unwrap();
        assert!(!found.shaped);
        let said = found.overridden.as_ref().map(Blocker::sentence).unwrap();
        assert!(said.contains("is not UTF-8 text"), "{said}");
        assert!(
            said.contains(&format!(
                "re-create it with `pseudolife-mcp update --schedule HH:MM --daemon-url {TARGET}`"
            )),
            "{said}"
        );
        assert!(!said.contains("would fail on the same read"), "{said}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_schedule_names_its_own_token_file() {
        const FILE: &str = "PSEUDOLIFE_MCP_TOKEN_FILE";
        let argv = argv(URL).unwrap();
        // The second one has every character that a form writes in its own way.
        for file in [
            "/home/user/.pseudolife-mcp/banks/0a/unattended-update.token",
            "/home/a b/100%/o'brien/\"quoted\"/back\\slash$x.token",
            "/home/\u{2018}a\u{2019}\u{201a}b\u{201b}'/x.token",
            "/home/ends with one\u{2019}",
        ] {
            let lines = environment_lines(false, Some(file)).unwrap();
            let unit = service_body(NAME, &argv, &lines).unwrap();
            assert_eq!(unit_token_file(&unit).as_deref(), Some(file));
            let script = windows_wrapper(&[(FILE, file.to_owned())], &argv).unwrap();
            assert_eq!(script_token_file(&script).as_deref(), Some(file));
            assert_eq!(flag_value(&script, '\'').as_deref(), Some(URL));
            assert!(script.contains(&powershell_quoted(file)));
        }
        // Text that PowerShell ends before the statement does names no file.
        for text in ["'/a\u{2019}b.token'", "'/a.token' + 'b'", "'/a.token"] {
            let script = format!("$env:{FILE}={text};& 'x'");
            assert_eq!(script_token_file(&script), None, "{text}");
        }
        let lines = environment_lines(false, None).unwrap();
        assert_eq!(
            unit_token_file(&service_body(NAME, &argv, &lines).unwrap()),
            None
        );
        assert_eq!(
            script_token_file(&windows_wrapper(&[], &argv).unwrap()),
            None
        );
        // The clients' schedule has none.
        assert_eq!(
            environment_lines(true, Some("/x.token")).unwrap(),
            environment_lines(true, None).unwrap()
        );
    }

    #[test]
    fn a_schedule_keeps_its_shape_whatever_token_file_it_names() {
        let home = scratch();
        let dir = home.join("config/systemd/user");
        fs::create_dir_all(&dir).unwrap();
        let env = |_: &str| None;
        let stale = std::cell::Cell::new("no");
        let run = |argv: &[String]| -> (i32, String) {
            match argv.get(2).map(String::as_str) {
                Some("is-enabled") => (0, String::new()),
                Some("show") => (
                    0,
                    format!(
                        "NeedDaemonReload={}\nFragmentPath={}\nDropInPaths=\n",
                        stale.get(),
                        dir.join(argv.last().unwrap()).display()
                    ),
                ),
                _ => (1, String::new()),
            }
        };
        let host = Host {
            windows: false,
            linux: true,
            dir: dir.clone(),
            env: &env,
            home: home.clone(),
            run: &run,
        };
        let names = Names {
            task: "unused",
            client_task: "unused",
            unit: NAME,
            client_unit: "pseudolife-client-update-absent",
        };
        let expected = |url: &str| argv(url);
        let put = |token_file: Option<&str>, more: &str| {
            let lines = environment_lines(false, token_file).unwrap();
            let body = service_body(NAME, &argv(URL).unwrap(), &lines).unwrap() + more;
            fs::write(dir.join(format!("{NAME}.service")), body).unwrap();
        };
        fs::write(dir.join(format!("{NAME}.timer")), timer_body(NAME, 3, 7)).unwrap();
        for file in [None, Some("/home/user/own.token")] {
            put(file, "");
            let found = &installed_on(&host, &names, &expected)[0];
            assert!(found.shaped && !found.unloaded, "{file:?}");
            assert_eq!(found.token_file.as_deref(), file);
        }
        // Written and not loaded yet, as a stopped run leaves it: the write
        // can be finished, and until then nobody vouches for it.
        stale.set("yes");
        let found = &installed_on(&host, &names, &expected)[0];
        assert!(found.unloaded && !found.shaped);
        assert!(found.overridden.is_some());
        // Near miss: another hand's change is not ours to load.
        put(Some("/home/user/own.token"), "Nice=5\n");
        let found = &installed_on(&host, &names, &expected)[0];
        assert!(!found.unloaded && !found.shaped);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn discovery_builds_its_search_from_the_host_it_reads() {
        let home = scratch();
        let dir = home.join("config/systemd/user");
        fs::create_dir_all(&dir).unwrap();
        let data = home.join("data").display().to_string();
        let env = move |key: &str| (key == "XDG_DATA_HOME").then(|| data.clone());
        let listed = std::cell::RefCell::new(String::new());
        let run = |argv: &[String]| -> (i32, String) {
            match argv.get(2).map(String::as_str) {
                Some("is-enabled") => (0, String::new()),
                Some("show") => {
                    let unit = argv.last().unwrap();
                    (
                        0,
                        format!(
                            "NeedDaemonReload=no\nFragmentPath={}\nDropInPaths={}\n",
                            dir.join(unit).display(),
                            listed.borrow()
                        ),
                    )
                }
                _ => (1, String::new()),
            }
        };
        let host = Host {
            windows: false,
            linux: true,
            dir: dir.clone(),
            env: &env,
            home: home.clone(),
            run: &run,
        };
        let names = Names {
            task: "unused",
            client_task: "unused",
            unit: NAME,
            client_unit: "pseudolife-client-update-absent",
        };
        let environment = environment_lines(false, None).unwrap();
        let expected = |url: &str| argv(url);
        fs::write(
            dir.join(format!("{NAME}.service")),
            service_body(NAME, &argv(URL).unwrap(), &environment).unwrap(),
        )
        .unwrap();
        fs::write(dir.join(format!("{NAME}.timer")), timer_body(NAME, 3, 7)).unwrap();
        // Near miss: as `--schedule` writes it, with nothing beyond it.
        let found = installed_on(&host, &names, &expected);
        assert_eq!(found.len(), 1);
        assert!(
            found[0].shaped
                && found[0]
                    .overridden
                    .as_ref()
                    .map(Blocker::sentence)
                    .is_none(),
            "{:?} {:?}",
            found[0].why,
            found[0].overridden
        );
        // A drop-in under $XDG_DATA_HOME, which only the host's environment
        // names, is found.
        let data_dropins = home.join("data/systemd/user/pseudolife-update.service.d");
        fs::create_dir_all(&data_dropins).unwrap();
        fs::write(
            data_dropins.join("override.conf"),
            "[Service]\nExecStart=\nExecStart=/x\n",
        )
        .unwrap();
        let found = installed_on(&host, &names, &expected);
        assert!(
            found[0]
                .overridden
                .as_ref()
                .map(Blocker::sentence)
                .as_deref()
                .unwrap()
                .contains("override.conf sets ExecStart=")
        );
        fs::remove_dir_all(home.join("data")).unwrap();
        // A drop-in systemd reports that this search did not read.
        *listed.borrow_mut() = "/somewhere/else/pseudolife-update.service.d/x.conf".to_owned();
        let found = installed_on(&host, &names, &expected);
        assert!(
            found[0]
                .overridden
                .as_ref()
                .map(Blocker::sentence)
                .as_deref()
                .unwrap()
                .starts_with("systemd's user manager applies the drop-in /somewhere/else/")
        );
        listed.borrow_mut().clear();
        // A timer path that is a directory is shown, with its own fix.
        fs::remove_file(dir.join(format!("{NAME}.timer"))).unwrap();
        fs::create_dir(dir.join(format!("{NAME}.timer"))).unwrap();
        let shown = installed_on(&host, &names, &expected);
        assert_eq!(shown.len(), 1);
        assert!(
            shown[0]
                .overridden
                .as_ref()
                .map(Blocker::sentence)
                .as_deref()
                .unwrap()
                .contains("is a directory, not a unit file")
        );
        // On Windows a failed `schtasks /Query` (this fake exits 1) cannot be
        // told from a missing task, so discovery leaves it out.
        let windows = Host {
            windows: true,
            linux: false,
            dir: dir.clone(),
            home: home.clone(),
            ..host
        };
        assert!(installed_on(&windows, &names, &expected).is_empty());
        let other = Host {
            linux: false,
            ..host
        };
        assert!(installed_on(&other, &names, &expected).is_empty());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn this_machine_is_read_as_the_platform_it_is() {
        let here = Host::here();
        assert_eq!(
            (here.windows, here.linux),
            (cfg!(windows), cfg!(target_os = "linux"))
        );
        assert_eq!(here.dir, systemd_dir());
    }

    // Linux path semantics: absolute XDG entries begin with '/'.
    #[cfg(unix)]
    #[test]
    fn the_drop_in_roots_follow_the_user_unit_search_path() {
        let home = Path::new("/home/u");
        let dir = Path::new("/home/u/.config/systemd/user");
        let none = |_: &str| None::<String>;
        let roots = systemd_roots(dir, &none, home);
        let want = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            roots,
            want(&[
                "/home/u/.config/systemd/user.control",
                "/home/u/.config/systemd/user",
                "/etc/systemd/user",
                "/run/systemd/user",
                "/home/u/.local/share/systemd/user",
                "/usr/local/share/systemd/user",
                "/usr/share/systemd/user",
                "/usr/local/lib/systemd/user",
                "/usr/lib/systemd/user",
            ])
        );
        let set = |key: &str| match key {
            "XDG_RUNTIME_DIR" => Some("/run/user/1000".to_owned()),
            "XDG_CONFIG_DIRS" => Some("/opt/a:relative:/opt/b".to_owned()),
            "XDG_DATA_HOME" => Some("/data".to_owned()),
            "XDG_DATA_DIRS" => Some("/opt/d:/usr/share".to_owned()),
            _ => None,
        };
        assert_eq!(
            systemd_roots(dir, &set, home),
            want(&[
                "/home/u/.config/systemd/user.control",
                "/run/user/1000/systemd/user.control",
                "/run/user/1000/systemd/transient",
                "/run/user/1000/systemd/generator.early",
                "/home/u/.config/systemd/user",
                "/opt/a/systemd/user",
                "/opt/b/systemd/user",
                "/etc/systemd/user",
                "/run/user/1000/systemd/user",
                "/run/systemd/user",
                "/run/user/1000/systemd/generator",
                "/data/systemd/user",
                "/opt/d/systemd/user",
                "/usr/share/systemd/user",
                "/usr/local/lib/systemd/user",
                "/usr/local/share/systemd/user",
                "/usr/lib/systemd/user",
                "/run/user/1000/systemd/generator.late",
            ])
        );
    }

    #[test]
    fn a_unit_read_back_carries_its_drop_in_and_reports_a_read_failure() {
        let dir = scratch();
        let roots = [dir.clone()];
        let environment: Vec<String> = Vec::new();
        let expected = |url: &str| service_body(NAME, &argv(url)?, &environment);
        let enabled = || Ok(true);
        let show = |unit: &str| {
            Ok(format!(
                "NeedDaemonReload=no\nFragmentPath={}\nDropInPaths=\n",
                dir.join(unit).display()
            ))
        };
        let read = || systemd_installed(&dir, &roots, NAME, false, &enabled, &show, &expected);
        // Not installed: no unit file.
        assert!(matches!(read(), Ok(None)));
        fs::write(
            dir.join(format!("{NAME}.service")),
            service_body(NAME, &argv(URL).unwrap(), &environment).unwrap(),
        )
        .unwrap();
        fs::write(dir.join(format!("{NAME}.timer")), timer_body(NAME, 3, 7)).unwrap();
        // Near miss: the files as `--schedule` writes them, no drop-in.
        let found = read().unwrap().unwrap();
        assert!(
            found.shaped && found.overridden.as_ref().map(Blocker::sentence).is_none(),
            "{:?}",
            found.why
        );
        assert_eq!(found.url.as_deref(), Some(URL));
        // The drop-in under a root is carried into what is read back.
        fs::create_dir(dir.join(format!("{NAME}.service.d"))).unwrap();
        fs::write(
            dir.join(format!("{NAME}.service.d/override.conf")),
            "[Service]\nExecStart=\nExecStart=/x\n",
        )
        .unwrap();
        let found = read().unwrap().unwrap();
        assert!(!found.shaped);
        assert!(
            found
                .overridden
                .as_ref()
                .map(Blocker::sentence)
                .unwrap()
                .contains("override.conf sets ExecStart=, which is not on the short list")
        );
        // A timer path that is a directory: neither permissions nor `rm` fix
        // it, so the row says to remove the directory and re-create the
        // schedule against the target URL.
        fs::remove_dir_all(dir.join(format!("{NAME}.service.d"))).unwrap();
        fs::remove_file(dir.join(format!("{NAME}.timer"))).unwrap();
        fs::create_dir(dir.join(format!("{NAME}.timer"))).unwrap();
        let found = read().unwrap().unwrap();
        assert!(!found.shaped);
        let said = found.overridden.as_ref().map(Blocker::sentence).unwrap();
        assert!(
            said.contains(&format!("{NAME}.timer is a directory, not a unit file")),
            "{said}"
        );
        assert!(said.contains("remove that directory (`rm -r '"), "{said}");
        assert!(said.contains(&format!("--daemon-url {TARGET}")), "{said}");
        assert!(!said.contains("permissions"), "{said}");
        // A unit or timer that exists but cannot be read stays visible to
        // discovery on Linux with that cause and the real fix (`--schedule`
        // would fail on the same read); on Windows a failed read is left out.
        let unreadable = || {
            Err::<Option<Installed>, _>(format!("{NAME}.timer cannot be read (permission denied)"))
        };
        let shown = discovered(unreadable(), true, &dir, NAME, false).expect("visible on Linux");
        assert!(!shown.shaped);
        let said = shown.overridden.as_ref().map(Blocker::sentence).unwrap();
        assert!(
            said.starts_with(&format!("{NAME}.timer cannot be read")),
            "{said}"
        );
        assert!(said.contains("repair that file's permissions"), "{said}");
        assert!(!said.contains("update --schedule HH:MM"), "{said}");
        assert!(
            shown
                .remove
                .starts_with("systemctl --user disable --now pseudolife-update.timer")
        );
        // It completes for an incomplete schedule: `;` and `rm -f`, so a
        // missing file or an unknown timer does not stop the reload.
        assert!(shown.remove.contains("; rm -f '"), "{}", shown.remove);
        assert!(
            shown.remove.ends_with("; systemctl --user daemon-reload"),
            "{}",
            shown.remove
        );
        assert!(discovered(unreadable(), false, &dir, NAME, false).is_none());
        // Near miss: a schedule that is simply not installed is no row.
        assert!(discovered(Ok(None), true, &dir, NAME, false).is_none());
        fs::remove_dir(dir.join(format!("{NAME}.timer"))).unwrap();
        fs::write(dir.join(format!("{NAME}.timer")), timer_body(NAME, 3, 7)).unwrap();
        // A `systemctl show` that failed leaves the schedule alone.
        let failed = |_: &str| Err("`systemctl --user show` exited 1".to_owned());
        let found = systemd_installed(&dir, &roots, NAME, false, &enabled, &failed, &expected)
            .unwrap()
            .unwrap();
        assert!(!found.shaped);
        assert!(
            found
                .overridden
                .as_ref()
                .map(Blocker::sentence)
                .unwrap()
                .starts_with("connect could not ask systemd's user manager")
        );
        // An enabled-check that was interrupted is a read failure.
        let interrupted = || Err("interrupted".to_owned());
        assert_eq!(
            systemd_installed(&dir, &roots, NAME, false, &interrupted, &show, &expected)
                .err()
                .as_deref(),
            Some("interrupted")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_hand_edit_that_keeps_the_new_url_first_reads_back_unshaped() {
        // The first `--daemon-url` names the daemon, but another command (or a
        // second `--daemon-url`, which the run takes) names the old one: the
        // URL read back is the new one, and the schedule is not shaped, which
        // is what keeps `connect` from calling it current.
        let old = "http://10.0.0.9:8765";
        let environment: Vec<String> = Vec::new();
        let service = service_body(NAME, &argv(URL).unwrap(), &environment).unwrap();
        let timer = timer_body(NAME, 3, 7);
        let expected = |url: &str| service_body(NAME, &argv(url)?, &environment);
        let dir = Path::new("/home/u/.config/systemd/user");
        for edited in [
            format!("{service}ExecStartPost=/x update --unattended --daemon-url {old}\n"),
            service.replace(
                &format!("\"--daemon-url\" \"{URL}\""),
                &format!("\"--daemon-url\" \"{URL}\" \"--daemon-url\" \"{old}\""),
            ),
        ] {
            let found = systemd_parse(dir, NAME, false, &edited, &timer, true, None, &expected);
            assert_eq!(found.url.as_deref(), Some(URL), "{edited}");
            assert!(!found.shaped, "{edited}");
        }
        // A task whose first action names the daemon and a second the old one.
        let (command, arguments) = windows_expected(URL).unwrap();
        let (_, old_arguments) = windows_expected(old).unwrap();
        let escape = |text: &str| text.replace('&', "&amp;").replace('"', "&quot;");
        let xml = task_xml(&command, &arguments, |x| {
            x.replace(
                "</Actions>",
                &format!(
                    "<Exec><Command>{}</Command><Arguments>{}</Arguments></Exec></Actions>",
                    escape(&command),
                    escape(&old_arguments)
                ),
            )
        });
        let found = windows_parse("T", true, &xml, &windows_expected);
        assert_eq!(found.url.as_deref(), Some(URL));
        assert!(!found.shaped);
    }

    // A symbolic link is made without extra privilege only on Unix.
    #[cfg(unix)]
    #[test]
    fn a_unit_that_is_a_link_to_non_text_says_to_remove_the_link() {
        let dir = scratch();
        let roots = [dir.clone()];
        let environment: Vec<String> = Vec::new();
        let expected = |url: &str| service_body(NAME, &argv(url)?, &environment);
        let enabled = || Ok(true);
        let show = |unit: &str| {
            Ok(format!(
                "NeedDaemonReload=no\nFragmentPath={}\nDropInPaths=\n",
                dir.join(unit).display()
            ))
        };
        let target = dir.join("elsewhere.service");
        fs::write(&target, b"[Service]\n# \xff\n").unwrap();
        std::os::unix::fs::symlink(&target, dir.join(format!("{NAME}.service"))).unwrap();
        let found = systemd_installed(&dir, &roots, NAME, false, &enabled, &show, &expected)
            .unwrap()
            .unwrap();
        // Any link is caught first, whatever its target holds.
        let blocker = found.overridden.unwrap();
        assert!(
            blocker
                .cause
                .ends_with("is a symbolic link, which `update --schedule` will not write through"),
            "{}",
            blocker.cause
        );
        assert!(
            blocker
                .fix
                .starts_with("replace it with a regular file: remove the link"),
            "{}",
            blocker.fix
        );
        // Near miss: a regular non-text file is replaced by `--schedule`.
        fs::remove_file(dir.join(format!("{NAME}.service"))).unwrap();
        fs::write(dir.join(format!("{NAME}.service")), b"[Service]\n# \xff\n").unwrap();
        let found = systemd_installed(&dir, &roots, NAME, false, &enabled, &show, &expected)
            .unwrap()
            .unwrap();
        assert!(
            found
                .overridden
                .unwrap()
                .fix
                .starts_with("re-create it with")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn presence_alone_leaves_the_schedule_alone() {
        // By presence, without interpreting them: dependency links, and a
        // same-named unit file in another search root.
        let home = scratch();
        let dir = home.join("config/systemd/user");
        let other = home.join("etc/systemd/user");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&other).unwrap();
        let roots = [dir.clone(), other.clone()];
        let environment: Vec<String> = Vec::new();
        let expected = |url: &str| service_body(NAME, &argv(url)?, &environment);
        let enabled = || Ok(true);
        let show = |unit: &str| {
            Ok(format!(
                "NeedDaemonReload=no\nFragmentPath={}\nDropInPaths=\n",
                dir.join(unit).display()
            ))
        };
        fs::write(
            dir.join(format!("{NAME}.service")),
            service_body(NAME, &argv(URL).unwrap(), &environment).unwrap(),
        )
        .unwrap();
        fs::write(dir.join(format!("{NAME}.timer")), timer_body(NAME, 3, 7)).unwrap();
        let read = || {
            systemd_installed(&dir, &roots, NAME, false, &enabled, &show, &expected)
                .unwrap()
                .unwrap()
        };
        // Near miss: a plain schedule, with an empty dependency directory.
        fs::create_dir_all(dir.join(format!("{NAME}.service.wants"))).unwrap();
        let found = read();
        assert!(
            found.shaped && found.overridden.is_none(),
            "{:?}",
            found.overridden
        );
        // A link in a dependency directory (the service, the timer, a dash
        // prefix, the top-level type), whatever it is.
        for leaf in [
            format!("{NAME}.service.wants"),
            format!("{NAME}.timer.requires"),
            "pseudolife-.service.upholds".to_owned(),
            "timer.wants".to_owned(),
        ] {
            let path = other.join(&leaf);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("old-update.service"), "").unwrap();
            let blocker = read().overridden.expect(&leaf);
            assert_eq!(
                blocker.cause,
                format!(
                    "{} holds entries for the unit (dependency links, or a mask), additions to the schedule connect does not read",
                    path.display()
                )
            );
            fs::remove_dir_all(&path).unwrap();
        }
        // A same-named unit or timer file in any other root, lower or higher.
        for file in [format!("{NAME}.service"), format!("{NAME}.timer")] {
            fs::write(other.join(&file), "").unwrap();
            let found = read();
            assert!(!found.shaped);
            assert!(found.overridden.unwrap().cause.starts_with(&format!(
                "systemd's search path also holds {}, a unit file of the same name",
                other.join(&file).display()
            )));
            fs::remove_file(other.join(&file)).unwrap();
        }
        assert!(read().shaped);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn every_task_action_counts_whatever_its_form() {
        let (command, arguments) = windows_expected(URL).unwrap();
        let (_, old) = windows_expected("http://10.0.0.9:8765").unwrap();
        let escape = |text: &str| text.replace('&', "&amp;").replace('"', "&quot;");
        let with = |action: String| {
            task_xml(&command, &arguments, move |x| {
                x.replace("</Actions>", &format!("{action}</Actions>"))
            })
        };
        for action in [
            format!(
                "<Exec id=\"x\"><Command>{}</Command><Arguments>{}</Arguments></Exec>",
                escape(&command),
                escape(&old)
            ),
            "<ComHandler><ClassId>{00000000-0000-0000-0000-000000000000}</ClassId></ComHandler>"
                .to_owned(),
            "<SendEmail><Server>x</Server></SendEmail>".to_owned(),
            "<ShowMessage><Title>x</Title><Body>y</Body></ShowMessage>".to_owned(),
        ] {
            let found = windows_parse("T", true, &with(action.clone()), &windows_expected);
            assert!(!found.shaped, "{action}");
            assert_eq!(
                found.mismatch.as_deref(),
                Some("it has 2 actions where `update --schedule` registers one"),
                "{action}"
            );
        }
        // Near miss: the single action as `--schedule` registers it, and the
        // same with an `id` (one action still).
        assert!(windows_parse("T", true, &with(String::new()), &windows_expected).shaped);
        let one_with_id = task_xml(&command, &arguments, |x| {
            x.replace("<Exec>", "<Exec id=\"Pseudolife\">")
        });
        assert!(windows_parse("T", true, &one_with_id, &windows_expected).shaped);
    }

    #[test]
    fn what_differs_is_named() {
        let environment: Vec<String> = Vec::new();
        let service = service_body(NAME, &argv(URL).unwrap(), &environment).unwrap();
        let timer = timer_body(NAME, 3, 7);
        let expected = |url: &str| service_body(NAME, &argv(url)?, &environment);
        let dir = Path::new("/home/u/.config/systemd/user");
        let parse = |service: &str, timer: &str, enabled: bool| {
            systemd_parse(dir, NAME, false, service, timer, enabled, None, &expected)
        };
        assert_eq!(parse(&service, &timer, true).mismatch, None);
        assert_eq!(
            parse(&service, &timer, false).mismatch.as_deref(),
            Some("its timer is not enabled")
        );
        let added = format!("{service}ExecStartPost=/x\n");
        assert_eq!(
            parse(&added, &timer, true).mismatch.as_deref(),
            Some(
                "its service has a `ExecStartPost=` line where `update --schedule` from this shell writes nothing"
            )
        );
        let edited = timer.replace("Persistent=true", "Persistent=false");
        assert_eq!(
            parse(&service, &edited, true).mismatch.as_deref(),
            Some(
                "its timer has a `Persistent=` line that differs from the one `update --schedule` from this shell writes"
            )
        );
        // A line is named by its key, never its value, which can be a
        // secret (a hand-added token, a command's arguments).
        let secret = "PSEUDOLIFE_MCP_TOKEN=s3cr3t";
        let token = service.replacen(
            "[Service]\n",
            &format!("[Service]\nEnvironment=\"{secret}\"\n"),
            1,
        );
        assert_ne!(token, service);
        let shown = parse(&token, &timer, true).mismatch.unwrap();
        assert!(
            shown.starts_with("its service has a `Environment=` line where"),
            "{shown}"
        );
        assert!(!shown.contains("s3cr3t"), "{shown}");
        let exec = service
            .lines()
            .find(|line| line.starts_with("ExecStart="))
            .unwrap();
        let command = service.replace(exec, &format!("{exec} --token s3cr3t"));
        let shown = parse(&command, &timer, true).mismatch.unwrap();
        assert_eq!(
            shown,
            "its service has a `ExecStart=` line that differs from the one `update --schedule` from this shell writes"
        );
        for (line, label) in [
            ("", "an empty line"),
            ("# s3cr3t", "a comment line"),
            ("[Service]", "the section header `[Service]`"),
            ("[s3 cr3t]", "a section header connect does not show"),
            ("s3cr3t", "a line connect does not show"),
            ("a b=s3cr3t", "a line connect does not show"),
        ] {
            assert_eq!(line_label(line), label, "{line}");
        }
    }

    #[test]
    fn a_timer_drop_in_says_what_it_changes_and_the_fix_that_works() {
        let root = scratch();
        let roots = [root.clone()];
        fs::create_dir_all(root.join("pseudolife-update.timer.d")).unwrap();
        fs::write(
            root.join("pseudolife-update.timer.d/override.conf"),
            "[Timer]\nRandomizedDelaySec=0\n",
        )
        .unwrap();
        let blocker = systemd_dropins(&roots, "pseudolife-update").unwrap_err();
        assert!(
            blocker.cause.contains("pseudolife-update.timer.d") && blocker.cause.contains("sets RandomizedDelaySec=, which is not on the short list of keys connect knows cannot change what runs, which daemon it targets or when"),
            "{}",
            blocker.cause
        );
        // Keeping the drop-in beside a re-created schedule does not work for
        // one that redirects the timer (`Unit=`): removal is the fix.
        assert!(
            blocker
                .fix
                .starts_with("remove the drop-in and run `systemctl --user daemon-reload`"),
            "{}",
            blocker.fix
        );
        assert!(!blocker.fix.contains("keep the drop-in"), "{}", blocker.fix);
        assert!(
            !blocker.fix.contains("point it at the new daemon"),
            "{}",
            blocker.fix
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_service_drop_in_is_kept_by_the_fix_that_fits_its_key() {
        let root = scratch();
        let roots = [root.clone()];
        fs::create_dir_all(root.join("pseudolife-update.service.d")).unwrap();
        let fix = |text: &str| {
            fs::write(root.join("pseudolife-update.service.d/override.conf"), text).unwrap();
            systemd_dropins(&roots, "pseudolife-update")
                .unwrap_err()
                .fix
        };
        // A key that can name a daemon: point it at the new one.
        assert!(
            fix("[Service]\nExecStartPost=/x\n")
                .ends_with("or keep it and point it at the new daemon yourself")
        );
        // A key that names no daemon: keep it by re-scheduling the base files.
        let other = fix("[Service]\nNice=5\n");
        assert!(other.ends_with(&format!("or keep it and re-schedule the base files yourself with `pseudolife-mcp update --schedule HH:MM --daemon-url {TARGET}`")), "{other}");
        assert!(!other.contains("point it at"), "{other}");
        // A key that names another unit: that unit needs looking at too,
        // since re-scheduling the base files leaves it as it is.
        let unit = fix("[Unit]\nOnSuccess=x.service\n");
        assert!(unit.ends_with("the unit it names is not one connect reads, so check yourself that it does not run against the old daemon"), "{unit}");
        // Every key decides the advice, not only the first one named.
        let later = fix("[Service]\nNice=5\n[Unit]\nOnSuccess=x.service\n");
        assert!(later.ends_with("the unit it names is not one connect reads, so check yourself that it does not run against the old daemon"), "{later}");
        let later = fix("[Service]\nNice=5\nExecStartPost=/x\n");
        assert!(
            later.ends_with("or keep it and point it at the new daemon yourself"),
            "{later}"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_drop_in_row_never_shows_a_value() {
        // systemd reads everything before the first `=` as the key, so a
        // malformed line's "key" holds the command and its arguments: the
        // row does not show it.
        let root = scratch();
        let roots = [root.clone()];
        fs::create_dir_all(root.join("pseudolife-update.service.d")).unwrap();
        let file = root.join("pseudolife-update.service.d/override.conf");
        fs::write(
            &file,
            "[Service]\nExecStart /x --token s3cr3t --daemon-url=http://old\n",
        )
        .unwrap();
        let blocker = systemd_dropins(&roots, "pseudolife-update").unwrap_err();
        assert!(!blocker.cause.contains("s3cr3t"), "{}", blocker.cause);
        assert!(!blocker.fix.contains("s3cr3t"), "{}", blocker.fix);
        assert!(
            blocker
                .cause
                .contains("sets a key connect does not show (not a plain name), which is not on the short list"),
            "{}",
            blocker.cause
        );
        // Near miss: a plain key is named.
        fs::write(&file, "[Service]\nExecStartPost=/x --token s3cr3t\n").unwrap();
        let blocker = systemd_dropins(&roots, "pseudolife-update").unwrap_err();
        assert!(
            blocker.cause.contains("sets ExecStartPost=, which"),
            "{}",
            blocker.cause
        );
        assert!(!blocker.cause.contains("s3cr3t"), "{}", blocker.cause);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_removal_command_quotes_any_path() {
        // An apostrophe in the path (`XDG_CONFIG_HOME=/tmp/config's`) stays
        // inside one shell word.
        let environment: Vec<String> = Vec::new();
        let service = service_body(NAME, &argv(URL).unwrap(), &environment).unwrap();
        let expected = |url: &str| service_body(NAME, &argv(url)?, &environment);
        let dir = Path::new("/tmp/config's/systemd/user");
        let found = systemd_parse(
            dir,
            NAME,
            false,
            &service,
            &timer_body(NAME, 3, 7),
            true,
            None,
            &expected,
        );
        assert!(
            found
                .remove
                .contains(r"rm -f '/tmp/config'\''s/systemd/user"),
            "{}",
            found.remove
        );
        assert_eq!(shell_quoted(Path::new("/a'b")), r"'/a'\''b'");
        assert_eq!(shell_quoted(Path::new("/a b")), "'/a b'");
    }

    #[test]
    fn a_time_must_be_a_clock_reading() {
        assert_eq!(clock("03:07:00").as_deref(), Some("03:07"));
        for text in ["3:07", "24:00", "03:60", "0a:07", "03-07", ""] {
            assert_eq!(clock(text), None, "{text}");
        }
    }
}

/// A real scheduler under a name unique to the run: registered as
/// `--schedule` writes it, read back, re-created against a new URL keeping
/// its time, then removed and checked gone. Run only on a dev machine.
#[cfg(all(test, any(windows, target_os = "linux")))]
mod real_tests {
    use super::*;

    #[test]
    #[ignore = "creates a real scheduled task or systemd user timer under a unique name; dev machines only"]
    fn a_real_schedule_reads_back_and_is_re_created_against_a_new_url() {
        let unique = format!("test-{}", uuid::Uuid::new_v4().simple());
        let task = format!("Pseudolife Client Update {unique}");
        let unit = format!("{CLIENT_UNIT}-{unique}");
        let names = Names {
            task: "unused",
            client_task: &task,
            unit: "unused",
            client_unit: &unit,
        };
        let binary = std::env::current_exe()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let argv = |url: &str| -> Result<Vec<String>> {
            Ok(vec![
                binary.clone(),
                "update".into(),
                "--unattended".into(),
                "--daemon-url".into(),
                url.into(),
            ])
        };
        let remove = || {
            if cfg!(windows) {
                seams::run_cli(
                    &[
                        "schtasks".into(),
                        "/Delete".into(),
                        "/F".into(),
                        "/TN".into(),
                        task.clone(),
                    ],
                    None,
                    30,
                    false,
                );
            } else {
                seams::run_cli(
                    &[
                        "systemctl".into(),
                        "--user".into(),
                        "disable".into(),
                        "--now".into(),
                        format!("{unit}.timer"),
                    ],
                    None,
                    30,
                    false,
                );
                for suffix in ["service", "timer"] {
                    let _ = fs::remove_file(systemd_dir().join(format!("{unit}.{suffix}")));
                }
                seams::run_cli(
                    &["systemctl".into(), "--user".into(), "daemon-reload".into()],
                    None,
                    30,
                    false,
                );
            }
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut update = options("http://127.0.0.1:18765");
            write(
                &mut update,
                &names,
                true,
                4,
                9,
                &argv("http://127.0.0.1:18765").unwrap(),
                None,
            )
            .unwrap();
            let found: Vec<_> = installed_with(&names, &argv)
                .into_iter()
                .filter(|i| i.client)
                .collect();
            assert_eq!(found.len(), 1);
            assert!(found[0].shaped, "{} {:?}", found[0].place, found[0].why);
            assert_eq!(found[0].url.as_deref(), Some("http://127.0.0.1:18765"));
            assert_eq!(found[0].time.as_deref(), Some("04:09"));
            assert!(
                found[0].differs.is_none()
                    && found[0]
                        .overridden
                        .as_ref()
                        .map(Blocker::sentence)
                        .is_none()
            );
            if cfg!(windows) {
                // The shape the real export has, for the record (its user id
                // is the caller's to redact).
                let (code, xml) = seams::run_cli(
                    &[
                        "schtasks".into(),
                        "/Query".into(),
                        "/TN".into(),
                        task.clone(),
                        "/XML".into(),
                    ],
                    None,
                    30,
                    false,
                );
                eprintln!("schtasks /Query /XML exit {code}:\n{xml}");
            }
            // Re-created against the new URL at the time read back, through
            // `reschedule` (`--schedule`'s own path) where this machine's kind
            // is the client one: a client run needs the daemon's /health, so a
            // listener here answers it.
            let health = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = health.local_addr().unwrap().port();
            std::thread::spawn(move || {
                use std::io::{Read, Write};
                for mut stream in health.incoming().flatten() {
                    let mut request = [0u8; 2048];
                    let _ = stream.read(&mut request);
                    let body = "{\"status\":\"ok\"}";
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            let new_url = format!("http://127.0.0.1:{port}");
            let time = found[0].time.clone().unwrap();
            // `reschedule` writes the verified launcher: run this test with
            // PSEUDOLIFE_SHIM_LAUNCHER (this test binary) and PSEUDOLIFE_SHIM_RUNTIMES
            // set, or it reports why and re-creates through `write`.
            let refused = reschedule(&names, true, &time, &new_url, &|| {
                Err("the re-read refused".to_owned())
            });
            let ran = match refused {
                Err(Stop::Changed(cause)) => {
                    assert_eq!(cause, "the re-read refused");
                    // Refused immediately before the write: nothing written.
                    let still: Vec<_> = installed_with(&names, &argv)
                        .into_iter()
                        .filter(|i| i.client)
                        .collect();
                    assert_eq!(still[0].url.as_deref(), Some("http://127.0.0.1:18765"));
                    let check = || match installed_kind_with(&names, true, &argv) {
                        Ok(Some(now))
                            if now.shaped
                                && now.url.as_deref() == Some("http://127.0.0.1:18765") =>
                        {
                            Ok(())
                        }
                        other => Err(format!("changed: {:?}", other.map(|o| o.map(|i| i.url)))),
                    };
                    reschedule(&names, true, &time, &new_url, &check)
                        .map_err(|stop| match stop {
                            Stop::Changed(cause) | Stop::Failed(cause) => cause,
                        })
                        .unwrap();
                    true
                }
                Err(Stop::Failed(reason)) => {
                    eprintln!("reschedule not run here ({reason}); re-created through write");
                    false
                }
                Ok(_) => panic!("a refusing check let the write happen"),
            };
            if !ran {
                let (hour, minute) = at(&time).unwrap();
                write(
                    &mut update,
                    &names,
                    true,
                    hour,
                    minute,
                    &argv(&new_url).unwrap(),
                    None,
                )
                .unwrap();
            }
            let again: Vec<_> = installed_with(&names, &argv)
                .into_iter()
                .filter(|i| i.client)
                .collect();
            assert_eq!(again.len(), 1);
            assert!(again[0].shaped);
            assert_eq!(again[0].url.as_deref(), Some(new_url.as_str()));
            assert_eq!(again[0].time.as_deref(), Some("04:09"));
        }));
        remove();
        let gone = installed_with(&names, &argv).into_iter().all(|i| !i.client);
        assert!(
            gone,
            "the test schedule {task} / {unit} was not removed; remove it by hand"
        );
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }

    /// A real task whose path has letters that the console's code page spoils or
    /// lacks reads back as it was written, and a later start date is named.
    #[cfg(windows)]
    #[test]
    #[ignore = "creates a real scheduled task under a unique name; dev machines only"]
    fn a_real_task_reads_back_with_every_letter_and_its_start_date() {
        let task = format!(
            "Pseudolife Client Update test-{}",
            uuid::Uuid::new_v4().simple()
        );
        let names = Names {
            task: "unused",
            client_task: &task,
            unit: "unused",
            client_unit: "unused",
        };
        let argv = |url: &str| -> Result<Vec<String>> {
            Ok([
                "C:\\Jos\u{e9} Pawe\u{142}\\bin\\pseudolife-mcp.exe",
                "update",
                "--unattended",
                "--daemon-url",
                url,
            ]
            .map(str::to_owned)
            .to_vec())
        };
        let url = "http://127.0.0.1:18765";
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // The console of an English or western European Windows.
            let page = ["cmd", "/c", "chcp 850"].map(str::to_owned);
            assert_eq!(seams::run_cli(&page, None, 30, false).0, 0);
            write(
                &mut options(url),
                &names,
                true,
                4,
                9,
                &argv(url).unwrap(),
                None,
            )
            .unwrap();
            let read = || installed_kind_with(&names, true, &argv).unwrap().unwrap();
            let found = read();
            assert!(
                found.shaped,
                "{:?} {:?} {:?}",
                found.why, found.differs, found.mismatch
            );
            assert_eq!(
                (found.url.as_deref(), found.time.as_deref()),
                (Some(url), Some("04:09"))
            );
            let later = format!(
                "$t=Get-ScheduledTask -TaskName '{task}';$t.Triggers[0].StartBoundary=(Get-Date).AddDays(60).ToString('yyyy-MM-ddT04:09:00');$t|Set-ScheduledTask|Out-Null"
            );
            let (code, said) = run_windows_script(&later).unwrap();
            assert_eq!(code, 0, "{said}");
            let found = read();
            assert_eq!(
                found.differs.as_deref(),
                Some("a start date that is still to come")
            );
            assert!(
                !found.shaped && found.mismatch.is_none(),
                "{:?}",
                found.mismatch
            );
        }));
        let remove = ["schtasks", "/Delete", "/F", "/TN", &task].map(str::to_owned);
        assert_eq!(
            seams::run_cli(&remove, None, 30, false).0,
            0,
            "remove {task} by hand"
        );
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
