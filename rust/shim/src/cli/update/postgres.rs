//! Bring the stack's PostgreSQL container in line with the release's Compose
//! definition during a release-mode `pseudolife-mcp update` (issue #2170).
//!
//! Every daemon recreate is `up -d --no-deps <daemon>`, so a release that
//! changes the PostgreSQL service (its image, account, capabilities,
//! healthcheck, mounts or environment) would otherwise never reach a host
//! that only updates. This is the container definition, not the bank's
//! schema: the daemon migrates the schema itself at startup.
//!
//! * [`Update::postgres_plan`] is read-only and runs before anything
//!   changes. It decides whether the container is this update's to touch
//!   (the daemon's Compose project, the `pseudolife-pg` service, created
//!   from packaged Compose files that are still on disk), whether it
//!   differs (Compose's own `com.docker.compose.config-hash` label against
//!   `docker compose config --hash` for the service under the release's
//!   files), whether the files it was created from still render the
//!   definition it runs (so a restore brings back what was running), and
//!   whether the new definition can start on the existing data: the same
//!   volume or bind directory at the same place, the same data directory
//!   (PGDATA), owned by the account the definition runs PostgreSQL as.
//! * [`Update::postgres_pull`] runs before the backup, beside the daemon
//!   image pull: it pulls the release's image and, when the definition
//!   leaves PGDATA to the image, refuses an image whose default differs.
//! * [`Update::postgres_apply`] runs after the backup and the daemon's
//!   rollback tag, before the daemon recreate: it tags the running image for
//!   rollback, writes an overlay that restores it, recreates that one
//!   service and waits until the new container is healthy on the same
//!   cluster. On failure it restores the previous container from the files
//!   it was created from and the rollback tag, and fails the update.
//!
//! * [`Update::postgres_retire`] runs after the update succeeded: it removes
//!   the rollback images older moves left, past `--keep-rollbacks`.
//!
//! Nothing here runs `down`, removes a volume, changes ownership or asks.
use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

pub(crate) const PG_SERVICE: &str = "pseudolife-pg";
/// Seconds Compose gives the old PostgreSQL container to stop before it
/// kills it, for both the recreate and the restore. Unmeasured: Compose's
/// 10 s default can kill a fast shutdown still writing its final checkpoint
/// on a large or busy bank, which costs a crash recovery in the health wait
/// that follows; two minutes is a generous bound, not a measured one.
pub(super) const PG_STOP_TIMEOUT: &str = "120";
/// The label Compose stamps on a container with its service's hash.
pub(crate) const CONFIG_HASH: &str = "com.docker.compose.config-hash";
/// Succeeds only while a running server uses the data directory `$1`: its
/// postmaster.pid names a live process, records `$1` itself as the data
/// directory (a pid alone proves nothing: `/proc/1` always exists in a
/// container), and that process's working directory, where readable, is
/// `$1` (the postmaster runs from its data directory). A `data_directory`
/// setting elsewhere leaves the old control file under `$1` with a stale
/// or no postmaster.pid, so this fails there.
macro_rules! identity_guard {
    () => {
        r#"f="$1/postmaster.pid"; p=$(sed -n 1p "$f" 2>/dev/null) && d=$(sed -n 2p "$f" 2>/dev/null) && [ -n "$p" ] && [ -n "$d" ] && [ -d "/proc/$p" ] && a=$(cd "$1" 2>/dev/null && pwd -P) && b=$(cd "$d" 2>/dev/null && pwd -P) && [ "$a" = "$b" ] && { c=$(readlink "/proc/$p/cwd" 2>/dev/null); [ -z "$c" ] || [ "$c" = "$a" ]; }"#
    };
}
#[cfg(all(test, target_os = "linux"))]
const IDENTITY_GUARD: &str = identity_guard!();
/// Reads the system identifier of the cluster in the data directory `$1`
/// (the server's own `pg_controldata`; PG_MAJOR is set by the image), only
/// when the guard above shows the running server uses that directory.
const IDENTITY: &str = concat!(
    identity_guard!(),
    r#" && exec "/usr/lib/postgresql/$PG_MAJOR/bin/pg_controldata" "$1" | sed -n "s/^Database system identifier: *//p""#
);

/// Prints, as `key=value` lines, what a cluster's on-disk data depends on
/// beyond PostgreSQL's own format: the OS release, the C library and the
/// ICU library the server's collations come from (a text index sorted by
/// one glibc can be corrupt under another), and the PostgreSQL major.
/// `pg_version` is shown, never compared: a minor release keeps all three.
/// Run in the running container and in the release's image (issue #2224).
pub(crate) const IMAGE_FACTS: &str = r#". /etc/os-release 2>/dev/null; echo "os=${ID:-}"; echo "os_version=${VERSION_ID:-}"; echo "libc=$(getconf GNU_LIBC_VERSION 2>/dev/null)"; echo "icu=$(ldd "/usr/lib/postgresql/$PG_MAJOR/bin/postgres" 2>/dev/null | sed -n 's/^[[:space:]]*\(libicuuc\.so\.[0-9][0-9]*\).*/\1/p' | head -n 1)"; echo "pg_major=${PG_MAJOR:-}"; echo "pg_version=${PG_VERSION:-}""#;
/// The facts a move between images must keep, with how a message names them.
const KEPT_FACTS: [(&str, &str); 5] = [
    ("os", "OS"),
    ("os_version", "OS release"),
    ("libc", "C library"),
    ("icu", "ICU library"),
    ("pg_major", "PostgreSQL major"),
];

/// `key=value` lines of [`IMAGE_FACTS`] output; other lines are ignored.
pub(crate) fn parse_facts(out: &str) -> BTreeMap<String, String> {
    out.lines()
        .filter_map(|line| line.trim().split_once('='))
        .filter(|(key, _)| KEPT_FACTS.iter().any(|(k, _)| k == key) || *key == "pg_version")
        .map(|(key, value)| (key.to_owned(), value.trim().to_owned()))
        .collect()
}

/// Why the bank must not move from the running server's image to another,
/// kept in parts so update and the installer can each say what happens next.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FactsDiffer {
    /// The probe did not run on the running container, the image, or both
    /// (a stopped container, an image Docker cannot start): a rerun can cure it.
    Unread { running: bool, image: bool },
    /// The probe ran, but a side does not report these facts: a rerun reads
    /// the same. Each entry: whether it is the image's side, and the facts.
    Partial(Vec<(bool, Vec<&'static str>)>),
    /// These facts differ, as "name new (running: old)".
    Changed(Vec<String>),
}

impl FactsDiffer {
    fn sides(&self, running: &str, image: &str) -> String {
        match self {
            Self::Unread {
                running: true,
                image: true,
            } => format!("{running} or {image}"),
            Self::Unread { running: true, .. } => running.to_owned(),
            _ => image.to_owned(),
        }
    }

    fn partial(parts: &[(bool, Vec<&'static str>)], running: &str, image: &str) -> String {
        parts
            .iter()
            .map(|(is_image, missing)| {
                format!(
                    "{} does not report its {}",
                    if *is_image { image } else { running },
                    missing.join(", ")
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// What release-mode update says: PostgreSQL is left as it is and the
    /// update goes on without it.
    pub(crate) fn update_text(&self, image: &str) -> String {
        let running = format!("the running {PG_CONTAINER} container");
        let release = format!("this release's PostgreSQL image {image}");
        match self {
            Self::Unread { .. } => format!(
                "this update could not read the OS release, C library, ICU library and PostgreSQL major of {}, and it moves the bank to another image only when they match the running server's (their collations decide the order of the bank's text indexes); rerun pseudolife-mcp update once {PG_CONTAINER} is running and Docker can start {image}",
                self.sides(&running, &release)
            ),
            Self::Partial(parts) => format!(
                "{}; update moves the bank to another image only when those match the running server's (their collations decide the order of the bank's text indexes), so PostgreSQL keeps its current container, which this release's daemon runs on; that move is a migration of its own (issue #2225)",
                Self::partial(parts, &running, &release)
            ),
            Self::Changed(changed) => format!(
                "this release's PostgreSQL image {image} has {}; moving the bank there without rebuilding its indexes could corrupt them, so that move is a migration of its own, not part of an update (issue #2225). PostgreSQL keeps its current container, which this release's daemon runs on",
                changed.join(", ")
            ),
        }
    }

    /// What the installer says: it refuses its whole stack step, so
    /// PostgreSQL and the daemon are left as they were (issue #2363).
    pub(crate) fn installer_text(&self, image: &str) -> String {
        let running = format!("the running {PG_CONTAINER} container");
        let built = format!("the PostgreSQL image {image} this checkout defines");
        let left = "PostgreSQL and the daemon were left as they were";
        let migration = "moving the bank there is a migration of its own (issue #2225): check out the release this bank runs on (git checkout v<version>) and rerun the installer";
        match self {
            Self::Unread { .. } => format!(
                "the installer could not read the OS release, C library, ICU library and PostgreSQL major of {}, and it moves the bank to another image only when they match the running server's (their collations decide the order of the bank's text indexes). {left}; rerun the installer once {PG_CONTAINER} is running and Docker can start {image}",
                self.sides(&running, &built)
            ),
            Self::Partial(parts) => format!(
                "{}; the installer moves the bank to another image only when those match the running server's (their collations decide the order of the bank's text indexes). {left}; {migration}",
                Self::partial(parts, &running, &built)
            ),
            Self::Changed(changed) => format!(
                "{built} has {}; moving the bank there without rebuilding its indexes could corrupt them. {left}; {migration}",
                changed.join(", ")
            ),
        }
    }
}

/// Why the bank must not move from the running server's image to the
/// release's, or `None` when every kept fact is read and equal. A fact that
/// is missing or empty on either side refuses: the move is made only when
/// it is known to keep them.
pub(crate) fn facts_verdict(
    running: &BTreeMap<String, String>,
    release: &BTreeMap<String, String>,
) -> Option<FactsDiffer> {
    // An empty map: the probe itself did not run.
    if running.is_empty() || release.is_empty() {
        return Some(FactsDiffer::Unread {
            running: running.is_empty(),
            image: release.is_empty(),
        });
    }
    // The probe ran but a fact is missing: a rerun reads the same, so name it.
    let partial: Vec<(bool, Vec<&'static str>)> = [(false, running), (true, release)]
        .into_iter()
        .filter_map(|(is_image, facts)| {
            let missing: Vec<&'static str> = KEPT_FACTS
                .iter()
                .filter(|(key, _)| facts.get(*key).is_none_or(|v| v.is_empty()))
                .map(|(_, name)| *name)
                .collect();
            (!missing.is_empty()).then_some((is_image, missing))
        })
        .collect();
    if !partial.is_empty() {
        return Some(FactsDiffer::Partial(partial));
    }
    let changed: Vec<String> = KEPT_FACTS
        .iter()
        .filter(|(key, _)| running[*key] != release[*key])
        .map(|(key, name)| format!("{name} {} (running: {})", release[*key], running[*key]))
        .collect();
    (!changed.is_empty()).then_some(FactsDiffer::Changed(changed))
}

/// [`facts_verdict`] in release-mode update's words.
#[cfg(test)]
pub(crate) fn facts_differ(
    running: &BTreeMap<String, String>,
    release: &BTreeMap<String, String>,
    image: &str,
) -> Option<String> {
    facts_verdict(running, release).map(|why| why.update_text(image))
}

/// Why a put-back of the previous PostgreSQL container did not happen.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PutBack {
    pub why: String,
    /// The files it was created from changed: they go back first.
    pub files_changed: bool,
    /// Its `up` exited 0, from a container with this id: a retry only waits.
    pub upped_from: Option<String>,
    /// An interrupt cut it short.
    pub interrupted: bool,
}

/// How a restore of the previous PostgreSQL container went.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Restore {
    /// Why it is not healthy on the same cluster; `None` once it is.
    pub why: Option<String>,
    /// `up` exited 0 on its own, from a container with this id.
    pub upped_from: Option<String>,
    /// An interrupt cut it short.
    pub interrupted: bool,
}

/// What became of PostgreSQL after the daemon was checked on a container
/// this run recreated.
#[derive(Debug, Clone)]
pub(crate) struct Settled {
    /// The daemon reports healthy on the new container, which stays.
    pub kept: bool,
    /// The previous container is back (never with `kept`).
    pub restored: bool,
    /// A clause saying what happened.
    pub outcome: String,
    /// What to do by hand to bring the previous container back: when it was
    /// kept and might be wanted, or when the put-back failed.
    pub by_hand: Option<String>,
    /// An interrupt taken meanwhile: its signal number, 0 for none.
    pub signal: i32,
    /// Kept although the daemon was not confirmed healthy on it: the URL to
    /// check before deciding whether to bring the previous container back.
    pub check: Option<String>,
}

impl Settled {
    /// " PostgreSQL's previous container, if it is wanted back: ..." or
    /// " To bring it back by hand: ...", empty when it is back.
    pub(crate) fn by_hand_line(&self, u: &Update) -> String {
        let back = u.restored(
            "PostgreSQL's previous container back",
            "PostgreSQL back on its previous image",
        );
        match &self.by_hand {
            Some(how) if self.kept && self.check.is_some() => format!(
                " The daemon was not confirmed healthy on it: check that {} answers, and if it does not, bring {back} with:\n      {how}",
                self.check.as_deref().unwrap_or_default()
            ),
            Some(how) if self.kept => {
                format!(
                    " {}, if it is wanted back:\n      {how}",
                    u.restored(
                        "PostgreSQL's previous container",
                        "PostgreSQL on its previous image"
                    )
                )
            }
            Some(how) => format!(" To bring {back} by hand, {how}"),
            None => String::new(),
        }
    }
}

/// What a release update needs to recreate PostgreSQL, decided before
/// anything changes.
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    pub container_id: String,
    pub image_id: String,
    /// The release definition's image reference.
    pub image: String,
    pub user: String,
    pub pgdata: String,
    pub identity: String,
    pub release_args: Vec<String>,
    pub previous_args: Vec<String>,
    /// What both sets of files hashed to when they were checked: they must
    /// still, right before the recreate (a file edited during the backup
    /// would otherwise go unchecked, or make the restore something else).
    pub release_hash: String,
    pub previous_hash: String,
    pub env: Environment,
    /// The definition leaves PGDATA to the image: the pull reads the pulled
    /// image's default before anything changes.
    pub pgdata_from_image: bool,
    /// Recreate even when Compose would keep the container: the installer
    /// moves PostgreSQL only after these steps, also when it cannot tell
    /// whether Compose would replace it (issue #2363).
    pub force_recreate: bool,
}

/// The daemon's Compose context the PostgreSQL step works within.
pub(crate) struct Inputs<'a> {
    pub project: &'a str,
    pub env_files: &'a [PathBuf],
    pub env: &'a Environment,
    /// The verified release Compose bundle (`compose_root()/<target>`).
    pub archive: &'a Path,
}

/// The Python updater (0.23.1 to 0.27.0) kept the files it created
/// PostgreSQL from in `<data dir>/compose/<version>-<12 hex>/`, never
/// rewritten; a container that step recreated is labelled with them.
pub(crate) fn python_versioned_bundle(path: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let name = parent.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let versioned = name.rsplit_once('-').is_some_and(|(version, digest)| {
        plain_release(version)
            && digest.len() == 12
            && digest.bytes().all(|b| b.is_ascii_hexdigit())
    });
    let grandparent = parent.parent();
    versioned
        && (grandparent == Some(data_dir().join("compose").as_path())
            || (grandparent
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                == Some("compose")
                && grandparent
                    .and_then(Path::parent)
                    .and_then(Path::file_name)
                    .and_then(|n| n.to_str())
                    == Some(".pseudolife-mcp")))
}

/// A packaged copy of a shipped Compose file: the release archive's, the
/// installers' checkout `ops/`, or either Python updater layout.
pub(crate) fn packaged(path: &Path) -> bool {
    let shipped = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| release::COMPOSE_FILES.contains(&n));
    shipped && (release::packaged_compose(path) || python_versioned_bundle(path))
}

/// The files to render the release's definition from: the container's own
/// labelled files with every packaged copy of a shipped file replaced, in
/// place, by the release archive's, and the updater's own overlays dropped.
/// Compose lets a later file win, so a stack's override keeps its place
/// after the overlay it follows (an override that pins the PostgreSQL image
/// keeps its pin). A stack with no GHCR overlay yet (an installer's checkout
/// builds its image) gets the archive's straight after the base, ahead of
/// every override.
pub(crate) fn release_files(labelled: &[PathBuf], archive: &Path) -> Vec<PathBuf> {
    const BASE: &str = "docker-compose.yml";
    const GHCR: &str = "docker-compose.ghcr.yml";
    let mut files = Vec::new();
    let mut has_ghcr = false;
    for path in labelled {
        if release::engine_overlay(path) {
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if packaged(path) {
            has_ghcr |= name == GHCR;
            files.push(archive.join(name));
        } else {
            files.push(path.clone());
        }
    }
    if !has_ghcr {
        let at = files
            .iter()
            .position(|p| p == &archive.join(BASE))
            .map_or(0, |i| i + 1);
        files.insert(at, archive.join(GHCR));
    }
    files
}

fn args(
    project: &str,
    working_dir: Option<&str>,
    env_files: &[PathBuf],
    files: &[PathBuf],
) -> Vec<String> {
    let mut args = vec!["-p".to_owned(), project.to_owned()];
    if let Some(directory) = working_dir {
        // Relative paths in a kept override keep their original meaning.
        args.extend(["--project-directory".to_owned(), directory.to_owned()]);
    }
    args.extend(compose_args(files, env_files));
    args
}

/// `docker compose <args> <tail>`, as a line a person can paste.
pub(crate) fn compose_line(args: &[String], tail: &str) -> String {
    format!("docker compose {} {tail}", seams::display(args))
}

/// The service's hash in `docker compose config --hash` output.
fn parse_hash(out: &str) -> Option<String> {
    static LINE: OnceLock<regex::Regex> = OnceLock::new();
    let line = LINE.get_or_init(|| {
        regex::Regex::new(&format!(
            r"(?m)^{}\s+([0-9a-f]{{16,}})\s*$",
            regex::escape(PG_SERVICE)
        ))
        .expect("hash pattern")
    });
    line.captures_iter(out).last().map(|c| c[1].to_owned())
}

pub(crate) fn env_value(env: &Value, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    env.as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find_map(|e| e.strip_prefix(&prefix).map(str::to_owned))
        .filter(|v| !v.is_empty())
}

fn same_directory(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

/// PostgreSQL initialises an empty cluster in a data directory that has
/// none, inside the same volume, while the old directory keeps the old
/// cluster: a different PGDATA is refused before anything changes.
/// `rerun` names what to rerun ([`Update::rerun`]).
pub(crate) fn check_pgdata(wanted: &str, pgdata: &str, source: &str, rerun: &str) -> Result<()> {
    if same_directory(wanted, pgdata) {
        return Ok(());
    }
    Err(UpdateError::usage(format!(
        "this release's {PG_SERVICE} definition runs PostgreSQL on the data directory {wanted} (PGDATA, {source}), but the bank's cluster is in {pgdata}; recreating it would start PostgreSQL on a new, empty cluster. Nothing was changed. Set PGDATA: {pgdata} for {PG_SERVICE} in the stack's override file (or remove the override that moves it), then rerun {rerun}"
    )))
}

/// `{target: (type, source, subpath)}` as Compose renders the service, a
/// named volume by its real name.
fn mounts(rendered: &Value, service: &Value) -> BTreeMap<String, (String, String, String)> {
    let mut planned = BTreeMap::new();
    for volume in service["volumes"].as_array().into_iter().flatten() {
        let (Some(target), Some(kind)) = (volume["target"].as_str(), volume["type"].as_str())
        else {
            continue;
        };
        let source = volume["source"].as_str().unwrap_or("");
        let source = if kind == "volume" {
            rendered["volumes"][source]["name"]
                .as_str()
                .unwrap_or(source)
        } else {
            source
        };
        let subpath = volume["volume"]["subpath"].as_str().unwrap_or("");
        planned.insert(
            target.to_owned(),
            (kind.to_owned(), source.to_owned(), subpath.to_owned()),
        );
    }
    planned
}

/// Every persistent mount the running container has must come back from
/// the same source at the same place: a changed volume name, or a bind from
/// another host directory (a copied cluster keeps its system identifier, so
/// the check after the recreate cannot tell), would start a healthy
/// PostgreSQL on other (or empty) data.
///
/// A volume is compared by name, which inspect reports as Compose created
/// it. A bind is compared Compose against Compose: the release's rendering
/// against the rendering of the files the container was created from, which
/// the plan has checked still hash to its label. Inspect's `Mounts[].Source`
/// is never compared: Docker Desktop can report it translated
/// (`/run/desktop/mnt/host/c/...`), not as Compose spelled it. A volume's
/// subpath, which inspect does not report, is compared Compose against
/// Compose too, and a mount the release adds above or inside a persistent
/// one would hide the bank: both are refused.
/// `rerun` names what to rerun ([`Update::rerun`]).
pub(crate) fn check_mounts(
    running: &Value,
    rendered: &Value,
    previous: &Value,
    rerun: &str,
) -> Result<()> {
    let planned = mounts(rendered, &rendered["services"][PG_SERVICE]);
    let before = mounts(previous, &previous["services"][PG_SERVICE]);
    let mut persistent = Vec::new();
    for mount in running["Mounts"].as_array().into_iter().flatten() {
        let (Some(kind), Some(target)) = (mount["Type"].as_str(), mount["Destination"].as_str())
        else {
            continue;
        };
        let mut source = match kind {
            "volume" => mount["Name"].as_str().unwrap_or("").to_owned(),
            "bind" => mount["Source"].as_str().unwrap_or("").to_owned(),
            _ => continue,
        };
        let anonymous = source.len() == 64
            && source
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if kind == "volume" && anonymous && !planned.contains_key(target) {
            continue; // an image VOLUME the named mount above it covers
        }
        persistent.push(target.to_owned());
        let want = planned.get(target);
        let had = before.get(target);
        if kind == "bind"
            && let Some((had_kind, had_source, _)) = had
            && had_kind == "bind"
        {
            source = had_source.clone(); // the running bind as Compose spells it
        }
        let differs = match want {
            None => true,
            Some((want_kind, want_source, want_subpath)) => {
                want_kind != kind
                    || (kind == "volume"
                        && (want_source != &source
                            || had.is_some_and(|(_, _, had_subpath)| had_subpath != want_subpath)))
                    || (kind == "bind"
                        && had.is_none_or(|(had_kind, had_source, _)| {
                            had_kind != "bind" || had_source != want_source
                        }))
            }
        };
        if differs {
            let got = want.map_or("nothing".to_owned(), |(k, s, sub)| {
                if sub.is_empty() {
                    format!("{k} {s}")
                } else {
                    format!("{k} {s} (subpath {sub})")
                }
            });
            let fix = if kind == "volume" {
                "Check PSEUDOLIFE_BANK_VOLUME in the stack's env file (it must name the bank volume)".to_owned()
            } else {
                format!(
                    "Check the host directory the stack's override files bind at {target} (it must be the one the running container uses)"
                )
            };
            return Err(UpdateError::usage(format!(
                "this release's {PG_SERVICE} definition mounts {got} at {target}, where the running container has {kind} {source}; recreating it would start PostgreSQL on other data. Nothing was changed. {fix}, then rerun {rerun}"
            )));
        }
    }
    let nested = |a: &str, b: &str| {
        let (a, b) = (a.trim_end_matches('/'), b.trim_end_matches('/'));
        a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
    };
    for (target, (kind, source, _)) in &planned {
        if before.contains_key(target) || persistent.iter().any(|p| p == target) {
            continue;
        }
        if let Some(over) = persistent.iter().find(|p| nested(target, p)) {
            return Err(UpdateError::usage(format!(
                "this release's {PG_SERVICE} definition adds {kind} {source} at {target}, over the persistent mount at {over}; recreating it could hide the bank from PostgreSQL. Nothing was changed. Remove that mount from the stack's override files, then rerun {rerun}"
            )));
        }
    }
    Ok(())
}

/// The tag the running image is kept under: the release image's repository
/// and tag, with `suffix`. A digest is not a tag (`repo@sha256:...-suffix`
/// is no reference Docker accepts), so a stack that pins the image by
/// digest, with or without a tag, has it dropped first; a colon inside a
/// registry's `host:port` is not a tag either.
pub(crate) fn rollback_reference(image: &str, suffix: &str) -> String {
    let (repository, tag) = repository_and_tag(image);
    format!("{repository}:{tag}-{suffix}")
}

/// The longest tag Docker accepts.
const MAX_TAG: usize = 128;

/// `image`'s repository and tag without what an earlier rollback tag added:
/// the installer keeps a PostgreSQL that was rolled back on its rollback tag,
/// and a second suffix on that one is longer than Docker accepts.
fn without_rollback(image: &str) -> String {
    let (repository, tag) = repository_and_tag(image);
    let end = ["-pre-update-", "-pre-install-"]
        .iter()
        .filter_map(|mark| tag.find(mark))
        .min()
        .unwrap_or(tag.len());
    format!("{repository}:{}", &tag[..end])
}

fn repository_and_tag(image: &str) -> (&str, &str) {
    let name = image.split('@').next().unwrap_or(image);
    match name.rsplit_once(':') {
        Some((repository, tag)) if !repository.is_empty() && !tag.contains('/') => {
            (repository, tag)
        }
        _ => (name, "latest"),
    }
}

/// Docker said that it has no such image, not that it could not answer.
pub(crate) fn no_such_image(out: &str) -> bool {
    out.to_lowercase().contains("no such image")
}

/// `reference` is a release's own tag in `repository`: `18-0.35.0`, with
/// nothing after the version, and for the daemon's image `0.35.0`. A moving
/// tag (`18`), a rollback tag and any other name are not.
fn release_tag(repository: &str, reference: &str) -> bool {
    let tag = reference
        .strip_prefix(repository)
        .and_then(|rest| rest.strip_prefix(':'));
    if repository == release::RUST_IMAGE {
        return tag.is_some_and(plain_release);
    }
    tag.and_then(|tag| tag.split_once('-'))
        .is_some_and(|(major, version)| {
            !major.is_empty() && major.bytes().all(|b| b.is_ascii_digit()) && plain_release(version)
        })
}

impl Update {
    /// Runs `f` with the container `id` paused and interrupts held (Unix):
    /// the installer's copy of PostgreSQL's container (issue #2363). The
    /// unpause runs as cleanup, so on Unix an interrupt meanwhile cannot skip
    /// it; Windows holds no interrupts here, and the installer's next run
    /// names a container left paused.
    /// `f`'s result and whether the container was unpaused. A pause Docker
    /// reports as failed is refused and never undone: it may have taken
    /// effect, or another installer run may hold the container paused for its
    /// own copy, and a run cannot tell which.
    pub(crate) fn postgres_paused<T>(
        &mut self,
        id: &str,
        f: impl FnOnce(&mut Self) -> T,
    ) -> Result<(T, bool)> {
        #[cfg(unix)]
        let _signals = signals::Guard::new()?;
        if self.docker_call(&["pause", id]).0 != 0 {
            return Err(UpdateError::new(format!(
                "docker pause {PG_CONTAINER} failed or did not answer in time, so the installer made no copy of it and moved nothing; the pause may still have taken effect, or another installer run may hold it paused. If docker ps shows {PG_CONTAINER} as Paused and no other installer run is under way, run docker unpause {PG_CONTAINER}; then rerun the installer."
            )));
        }
        let result = f(self);
        let unpaused = self.postgres_cleanup(|u| u.docker_call(&["unpause", id]).0 == 0);
        Ok((result, unpaused))
    }

    /// One "left as it is" line, in the steps and the report.
    pub(crate) fn postgres_leave(&mut self, why: impl Into<String>) {
        let why = why.into();
        self.step(format!("PostgreSQL container left as it is: {why}"));
        self.report.postgres = Some(json!({"state": "left", "detail": why}));
    }

    pub(crate) fn postgres_hash(&self, args: &[String], env: &Environment) -> Option<String> {
        let mut command = vec!["compose".to_owned()];
        command.extend(args.iter().cloned());
        command.extend(["config".into(), "--hash".into(), PG_SERVICE.into()]);
        let (code, out) = self.command(&command, Some(env), 60, false);
        (code == 0).then(|| parse_hash(&out)).flatten()
    }

    fn postgres_render(&self, args: &[String], env: &Environment, whose: &str) -> Result<Value> {
        let rerun = self.rerun();
        let rendered = engine::compose_config(
            self,
            args,
            env,
            &format!(
                "cannot render {whose} {PG_SERVICE} definition (docker compose config); check the stack's env file and override files, then rerun {rerun}. Nothing was changed"
            ),
        )?;
        if !rendered["services"][PG_SERVICE].is_object() {
            return Err(UpdateError::usage(format!(
                "cannot render {whose} {PG_SERVICE} definition (docker compose config names no such service); check the stack's override files, then rerun {rerun}. Nothing was changed"
            )));
        }
        Ok(rendered)
    }

    pub(crate) fn postgres_identity(&self, pgdata: &str) -> Option<String> {
        let (code, out) =
            self.docker_call(&["exec", PG_CONTAINER, "sh", "-c", IDENTITY, "sh", pgdata]);
        let value = out.trim().lines().last().unwrap_or("").trim();
        (code == 0 && !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
            .then(|| value.to_owned())
    }

    /// Read-only. `Ok(None)` with one step line when there is nothing to do
    /// or the container is not this update's; a [`Plan`] when it differs and
    /// the new definition can start on the existing data; an error (nothing
    /// changed) when it differs and cannot.
    pub(crate) fn postgres_plan(&mut self, inputs: &Inputs<'_>) -> Result<Option<Plan>> {
        let (code, out) = self.docker_call(&["inspect", PG_CONTAINER]);
        if code != 0 {
            if seams::says_no_container(&out) {
                self.postgres_leave(format!(
                    "there is no {PG_CONTAINER} container here (an external database is not this update's to change)"
                ));
            } else {
                self.postgres_leave(format!(
                    "docker could not inspect {PG_CONTAINER}; rerun pseudolife-mcp update once it answers"
                ));
            }
            return Ok(None);
        }
        let Some(running) = serde_json::from_str::<Value>(&out)
            .ok()
            .and_then(|v| v.as_array().and_then(|a| a.first()).cloned())
            .filter(Value::is_object)
        else {
            self.postgres_leave(format!(
                "docker's description of {PG_CONTAINER} could not be read"
            ));
            return Ok(None);
        };
        let labels = &running["Config"]["Labels"];
        let label = |key: &str| labels[key].as_str().unwrap_or("").to_owned();
        let (project, service) = (
            label("com.docker.compose.project"),
            label("com.docker.compose.service"),
        );
        if project.is_empty() {
            self.postgres_leave("it was not created by Docker Compose, so it has no definition this update can apply");
            return Ok(None);
        }
        if project != inputs.project || service != PG_SERVICE {
            self.postgres_leave(format!(
                "it belongs to Compose project {project:?} service {service:?}, not this stack's {:?} {PG_SERVICE:?}",
                inputs.project
            ));
            return Ok(None);
        }
        let labelled: Vec<PathBuf> = label("com.docker.compose.project.config_files")
            .split(',')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        let packaged_base = labelled.iter().any(|p| {
            p.file_name().and_then(|n| n.to_str()) == Some("docker-compose.yml") && packaged(p)
        });
        if !packaged_base {
            let shown = labelled
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>();
            self.postgres_leave(format!(
                "it was created from a stack file this update does not manage ({}); its stack owns its definition (a stack manager: redeploy the stack with this release's ops/docker-compose.stack.yml)",
                if shown.is_empty() { "none labelled".to_owned() } else { shown.join(", ") }
            ));
            return Ok(None);
        }
        let missing: Vec<String> = labelled
            .iter()
            .filter(|p| !p.is_file())
            .map(|p| p.display().to_string())
            .collect();
        if !missing.is_empty() {
            self.postgres_leave(format!(
                "its compose files are no longer on this host ({}), so its current definition could not be restored if the new one failed; restore them there and rerun pseudolife-mcp update",
                missing.join(", ")
            ));
            return Ok(None);
        }
        let current_hash = label(CONFIG_HASH);
        let working = label("com.docker.compose.project.working_dir");
        let working = (!working.is_empty()).then_some(working.as_str());
        let release_args = args(
            inputs.project,
            working,
            inputs.env_files,
            &release_files(&labelled, inputs.archive),
        );
        let previous_args = args(inputs.project, working, inputs.env_files, &labelled);
        let release_hash = self.postgres_hash(&release_args, inputs.env);
        let (Some(release_hash), false) = (release_hash, current_hash.is_empty()) else {
            // Compose errors can carry interpolated credentials: never print them.
            self.postgres_leave(format!(
                "Docker Compose could not compute its definition's hash (docker compose config --hash {PG_SERVICE}); check the stack's env file, then rerun pseudolife-mcp update"
            ));
            return Ok(None);
        };
        if release_hash == current_hash {
            let (_, status, health) = self.postgres_state();
            if status == "running" && matches!(health.as_str(), "healthy" | "") {
                self.step(
                    "PostgreSQL container already matches this release's definition; nothing to change",
                );
                self.report.postgres = Some(json!({"state": "current"}));
            } else {
                // An update stopped mid-recreate (Ctrl+C on Windows) can leave
                // the new definition running but not serving.
                let state = if health.is_empty() {
                    status.clone()
                } else {
                    format!("{status}, {health}")
                };
                self.warn(format!(
                    "PostgreSQL container matches this release's definition but is not healthy ({state}); see docker logs {PG_CONTAINER}. If an interrupted update recreated it, the rollback overlay it wrote ({}) with the compose files it was created from brings back the previous container",
                    data_dir().join("update-engine").join("docker-compose.rollback-pg-*.json").display()
                ));
                self.report.postgres = Some(json!({"state": "current", "health": state}));
            }
            return Ok(None);
        }
        if self.o.no_backup {
            self.postgres_leave("it differs from this release's definition, but this run takes no backup (--no-backup) and PostgreSQL is recreated only after one; rerun pseudolife-mcp update without --no-backup to apply it");
            return Ok(None);
        }
        // A restore recreates from the labelled files: they must still render
        // the definition the container runs (a checkout edited by hand, or an
        // env file changed, since it was created would restore something else).
        if self.postgres_hash(&previous_args, inputs.env).as_deref() != Some(current_hash.as_str())
        {
            self.postgres_leave(format!(
                "the compose files it was created from no longer render the definition it was created with (their docker compose config --hash differs from its {CONFIG_HASH} label: they or the env file changed since, or this Docker Compose hashes differently from the one that created it), so a restore could not bring back the container that is running. Put back the compose files and env file it was created from ({}), then rerun pseudolife-mcp update; recreating it from the changed files instead would skip the backup and the checks this update makes",
                labelled.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
            ));
            return Ok(None);
        }
        self.postgres_checks(
            &running,
            release_args,
            previous_args,
            release_hash,
            current_hash,
            inputs.env,
            None,
        )
        .map(Some)
    }

    /// Read-only: whether the definition `release_args` render can start on
    /// the running container's data (the same mounts, data directory, owner
    /// and cluster), as a [`Plan`]; an error (nothing changed) when it cannot.
    /// `running` is `docker inspect`'s description of the running container;
    /// both hashes are what the files hashed to when they were checked.
    /// `previous`, when given, stands in for the rendering of the files the
    /// container was created from (the installer has only today's files).
    // The plan's parts, as postgres_plan gathered them before #2363 shared it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn postgres_checks(
        &mut self,
        running: &Value,
        release_args: Vec<String>,
        previous_args: Vec<String>,
        release_hash: String,
        previous_hash: String,
        env: &Environment,
        previous: Option<Value>,
    ) -> Result<Plan> {
        let rerun = self.rerun();
        let rendered = self.postgres_render(&release_args, env, "this release's")?;
        let previous = match previous {
            Some(previous) => previous,
            None => self.postgres_render(&previous_args, env, "the running container's")?,
        };
        let service = &rendered["services"][PG_SERVICE];
        let Some(image) = service["image"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        else {
            return Err(UpdateError::usage(format!(
                "this release's {PG_SERVICE} definition names no image (docker compose config); check the stack's override files, then rerun {rerun}. Nothing was changed"
            )));
        };
        check_mounts(running, &rendered, &previous, rerun)?;
        let Some(pgdata) = env_value(&running["Config"]["Env"], "PGDATA") else {
            return Err(UpdateError::usage(format!(
                "{PG_CONTAINER} does not name its data directory (PGDATA); this update cannot check the new definition can start on it. Nothing was changed"
            )));
        };
        let wanted = service["environment"]["PGDATA"]
            .as_str()
            .filter(|s| !s.is_empty());
        if let Some(wanted) = wanted {
            check_pgdata(wanted, &pgdata, "set by its definition", rerun)?;
        }
        let user = service["user"].as_str().unwrap_or("").to_owned();
        let account = user.split(':').next().unwrap_or("");
        if !account.is_empty() && account != "0" && account != "root" {
            let (code, owner) =
                self.docker_call(&["exec", PG_CONTAINER, "stat", "-c", "%u", &pgdata]);
            let owner = owner.trim().lines().last().unwrap_or("").trim().to_owned();
            if code != 0 || owner.is_empty() || !owner.bytes().all(|b| b.is_ascii_digit()) {
                return Err(UpdateError::usage(format!(
                    "cannot read who owns PostgreSQL's data directory {pgdata} in {PG_CONTAINER}; start the container and rerun {rerun}. Nothing was changed"
                )));
            }
            if account.bytes().all(|b| b.is_ascii_digit()) && owner != account {
                return Err(UpdateError::usage(format!(
                    "PostgreSQL's data directory {pgdata} is owned by uid {owner}, but this release runs PostgreSQL as uid {account}{}, which could not start on it. Nothing was changed. Make the data directory owned by uid {account} (docker exec -u 0 {PG_CONTAINER} chown -R {user} {pgdata}), then rerun {rerun}",
                    if account == "999" {
                        " (the image's postgres account)"
                    } else {
                        ""
                    }
                )));
            }
        }
        let Some(identity) = self.postgres_identity(&pgdata) else {
            return Err(UpdateError::usage(format!(
                "cannot read the PostgreSQL cluster's identity in {PG_CONTAINER} (pg_controldata on {pgdata}, with the running server's postmaster.pid there), which this update compares after the recreate; start the container, keep its data_directory at PGDATA, and rerun {rerun}. Nothing was changed"
            )));
        };
        Ok(Plan {
            container_id: running["Id"].as_str().unwrap_or("").to_owned(),
            image_id: running["Image"].as_str().unwrap_or("").to_owned(),
            image,
            user,
            pgdata,
            identity,
            release_args,
            previous_args,
            release_hash,
            previous_hash,
            env: env.clone(),
            pgdata_from_image: wanted.is_none(),
            force_recreate: false,
        })
    }

    /// Before the backup, beside the daemon image pull: nothing on the host
    /// changes, so a failure or refusal here leaves everything as it was, and
    /// nothing slow sits between an unattended run's board re-check (after
    /// the backup) and the recreate. When the definition leaves PGDATA to the
    /// image, the pulled image's default is compared with the running
    /// cluster's; an image whose environment cannot be read leaves that to
    /// the check after the recreate, which reads the new container's own.
    ///
    /// `Ok(false)` leaves PostgreSQL as it is (one step line, and the run
    /// goes on without it) when the pulled image's OS release, C or ICU
    /// library or PostgreSQL major differs from the running server's, or
    /// either cannot be read: the bank's text indexes are sorted by those
    /// collations, so that move is a migration, not an update (#2224).
    pub(crate) fn postgres_pull(&mut self, plan: &Plan) -> Result<bool> {
        if let Some(images) = &self.arm_images
            && plan.image != images.postgres
        {
            return Err(UpdateError::new(
                "the PostgreSQL override replaces the verified ARM image. Remove the image override and retry. Nothing was deployed",
            ));
        }
        // An image that was here before this run is not this run's to remove.
        let (code, out) = self.docker_call(&["image", "inspect", "-f", "{{.Id}}", &plan.image]);
        let fresh = code != 0 && no_such_image(&out);
        self.step(format!(
            "pulling {} (this release's PostgreSQL image)...",
            plan.image
        ));
        if self
            .command(&["pull".into(), plan.image.clone()], None, 7200, true)
            .0
            != 0
        {
            return Err(UpdateError::new(format!(
                "docker pull {} failed; nothing was changed. Check this host reaches the registry, then rerun pseudolife-mcp update",
                plan.image
            )));
        }
        self.verify_arm_image(&plan.image)?;
        if let Some(why) = self.postgres_probe(plan)? {
            self.postgres_leave(why.update_text(&plan.image));
            if fresh {
                self.discard_refused_image(&plan.image);
            }
            return Ok(false);
        }
        Ok(true)
    }

    /// Read-only, after the image is on this host: `Some` when its OS
    /// release, C or ICU library or PostgreSQL major differs from the running
    /// server's, or either cannot be read; an error when the definition
    /// leaves PGDATA to the image and its default is not the cluster's.
    pub(crate) fn postgres_probe(&mut self, plan: &Plan) -> Result<Option<FactsDiffer>> {
        let running = self.postgres_facts(&["exec", PG_CONTAINER, "sh", "-c", IMAGE_FACTS]);
        let release = self.postgres_facts(&[
            "run",
            "--rm",
            "--pull",
            "never",
            "--network",
            "none",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges:true",
            "--entrypoint",
            "sh",
            &plan.image,
            "-c",
            IMAGE_FACTS,
        ]);
        if let Some(why) = facts_verdict(&running, &release) {
            return Ok(Some(why));
        }
        if !plan.pgdata_from_image {
            return Ok(None);
        }
        let (code, out) = self.docker_call(&[
            "image",
            "inspect",
            "-f",
            "{{json .Config.Env}}",
            &plan.image,
        ]);
        let env = if code == 0 {
            serde_json::from_str::<Value>(out.trim()).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        if let Some(default) = env_value(&env, "PGDATA") {
            check_pgdata(
                &default,
                &plan.pgdata,
                &format!("{}'s default", plan.image),
                self.rerun(),
            )?;
        }
        Ok(None)
    }

    /// [`IMAGE_FACTS`] as `docker <args>` prints them; empty when it fails.
    fn postgres_facts(&self, args: &[&str]) -> BTreeMap<String, String> {
        let (code, out) = self.docker_call(args);
        if code == 0 {
            parse_facts(&out)
        } else {
            BTreeMap::new()
        }
    }

    /// `(id, status, health)` of the container named `pseudolife-mcp-postgres`.
    /// `health` is empty where Docker reports none: a container that was never
    /// started, or one without a healthcheck. The state is read as JSON,
    /// because Docker 29 fails a template that names the missing key.
    pub(crate) fn postgres_state(&self) -> (String, String, String) {
        let (code, out) = self.docker_call(&[
            "inspect",
            "-f",
            "{{.Id}}|{{.State.Status}}|{{json .State}}",
            PG_CONTAINER,
        ]);
        let line = if code == 0 {
            out.trim().lines().last().unwrap_or("")
        } else {
            ""
        };
        // The healthcheck's log in the JSON can hold a `|` of its own.
        let mut parts = line.splitn(3, '|').map(str::trim);
        let (Some(id), Some(status), Some(state)) = (parts.next(), parts.next(), parts.next())
        else {
            return Default::default();
        };
        // An answer that cannot be read is never "no health check".
        let Ok(state) = serde_json::from_str::<Value>(state) else {
            return Default::default();
        };
        let health = state["Health"]["Status"].as_str().unwrap_or_default();
        (id.to_owned(), status.to_owned(), health.to_owned())
    }

    /// An interrupt (SIGINT, SIGTERM, SIGHUP) is pending.
    pub(super) fn postgres_interrupted(&self) -> bool {
        #[cfg(test)]
        if self.cleanup_depth > 0 {
            return self
                .cleanup_interrupt_probe
                .as_ref()
                .is_some_and(|probe| probe(self.cleanup_scopes));
        }
        #[cfg(test)]
        if let Some(probe) = &self.interrupt_probe {
            return probe();
        }
        #[cfg(unix)]
        {
            signals::checkpoint() != 0
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    /// Takes (and clears) a pending interrupt's signal number, 0 for none.
    fn postgres_take_signal(&mut self) -> i32 {
        #[cfg(test)]
        if let Some(signal) = self.signal_probe.take() {
            return signal;
        }
        // As the real one: taking a pending interrupt clears it.
        #[cfg(test)]
        if self.interrupt_probe.as_ref().is_some_and(|probe| probe()) {
            self.interrupt_probe = None;
            return 2;
        }
        #[cfg(unix)]
        {
            signals::take().0
        }
        #[cfg(not(unix))]
        {
            0
        }
    }

    pub(super) fn postgres_sleep(&self) {
        let delay = std::time::Duration::from_millis(self.o.health_delay_ms);
        #[cfg(unix)]
        signals::sleep(delay);
        #[cfg(not(unix))]
        std::thread::sleep(delay);
    }

    /// `None` once a container other than `previous_id` is running and
    /// healthy, else why not. The budget is four times the daemon's
    /// (`--health-retries` x `--health-delay-ms`, 180 s by default): the
    /// shipped healthcheck runs every 10 s with 5 retries, so a failing
    /// server is reported unhealthy within about a minute, and a start on an
    /// existing cluster takes seconds (the Python step's 90 x 2 s, which the
    /// first real run on 13 November 2026 passed well inside).
    pub(super) fn postgres_wait_healthy(&self, previous_id: &str) -> Option<String> {
        let polls = self.o.health_retries.saturating_mul(4).max(1);
        let mut last = "it never started".to_owned();
        for poll in 0..polls {
            if self.postgres_interrupted() {
                return Some("the update was interrupted".into());
            }
            let (id, status, health) = self.postgres_state();
            if !id.is_empty() && id != previous_id {
                if matches!(status.as_str(), "exited" | "dead") {
                    return Some(format!("it stopped ({status})"));
                }
                if status == "running" && health == "healthy" {
                    return None;
                }
                if status == "running"
                    && health.is_empty()
                    && self
                        .docker_call(&["exec", PG_CONTAINER, "pg_isready", "-q"])
                        .0
                        == 0
                {
                    return None;
                }
                if health == "unhealthy" {
                    return Some("its healthcheck reports unhealthy".into());
                }
                last = format!(
                    "it is {}{}",
                    if status.is_empty() {
                        "unknown"
                    } else {
                        &status
                    },
                    if health.is_empty() {
                        String::new()
                    } else {
                        format!(" and {health}")
                    }
                );
            }
            if poll + 1 < polls {
                self.postgres_sleep();
            }
        }
        let seconds = (polls as u64).saturating_mul(self.o.health_delay_ms) / 1000;
        Some(format!("it was not healthy after {seconds} s ({last})"))
    }

    /// `None` when the container now running serves the bank's cluster: the
    /// identifier in the control file of the data directory it names itself,
    /// since a different PGDATA in the same volume starts an empty cluster
    /// while the old directory still holds the old identifier.
    pub(super) fn postgres_verify_cluster(&self, data: &str, identity: &str) -> Option<String> {
        let (code, out) =
            self.docker_call(&["inspect", "-f", "{{json .Config.Env}}", PG_CONTAINER]);
        let env = if code == 0 {
            serde_json::from_str::<Value>(out.trim()).unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let Some(pgdata) = env_value(&env, "PGDATA") else {
            return Some("its data directory (PGDATA) could not be read".into());
        };
        if !same_directory(&pgdata, data) {
            return Some(format!(
                "it runs PostgreSQL on {pgdata}, not {data} where the bank's cluster is"
            ));
        }
        if self.postgres_identity(&pgdata).as_deref() != Some(identity) {
            return Some("it came up on a different cluster than the one it replaced".into());
        }
        None
    }

    fn postgres_up(&self, args: &[String], env: &Environment, tail: &[&str]) -> Option<String> {
        let mut command = vec!["compose".to_owned()];
        command.extend(args.iter().cloned());
        command.extend(
            [
                "up",
                "-d",
                "--no-deps",
                "--no-build",
                "--timeout",
                PG_STOP_TIMEOUT,
            ]
            .map(str::to_owned),
        );
        command.extend(tail.iter().map(|s| (*s).to_owned()));
        command.push(PG_SERVICE.into());
        // Compose errors can carry interpolated credentials: never print them
        // (captured, not streamed to the terminal).
        let (code, _) = self.command_holding_lock(&command, Some(env), 1800, false);
        (code != 0).then(|| format!("docker compose up exited {code}"))
    }

    /// Where the PostgreSQL rollback overlays are written.
    fn postgres_overlays(&self) -> PathBuf {
        #[cfg(test)]
        if let Some(data) = &self.data_override {
            return data.join("update-engine");
        }
        data_dir().join("update-engine")
    }

    /// After an update that moved PostgreSQL has succeeded: retire what older
    /// moves left (issue #2228). Of this project's PostgreSQL rollback tags
    /// the newest `--keep-rollbacks` stay, as the daemon's do. An image that
    /// lost its last rollback tag also loses the overlays that named the
    /// removed tags and the release tags it was pulled under, which would
    /// otherwise keep it on the disk. Failures warn; none fails the update.
    pub(crate) fn postgres_retire(&mut self, plan: &Plan) {
        let repository = repository_and_tag(&plan.image).0.to_owned();
        let removed = self.retire_rollbacks(&repository, true);
        self.retire_releases("PostgreSQL", &repository, &removed);
    }

    /// The daemon's half, once an update has replaced the daemon and the new
    /// one is healthy (issue #2887), also when a client step then failed. An
    /// update that first imports a legacy bank prunes its rollback tags
    /// before that, and never comes here.
    pub(crate) fn daemon_retire(&mut self) {
        self.prune_rollbacks(release::PYTHON_IMAGE);
        let removed = self.retire_rollbacks(release::RUST_IMAGE, false);
        self.retire_releases("daemon", release::RUST_IMAGE, &removed);
    }

    /// `removed` are the rollback tags of `repository` that just went, with
    /// their images: an image that now has only release tags left loses those
    /// too, unless a container uses it.
    fn retire_releases(&mut self, what: &str, repository: &str, removed: &[(String, String)]) {
        for id in removed.iter().map(|(_, id)| id).collect::<BTreeSet<_>>() {
            let (code, out) =
                self.docker_call(&["image", "inspect", "--format", "{{json .RepoTags}}", id]);
            let left: Option<Vec<String>> = if code == 0 {
                serde_json::from_str(out.trim()).ok()
            } else {
                // Gone with its last tag, or its names cannot be read.
                no_such_image(&out).then(Vec::new)
            };
            let Some(left) = left else {
                self.unanswered(what, id);
                continue;
            };
            // Another name (another project's rollback tag, an operator's, a
            // build's) keeps the image, so removing ours would free nothing.
            if !left.iter().all(|tag| release_tag(repository, tag)) {
                continue;
            }
            let tags: Vec<_> = removed
                .iter()
                .filter(|(_, of)| of == id)
                .map(|(tag, _)| tag.as_str())
                .collect();
            self.remove_overlays(&tags);
            if !left.is_empty() && self.image_unused(what, id, &left.join(" ")) {
                for tag in &left {
                    self.remove_image(what, tag);
                }
            }
        }
    }

    /// Removes the rollback overlays that name one of `tags`, whose image is
    /// gone: such a file can restore nothing.
    fn remove_overlays(&mut self, tags: &[&str]) {
        let Ok(entries) = fs::read_dir(self.postgres_overlays()) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            let ours = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("docker-compose.rollback-pg-") && name.ends_with(".json")
                });
            let names_one = || {
                fs::read(&path)
                    .ok()
                    .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
                    .is_some_and(|body| {
                        body["services"][PG_SERVICE]["image"]
                            .as_str()
                            .is_some_and(|image| tags.contains(&image))
                    })
            };
            if ours && names_one() && fs::remove_file(&path).is_err() {
                self.warn(format!(
                    "could not remove the old PostgreSQL rollback overlay {}; remove it by hand",
                    path.display()
                ));
            }
        }
    }

    /// No container, running or stopped, uses the image `id` (called `name`)
    /// or one built on it. A Docker that does not answer counts as used, and
    /// the image is named: no later update looks for it again.
    fn image_unused(&mut self, what: &str, id: &str, name: &str) -> bool {
        let (code, out) = self.docker_call(&["ps", "-aq", "--filter", &format!("ancestor={id}")]);
        if code != 0 {
            self.unanswered(what, name);
        }
        code == 0 && out.trim().is_empty()
    }

    fn unanswered(&mut self, what: &str, image: &str) {
        self.warn(format!(
            "Docker did not say whether anything still needs the {what} image {image}, so the update left it; if it is still there and nothing needs it (docker image inspect {image} shows its names), docker image rm {image} removes it"
        ));
    }

    fn remove_image(&mut self, what: &str, tag: &str) {
        if self.docker_call(&["image", "rm", tag]).0 != 0 {
            self.warn(format!(
                "could not remove the unused {what} image {tag} (docker image rm); remove it by hand if the disk is short"
            ));
        } else {
            self.step(format!("removed the unused {what} image {tag}"));
        }
    }

    /// The release image a refused move pulled and nothing uses.
    fn discard_refused_image(&mut self, image: &str) {
        let (code, id) = self.docker_call(&["image", "inspect", "-f", "{{.Id}}", image]);
        if code != 0 {
            self.unanswered("PostgreSQL", image);
        } else if self.image_unused("PostgreSQL", id.trim(), image) {
            self.remove_image("PostgreSQL", image);
        }
    }

    /// After the backup and the daemon's rollback tag, before the daemon is
    /// recreated. `daemon_id` is the daemon container recorded before
    /// anything changed: after a restore it must still answer. Returns the
    /// restore command; an error says what happened to PostgreSQL, which is
    /// back on its previous container unless the restore failed too.
    pub(crate) fn postgres_apply(&mut self, plan: &Plan, daemon_id: &str) -> Result<String> {
        let rerun = self.rerun();
        let (id, status, _) = self.postgres_state();
        if id != plan.container_id || status != "running" {
            return Err(UpdateError::new(format!(
                "{PG_CONTAINER} changed during the backup (it is now {}); rerun {rerun}. Nothing was deployed",
                if status.is_empty() { "gone" } else { &status }
            )));
        }
        // The files are read again by both `up`s: they must still be the ones
        // the plan checked.
        if self.postgres_hash(&plan.release_args, &plan.env).as_deref()
            != Some(plan.release_hash.as_str())
            || self
                .postgres_hash(&plan.previous_args, &plan.env)
                .as_deref()
                != Some(plan.previous_hash.as_str())
        {
            return Err(UpdateError::new(format!(
                "the compose files or env file {PG_SERVICE} is defined by changed during the backup; rerun {rerun}. Nothing was deployed"
            )));
        }
        // The daemon's own form, which retention knows as this project's. A
        // stack that pins an image with a long tag has no room for it: the
        // short form still names the way back, and no retention removes it.
        let own = self.o.rollback_suffix.is_empty();
        let named = without_rollback(&plan.image);
        let short = || rollback_reference(&named, &format!("pre-update-{}", stamp()));
        let mut tag = if own && self.rollback_scope.is_none() {
            short()
        } else {
            rollback_reference(&named, &self.rollback_suffix())
        };
        if own && repository_and_tag(&tag).1.len() > MAX_TAG {
            tag = short();
        }
        let (code, prior) = self.docker_call(&["image", "inspect", "-f", "{{.Id}}", &tag]);
        if code == 0 && !prior.trim().is_empty() && prior.trim() != plan.image_id {
            if self.rerun_hint.is_some() {
                // The installer has neither flag: its tags carry the time.
                return Err(UpdateError::usage(format!(
                    "the rollback tag {tag} already names another image; rerun {rerun} (its rollback tags carry the time, to the second). Nothing was deployed"
                )));
            }
            if !self.o.force_rollback_tag {
                return Err(UpdateError::usage(format!(
                    "the rollback tag {tag} already names another image; choose a new --rollback-tag suffix or pass --force-rollback-tag. Nothing was deployed"
                )));
            }
            self.warn("--force-rollback-tag: replacing the existing PostgreSQL rollback tag with the running image");
        }
        if self.docker_call(&["tag", &plan.image_id, &tag]).0 != 0 {
            return Err(UpdateError::new(format!(
                "could not tag the running PostgreSQL image as {tag} for rollback; check docker image ls, then rerun {rerun}. Nothing was deployed"
            )));
        }
        let directory = self.postgres_overlays();
        let overlay = directory.join(format!(
            "docker-compose.rollback-pg-{}-{}.json",
            stamp(),
            uuid::Uuid::new_v4().simple()
        ));
        let body = serde_json::to_vec_pretty(&json!({"services": {PG_SERVICE: {"image": tag}}}))
            .expect("overlay");
        fs::create_dir_all(&directory)
            .map_err(UpdateError::from)
            .and_then(|()| seams::write_atomic(&overlay, &body))
            .map_err(|_| {
                UpdateError::new(format!(
                    "cannot write the PostgreSQL rollback overlay in {}; restore write access and rerun {rerun}. Nothing was deployed",
                    directory.display()
                ))
            })?;
        let mut restore_args = plan.previous_args.clone();
        restore_args.extend(["-f".into(), overlay.to_string_lossy().into_owned()]);
        // --pull never: the rollback tag exists only on this host, and a
        // stack override's pull_policy: always would try the registry for it.
        let mut restore = compose_line(
            &restore_args,
            &format!(
                "up -d --no-deps --no-build --timeout {PG_STOP_TIMEOUT} --pull never --force-recreate {PG_SERVICE}"
            ),
        );
        if let Some(value) = plan.env.get("PSEUDOLIFE_IMAGE_TAG") {
            // The release's Rust overlay requires the variable to interpolate.
            restore = if cfg!(windows) {
                format!(
                    "$env:PSEUDOLIFE_IMAGE_TAG={}; {restore}",
                    seams::quote(value)
                )
            } else {
                format!("PSEUDOLIFE_IMAGE_TAG={} {restore}", seams::quote(value))
            };
        }
        let rollback =
            json!({"tag": tag, "image_id": plan.image_id, "overlay": overlay, "restore": restore});
        self.step(format!("tagged the PostgreSQL rollback image: {tag}"));
        // Before the recreate, so an interrupted or killed run leaves the way
        // back: in the note its next run reads, or on screen for a caller
        // that keeps none.
        let noted = self
            .interrupted_postgres(interrupted::PostgresSwap {
                old: plan.container_id.clone(),
                new_hash: Some(plan.release_hash.clone()),
                pgdata: plan.pgdata.clone(),
                identity: plan.identity.clone(),
                restore: restore.clone(),
            })
            .map_err(|e| UpdateError::new(format!("{}. Nothing was deployed", e.message)))?;
        self.record_replacing(Some(&restore));
        if !noted {
            self.step(format!(
                "PostgreSQL rollback overlay: {}; to bring {} back: {restore}",
                overlay.display(),
                self.restored("the previous container", "the previous image")
            ));
        }
        self.step(format!(
            "recreating the PostgreSQL container on {}{} (same bank volume; the daemon waits)...",
            plan.image,
            if plan.user.is_empty() {
                String::new()
            } else {
                format!(" as {}", plan.user)
            }
        ));
        // An interrupt from here on is recorded, not acted on at once: the
        // recreate or its wait stops, the previous container is restored, and
        // the run then ends with the outcome and exit 128 + the signal.
        #[cfg(unix)]
        let _signals = signals::Guard::new()?;
        let (result, signal) =
            self.postgres_recreate(plan, daemon_id, &restore, &restore_args, &rollback);
        // Taking the signal keeps the guard from ending the process before
        // this outcome is reported.
        let signal = match self.postgres_take_signal() {
            late if signal == 0 => late,
            _ => signal,
        };
        if signal == 0 {
            return result;
        }
        let code = u8::try_from(128 + signal).unwrap_or(130);
        let mut error = match result {
            Ok(_) => {
                // PostgreSQL restarted under the daemon, which this run will
                // not recreate now: it must answer on the new container, or
                // the previous container goes back, as cleanup.
                let settled = self.postgres_settle(plan, daemon_id, true);
                UpdateError::new(format!(
                    "the update was interrupted after PostgreSQL came up healthy on this release's definition (same cluster), and {}; the daemon was not changed.{}",
                    settled.outcome,
                    settled.by_hand_line(self)
                ))
            }
            Err(error) => error,
        };
        error.exit_code = code;
        Err(error)
    }

    /// The recreate, its checks and, when one fails, the restore: the
    /// result, and the signal an interrupt raised and the restore took.
    fn postgres_recreate(
        &mut self,
        plan: &Plan,
        daemon_id: &str,
        restore: &str,
        restore_args: &[String],
        rollback: &Value,
    ) -> (Result<String>, i32) {
        let rerun = self.rerun();
        // --pull never: the image was pulled (and its PGDATA checked) before
        // the backup; a stack override's pull_policy: always must not fetch a
        // tag that moved since.
        let tail: &[&str] = if plan.force_recreate {
            &["--pull", "never", "--force-recreate"]
        } else {
            &["--pull", "never"]
        };
        let why = self
            .postgres_up(&plan.release_args, &plan.env, tail)
            .or_else(|| self.postgres_wait_healthy(&plan.container_id))
            .or_else(|| self.postgres_verify_cluster(&plan.pgdata, &plan.identity));
        // A check an interrupt cut short (a pg_controldata read, a wait)
        // reports the interrupt, not the cut-short check's cause.
        let why = if self.postgres_interrupted() {
            Some("the update was interrupted".to_owned())
        } else {
            why
        };
        let Some(why) = why else {
            self.step("PostgreSQL is healthy on this release's definition (same cluster)");
            self.report.rollback["postgres"] = rollback.clone();
            self.report.postgres =
                Some(json!({"state": "recreated", "image": plan.image, "rollback": rollback}));
            return (Ok(restore.to_owned()), 0);
        };
        // Its log can hold bank data (a failed statement's values): the
        // report only points to it.
        self.warn(format!(
            "the new PostgreSQL container did not come up: {why}; restoring {} (docker logs {PG_CONTAINER} shows why)...",
            self.restored("the previous one", "PostgreSQL on its previous image")
        ));
        self.report.rollback["postgres"] = rollback.clone();
        let back = self.postgres_restore(plan, restore_args, None).why;
        // The daemon check below must run: an interrupt the restore carried
        // through is taken here and reported with the outcome.
        let signal = self.postgres_take_signal();
        if let Some(back) = back {
            self.report.postgres = Some(
                json!({"state": "restore_failed", "detail": why, "restore": back, "rollback": rollback}),
            );
            return (
                Err(UpdateError::new(format!(
                    "PostgreSQL did not start on this release's definition ({why}), and restoring {} failed too ({back}). The bank volume is unchanged and the backup above holds it. Bring {} with:\n      {restore}\nthen rerun {rerun}; the daemon was not changed",
                    self.restored("its previous container", "PostgreSQL on its previous image"),
                    self.restored(
                        "the previous container back",
                        "PostgreSQL back on its previous image"
                    )
                ))),
                signal,
            );
        }
        self.step(format!(
            "{} is running again and healthy (same cluster)",
            self.restored(
                "the previous PostgreSQL container",
                "PostgreSQL on its previous image"
            )
        ));
        self.report.postgres =
            Some(json!({"state": "restored", "detail": why, "rollback": rollback}));
        let daemon = match self.daemon_after_postgres(daemon_id) {
            Ok(()) => {
                self.postgres_report_daemon("healthy");
                String::new()
            }
            Err(error) => {
                let word = self.postgres_daemon_word(false);
                self.postgres_report_daemon(word);
                format!(
                    " The daemon did not recover on the restored container: {}.",
                    error.message.lines().next().unwrap_or("")
                )
            }
        };
        (
            Err(UpdateError::new(format!(
                "PostgreSQL did not start on this release's definition ({why}); {} is running again and healthy, and the daemon was not changed.{daemon} Nothing else was deployed. See docker logs {PG_CONTAINER} for the restored server, and report the cause above at https://github.com/Pseudogiant-xr/Pseudolife-MCP/issues before rerunning {rerun}",
                self.restored("its previous container", "PostgreSQL on its previous image")
            ))),
            signal,
        )
    }

    /// Recreates the previous container from `restore_args` (its labelled
    /// files and the rollback overlay), unless it never stopped. `upped_from`
    /// is a retry after an earlier attempt's `up` exited 0 (the id the
    /// container had before it), which only waits and checks the cluster
    /// again. It runs even after an interrupt; a further one stops it.
    fn postgres_restore(
        &mut self,
        plan: &Plan,
        restore_args: &[String],
        upped_from: Option<String>,
    ) -> Restore {
        // Read before the cleanup scope sets the pending signal aside.
        let interrupted = self.postgres_interrupted();
        self.postgres_cleanup(|u| {
            let mut restore = u.postgres_restore_now(plan, restore_args, interrupted, upped_from);
            // A step an interrupt cut short reports the interrupt, not the
            // cut-short step's cause.
            if restore.why.is_some() && u.postgres_interrupted() {
                restore.why = Some("the update was interrupted".into());
                restore.interrupted = true;
            }
            restore
        })
    }

    /// Runs `f` as cleanup: a pending interrupt is set aside for its length
    /// (and kept afterwards), so it runs; a further interrupt stops it.
    fn postgres_cleanup<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        #[cfg(unix)]
        let _cleanup = signals::CleanupSignal::new();
        #[cfg(test)]
        {
            if self.cleanup_depth == 0 {
                self.cleanup_scopes += 1;
            }
            self.cleanup_depth += 1;
        }
        let result = f(self);
        #[cfg(test)]
        {
            self.cleanup_depth -= 1;
        }
        result
    }

    fn postgres_restore_now(
        &mut self,
        plan: &Plan,
        restore_args: &[String],
        interrupted: bool,
        upped_from: Option<String>,
    ) -> Restore {
        // What `up` returned decides, never the container's observed state
        // (see below): after an `up` that exited 0, `up` is not run again.
        if let Some(from) = upped_from {
            let why = self
                .postgres_wait_healthy(&from)
                .or_else(|| self.postgres_verify_cluster(&plan.pgdata, &plan.identity));
            return Restore {
                why,
                upped_from: Some(from),
                interrupted: false,
            };
        }
        let (now_id, status, health) = self.postgres_state();
        // After an interrupt the previous container is recreated even when it
        // reads as running and healthy: the engine goes on stopping it after
        // the Compose client that asked is interrupted (Docker 29.9 with
        // Compose 5.7, 6 December 2026: still "running, healthy" with the
        // same id for 22 s of a 25 s shutdown, then exited and left so).
        if !interrupted
            && now_id == plan.container_id
            && status == "running"
            && matches!(health.as_str(), "healthy" | "")
        {
            // Compose refused on its own before replacing it: its stop, had
            // it asked for one, has returned, so the previous container
            // still serves, and recreating it would only stop it.
            self.step("Docker Compose did not replace the previous PostgreSQL container; it is still running");
            return Restore {
                why: None,
                upped_from: None,
                interrupted: false,
            };
        }
        self.interrupted_postgres_back(&now_id, restore_args, &plan.env);
        if let Some(why) = self.postgres_up(
            restore_args,
            &plan.env,
            &["--pull", "never", "--force-recreate"],
        ) {
            return Restore {
                why: Some(why),
                upped_from: None,
                interrupted: false,
            };
        }
        let why = self
            .postgres_wait_healthy(&now_id)
            .or_else(|| self.postgres_verify_cluster(&plan.pgdata, &plan.identity));
        Restore {
            why,
            upped_from: Some(now_id),
            interrupted: false,
        }
    }

    /// After a recreate that succeeded: brings the previous container back
    /// from the rollback overlay `postgres_apply` recorded (or, given
    /// `upped_from`, finishes an attempt whose `up` exited 0). `Err` says why
    /// not, whether it was the previous files changing, and whether `up`
    /// already ran.
    pub(crate) fn postgres_put_back(
        &mut self,
        plan: &Plan,
        upped_from: Option<String>,
    ) -> std::result::Result<(), PutBack> {
        let Some(overlay) = self.report.rollback["postgres"]["overlay"]
            .as_str()
            .map(str::to_owned)
        else {
            return Err(PutBack {
                why: "this run recorded no PostgreSQL rollback overlay".into(),
                files_changed: false,
                upped_from: None,
                interrupted: false,
            });
        };
        // As before the recreate: the files the previous container was
        // created from must still render it, or the put-back would recreate
        // something else.
        if upped_from.is_none() {
            let hash = self.postgres_hash(&plan.previous_args, &plan.env);
            if hash.as_deref() != Some(plan.previous_hash.as_str()) {
                // A hash an interrupt cut short says nothing about the files.
                let interrupted = hash.is_none() && self.postgres_interrupted();
                let why = if interrupted {
                    format!(
                        "the update was interrupted while it checked {}",
                        self.restored(
                            "the files the previous container was created from",
                            "the compose files and env file this run read"
                        )
                    )
                } else {
                    format!(
                        "the compose files or env file {} changed since this run read them, so it was not recreated from them",
                        self.restored(
                            &format!("the previous {PG_SERVICE} container was created from"),
                            &format!("that define {PG_SERVICE}")
                        )
                    )
                };
                return Err(PutBack {
                    why,
                    files_changed: !interrupted,
                    upped_from: None,
                    interrupted,
                });
            }
        }
        let mut args = plan.previous_args.clone();
        args.extend(["-f".into(), overlay]);
        let restore = self.postgres_restore(plan, &args, upped_from);
        match restore.why {
            Some(why) => Err(PutBack {
                why,
                files_changed: false,
                upped_from: restore.upped_from,
                interrupted: restore.interrupted,
            }),
            None => Ok(()),
        }
    }

    /// The daemon check's result for the report: `healthy`, `unhealthy`,
    /// or `interrupted` when an interrupt cut it short.
    fn postgres_daemon_word(&self, healthy: bool) -> &'static str {
        if healthy {
            "healthy"
        } else if self.postgres_interrupted() {
            "interrupted"
        } else {
            "unhealthy"
        }
    }

    /// Records the daemon check's result on the report's `postgres` entry.
    fn postgres_report_daemon(&mut self, word: &str) {
        if let Some(postgres) = self.report.postgres.as_mut() {
            postgres["daemon"] = json!(word);
        }
    }

    /// After PostgreSQL was recreated under a daemon this run does not
    /// recreate (now or at all): the daemon must report healthy on the new
    /// container, or the previous container goes back. One signal guard
    /// covers the check and the put-back, so an interrupt during either is
    /// recorded, not acted on at once, and the caller reports the outcome
    /// and exits 128 + the signal. The first interrupt (`interrupted`: one
    /// the caller took already) lets the cleanup run, once more when it cut
    /// the put-back short; a second stops what is running.
    pub(crate) fn postgres_settle(
        &mut self,
        plan: &Plan,
        daemon_id: &str,
        interrupted: bool,
    ) -> Settled {
        #[cfg(unix)]
        let _signals = signals::Guard::new().ok();
        let restore = self.report.rollback["postgres"]["restore"]
            .as_str()
            .map(str::to_owned);
        let mut settled = match self.daemon_after_postgres(daemon_id) {
            Ok(()) => {
                self.postgres_report_daemon("healthy");
                Settled {
                    kept: true,
                    restored: false,
                    outcome: "the daemon reports healthy on it".into(),
                    by_hand: restore,
                    signal: 0,
                    check: None,
                }
            }
            // A second interrupt stops the cleanup the first one started:
            // PostgreSQL stays on the new container, which came up healthy on
            // the same cluster, and the way back is printed with the check
            // that decides whether it is needed.
            Err(_) if interrupted && self.postgres_interrupted() => {
                self.postgres_report_daemon("interrupted");
                Settled {
                    kept: true,
                    restored: false,
                    outcome: "the daemon check was interrupted as well, so PostgreSQL was left on this release's definition without the daemon confirmed healthy on it".into(),
                    by_hand: restore,
                    signal: 0,
                    check: Some(format!(
                        "{}/health",
                        self.o.daemon_url.trim_end_matches('/')
                    )),
                }
            }
            Err(error) => {
                self.postgres_back_for_daemon(plan, daemon_id, &error.message, interrupted)
            }
        };
        // Taken here, so the guard does not end the process before the
        // caller reports this outcome.
        settled.signal = self.postgres_take_signal();
        settled
    }

    /// The daemon did not report healthy on the recreated PostgreSQL: put
    /// the previous container back and check the daemon again, recording
    /// the outcome in the report. `interrupted`: an interrupt came before.
    fn postgres_back_for_daemon(
        &mut self,
        plan: &Plan,
        daemon_id: &str,
        detail: &str,
        interrupted: bool,
    ) -> Settled {
        // An interrupt pending now cut the daemon check short and is why
        // this cleanup runs, not a reason to stop it.
        let cut = self.postgres_interrupted();
        let first_check = if cut { "interrupted" } else { "unhealthy" };
        let cause = if cut {
            "the daemon check was interrupted"
        } else {
            "the daemon did not report healthy on it"
        };
        if cut {
            self.warn(format!(
                "the update was interrupted before the daemon reported healthy on this release's PostgreSQL definition; restoring {}...",
                self.restored("the previous PostgreSQL container", "PostgreSQL on its previous image")
            ));
        } else {
            self.warn(format!(
                "the daemon did not recover on this release's PostgreSQL definition: {}; restoring {}...",
                detail.lines().next().unwrap_or(""),
                self.restored("the previous PostgreSQL container", "PostgreSQL on its previous image")
            ));
        }
        let rollback = self.report.rollback["postgres"].clone();
        let restore = rollback["restore"].as_str().map(str::to_owned);
        // The first interrupt, arriving during the put-back, cuts it short,
        // so it runs once more with that interrupt set aside; a second one
        // stops it. After an `up` that exited 0, the retry only waits.
        let mut back = self.postgres_cleanup(|u| u.postgres_put_back(plan, None));
        if let Err(refused) = &back
            && !interrupted
            && !cut
            && self.postgres_interrupted()
        {
            self.step(if refused.upped_from.is_some() {
                format!(
                    "the put-back was interrupted after {}; waiting for it to report healthy once more (interrupt again to stop it)",
                    self.restored("the previous container was recreated", "PostgreSQL was recreated on its previous image")
                )
            } else {
                "the put-back was interrupted; running it once more (interrupt again to stop it)".to_owned()
            });
            let upped_from = refused.upped_from.clone();
            back = self.postgres_cleanup(|u| u.postgres_put_back(plan, upped_from));
        }
        if let Err(refused) = back {
            let why = refused.why;
            // Its `up` exited 0 and an interrupt stopped the checks after it:
            // the previous container was recreated, not confirmed healthy.
            let unconfirmed = refused.upped_from.is_some() && refused.interrupted;
            self.report.postgres = Some(json!({
                "state": if unconfirmed { "restore_unconfirmed" } else { "restore_failed" },
                "detail": detail,
                "restore": why,
                "rollback": rollback,
                "daemon": first_check,
            }));
            // A restore from files that changed would recreate something
            // else: those go back first.
            let files = self.restored("it was created from", "this run read");
            let by_hand = restore.map(|restore| {
                if unconfirmed {
                    format!(
                        "check that {PG_CONTAINER} is running and healthy (docker ps), and if it is not, run:\n      {restore}"
                    )
                } else if refused.files_changed {
                    format!(
                        "put back the compose files and env file {files}, then run:\n      {restore}"
                    )
                } else {
                    format!("run:\n      {restore}")
                }
            });
            return Settled {
                kept: false,
                restored: false,
                outcome: if unconfirmed {
                    format!(
                        "{cause}, and {}, but the update was interrupted before it was confirmed healthy on the same cluster; the bank volume is unchanged and the backup above holds it",
                        self.restored(
                            "PostgreSQL's previous container was recreated",
                            "PostgreSQL was recreated on its previous image"
                        )
                    )
                } else {
                    format!(
                        "{cause}, and restoring {} failed too ({why}); the bank volume is unchanged and the backup above holds it",
                        self.restored(
                            "PostgreSQL's previous container",
                            "PostgreSQL on its previous image"
                        )
                    )
                },
                by_hand,
                signal: 0,
                check: None,
            };
        }
        // The daemon check on the restored container is part of the cleanup.
        let (word, daemon) = self.postgres_cleanup(|u| match u.daemon_after_postgres(daemon_id) {
            Ok(()) => (
                "healthy",
                "the daemon reports healthy on it again".to_owned(),
            ),
            Err(again) => (
                u.postgres_daemon_word(false),
                format!(
                    "the daemon still does not report healthy ({}); see docker logs {DAEMON_CONTAINER}",
                    again.message.lines().next().unwrap_or("")
                ),
            ),
        });
        self.report.postgres = Some(json!({
            "state": "restored",
            "detail": detail,
            "rollback": rollback,
            "daemon": word,
        }));
        Settled {
            kept: false,
            restored: true,
            outcome: format!(
                "{cause}, so {} (same cluster) and {daemon}",
                self.restored(
                    "PostgreSQL's previous container is restored",
                    "PostgreSQL is restored on its previous image"
                )
            ),
            by_hand: None,
            signal: 0,
            check: None,
        }
    }

    /// PostgreSQL was recreated under a daemon this run did not recreate:
    /// the daemon must answer healthy again, restarted once (the container
    /// `daemon_id` recorded before anything changed, same image) if not.
    pub(crate) fn daemon_after_postgres(&mut self, daemon_id: &str) -> Result<()> {
        let interrupted = || {
            UpdateError::new(
                "the update was interrupted before the daemon reported healthy on the PostgreSQL container",
            )
        };
        for attempt in 0..2 {
            for retry in 0..self.o.health_retries {
                if self.postgres_interrupted() {
                    return Err(interrupted());
                }
                if self.daemon_health().is_some_and(|h| h["status"] == "ok") {
                    self.step("the daemon reports healthy on the PostgreSQL container");
                    return Ok(());
                }
                if retry + 1 < self.o.health_retries {
                    self.postgres_sleep();
                }
            }
            if attempt == 0 {
                self.step(format!(
                    "the daemon did not report healthy after PostgreSQL was recreated; restarting {DAEMON_CONTAINER} (same container and image)..."
                ));
                if self
                    .command(&["restart".into(), daemon_id.into()], None, 300, false)
                    .0
                    != 0
                {
                    if self.postgres_interrupted() {
                        return Err(interrupted());
                    }
                    return Err(UpdateError::new(format!(
                        "restarting {DAEMON_CONTAINER} failed; run docker restart {DAEMON_CONTAINER}"
                    )));
                }
            }
        }
        Err(UpdateError::new(format!(
            "the daemon still does not report healthy after a restart. Logs: docker logs {DAEMON_CONTAINER}"
        )))
    }
}

/// What Docker 29 answers to [`Update::postgres_state`]'s question for one
/// container: it leaves `Health` out of the state of a container that was
/// never started or has no healthcheck, and a template that names a missing
/// key fails, also inside `if` (seen on 29.9.3 and 29.10.2).
#[cfg(test)]
pub(crate) fn state_answer(format: &str, id: &str, status: &str, health: &str) -> (i32, String) {
    if health.is_empty() && format.contains(".State.Health") {
        return (
            1,
            "template parsing error: template: :1:37: executing \"\" at <.State.Health>: map has no entry for key \"Health\"".into(),
        );
    }
    let mut state = json!({"Status": status, "Running": status == "running"});
    if !health.is_empty() {
        // The log holds what the probe printed, whatever that is.
        state["Health"] = json!({"Status": health, "Log": [{"Output": "a | b\n"}]});
    }
    (
        0,
        format
            .replace("{{.Id}}", id)
            .replace("{{.State.Status}}", status)
            .replace(
                "{{if .State.Health}}{{.State.Health.Status}}{{end}}",
                health,
            )
            .replace("{{json .State}}", &state.to_string()),
    )
}

#[cfg(test)]
#[path = "postgres_tests.rs"]
mod tests;
