//! The session's project, by name only, for the briefing (issue #1515): the
//! daemon shows the lessons that fit it. In a repository, the origin
//! remote's repository name when the origin is a remote URL (a scheme URL
//! other than `file://`, or the scp `host:path` form), else the main
//! checkout's folder name (a linked worktree gives its main checkout's);
//! outside one, the folder's own name. Never a path, and nothing for the
//! home folder or a filesystem root, nor for a repository rooted at either.
//! Same rule as the plugin's `session-start.sh` and `lifecycle.ps1`, which
//! ask `git`; this reads the repository's files instead, so the briefing
//! starts no process.

use std::fs;
use std::path::{Path, PathBuf};

/// The longest name sent; a longer one is not a project name.
const MAX_CHARS: usize = 100;

/// The project name for `dir`, with `home` the user's home folder.
pub(super) fn project_name(dir: &Path, home: Option<&Path>) -> Option<String> {
    // Home and a root name no project even inside a repository (a dotfiles
    // repository at home would otherwise name the user).
    let unnamed = |d: &Path| d.parent().is_none() || home.is_some_and(|h| same_dir(h, d));
    if unnamed(dir) {
        return None;
    }
    let name = match common_dir(dir) {
        Some(common) => {
            // A repository rooted at home or a root names no project, whatever
            // its origin says (a dotfiles repository is the user's own).
            let checkout = checkout_dir(&common)?;
            if unnamed(&checkout) {
                return None;
            }
            match origin_name(&common) {
                Some(name) => name,
                None => {
                    let leaf = checkout.file_name()?.to_string_lossy().into_owned();
                    leaf.strip_suffix(".git").unwrap_or(&leaf).to_string()
                }
            }
        }
        None => dir.file_name()?.to_string_lossy().into_owned(),
    };
    let ok = !name.is_empty()
        && name.chars().count() <= MAX_CHARS
        && !name
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\');
    ok.then_some(name)
}

/// The current directory's project name.
pub(super) fn current() -> Option<String> {
    let dir = std::env::current_dir().ok()?;
    project_name(&dir, dirs::home_dir().as_deref())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let form = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    form(a) == form(b)
}

/// The repository's common git directory: the nearest `.git` above `dir`,
/// a folder or a linked worktree's `gitdir:` file, followed by `commondir`.
pub(super) fn common_dir(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir
        .ancestors()
        .map(|d| d.join(".git"))
        .find(|p| p.exists())?;
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else {
        let text = fs::read_to_string(&dot_git).ok()?;
        let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
        dot_git.parent()?.join(target)
    };
    match fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => Some(git_dir.join(text.trim())),
        Err(_) => Some(git_dir),
    }
}

/// The repository name in `remote.origin.url` (its last value, as `git
/// config --get` reads it): the last path component without trailing `/` or
/// `.git`. None when the origin is a local path (absolute, relative, a drive
/// path or `file://`), whose folder may be the user's, or has no component.
fn origin_name(common: &Path) -> Option<String> {
    let config = fs::read_to_string(common.join("config")).ok()?;
    let mut in_origin = false;
    let mut url = None;
    for raw in config.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            let header = line.trim_start_matches('[').split(']').next().unwrap_or("");
            // The section name ignores case; the quoted subsection does not.
            in_origin =
                header
                    .trim()
                    .split_once(char::is_whitespace)
                    .is_some_and(|(section, sub)| {
                        section.eq_ignore_ascii_case("remote") && sub.trim() == "\"origin\""
                    });
            continue;
        }
        if !in_origin {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("url") {
            url = Some(config_value(value));
        }
    }
    let url = url?;
    let path = remote_path(&url)?;
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let name = path.rsplit(['/', '\\']).next().unwrap_or("");
    (!name.is_empty()).then(|| name.to_string())
}

/// The path part of a remote URL: after the authority of a `scheme://` URL
/// (any scheme but `file`), or after the colon of the scp form `host:path`
/// (a colon before any slash, a host of two or more characters so a drive
/// letter is not one, no backslash). None for anything else, a local path.
fn remote_path(url: &str) -> Option<&str> {
    if let Some((scheme, rest)) = url.split_once("://") {
        let scheme_shaped = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if !scheme_shaped || scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        return rest.split_once('/').map(|(_, path)| path);
    }
    let (host, path) = url.split_once(':')?;
    (host.chars().count() > 1 && !host.contains('/') && !url.contains('\\')).then_some(path)
}

/// A config value: a quoted one without its quotes, else up to an inline
/// `#` or `;` comment, trimmed.
fn config_value(raw: &str) -> String {
    let raw = raw.trim();
    match raw.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or("").to_string(),
        None => raw
            .split(['#', ';'])
            .next()
            .unwrap_or("")
            .trim()
            .to_string(),
    }
}

/// The main checkout's folder (the parent of `<checkout>/.git`), or a bare
/// repository's own folder.
fn checkout_dir(common: &Path) -> Option<PathBuf> {
    let common = fs::canonicalize(common).unwrap_or_else(|_| common.to_path_buf());
    if common.file_name()? == ".git" {
        Some(common.parent()?.to_path_buf())
    } else {
        Some(common)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder under the system temp directory, removed on drop.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("project-name-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn repo(root: &Path, origin: Option<&str>) -> PathBuf {
        let git = root.join(".git");
        fs::create_dir_all(&git).unwrap();
        let mut config = String::from("[core]\n\tbare = false\n");
        if let Some(url) = origin {
            config.push_str(&format!(
                "[remote \"upstream\"]\n\turl = https://example.com/other/wrong.git\n\
                 [remote \"origin\"]\n\turl = {url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
            ));
        }
        fs::write(git.join("config"), config).unwrap();
        git
    }

    #[test]
    fn the_origin_remote_names_the_project_in_every_url_shape() {
        let tmp = Scratch::new();
        for (url, want) in [
            ("https://example.com/owner/Widget-Tool.git", "Widget-Tool"),
            ("https://example.com/owner/Widget-Tool/", "Widget-Tool"),
            ("git@example.com:owner/widget.git", "widget"),
            ("git@example.com:widget.git", "widget"),
            ("ssh://git@example.com:2222/owner/widget", "widget"),
            ("git+ssh://example.com/owner/widget.git", "widget"),
            // A local origin is a path, and its folder may be the user's:
            // the checkout's own name stands instead.
            ("C:\\repos\\widget", "checkout-folder"),
            ("C:/repos/widget.git", "checkout-folder"),
            ("/srv/git/widget.git", "checkout-folder"),
            ("/c/Users/<user>", "checkout-folder"),
            ("file:///srv/git/widget.git", "checkout-folder"),
            ("FILE://localhost/c/Users/<user>", "checkout-folder"),
            ("../widget", "checkout-folder"),
            ("./a:b/widget", "checkout-folder"),
            ("\\\\server\\share\\widget", "checkout-folder"),
            ("https://example.com", "checkout-folder"),
        ] {
            let root = tmp.path().join("checkout-folder");
            let _ = fs::remove_dir_all(&root);
            repo(&root, Some(url));
            let sub = root.join("src");
            fs::create_dir_all(&sub).unwrap();
            assert_eq!(project_name(&sub, None).as_deref(), Some(want), "{url}");
        }
    }

    #[test]
    fn without_a_remote_the_main_checkout_folder_names_it() {
        let tmp = Scratch::new();
        let root = tmp.path().join("my-project");
        repo(&root, None);
        assert_eq!(project_name(&root, None).as_deref(), Some("my-project"));
    }

    #[test]
    fn a_linked_worktree_gives_its_main_checkouts_name_not_its_own_folder() {
        let tmp = Scratch::new();
        let main = tmp.path().join("Main-Checkout");
        let git = repo(&main, None);
        let wt_git = git.join("worktrees").join("t3-0123abcd");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        let wt = tmp.path().join("worktrees").join("t3-0123abcd");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        assert_eq!(project_name(&wt, None).as_deref(), Some("Main-Checkout"));
        // With an origin, the remote's name wins for the worktree too.
        repo(&main, Some("https://example.com/owner/Remote-Name.git"));
        assert_eq!(project_name(&wt, None).as_deref(), Some("Remote-Name"));
    }

    #[test]
    fn outside_a_repository_the_folder_names_it_but_never_home_or_a_root() {
        let tmp = Scratch::new();
        let home = tmp.path().join("home");
        let docs = home.join("Downloads");
        fs::create_dir_all(&docs).unwrap();
        assert_eq!(
            project_name(&docs, Some(&home)).as_deref(),
            Some("Downloads")
        );
        assert_eq!(project_name(&home, Some(&home)), None);
        let root = docs.ancestors().last().unwrap();
        assert_eq!(project_name(root, Some(&home)), None);
    }

    #[test]
    fn a_name_that_is_not_name_shaped_is_not_sent() {
        let tmp = Scratch::new();
        let root = tmp.path().join("plain");
        repo(
            &root,
            Some(&format!("https://example.com/{}", "x".repeat(101))),
        );
        assert_eq!(project_name(&root, None), None);
        repo(&root, Some("https://example.com/owner/bad\u{7}name"));
        assert_eq!(project_name(&root, None), None);
    }

    /// A repository rooted at home (dotfiles) names no project from home or
    /// below, whatever its origin, since it is the user's own.
    #[test]
    fn a_repository_at_home_never_sends_the_home_folders_name() {
        let tmp = Scratch::new();
        let home = tmp.path().join("someone");
        let sub = home.join(".config");
        fs::create_dir_all(&sub).unwrap();
        repo(&home, None);
        assert_eq!(project_name(&home, Some(&home)), None);
        assert_eq!(project_name(&sub, Some(&home)), None);
        repo(&home, Some("https://example.com/someone/dotfiles.git"));
        assert_eq!(project_name(&home, Some(&home)), None);
        assert_eq!(project_name(&sub, Some(&home)), None);
        repo(&home, Some("/c/Users/<user>"));
        assert_eq!(project_name(&sub, Some(&home)), None);
    }

    /// `git config --get` semantics: the last `url` of `[remote "origin"]`
    /// (subsection case matters), quotes and inline comments removed, every
    /// trailing `/` dropped; an origin with no last component falls back to
    /// the checkout's name.
    #[test]
    fn the_origin_url_is_read_as_git_reads_it() {
        let tmp = Scratch::new();
        let root = tmp.path().join("checkout-folder");
        let git = repo(&root, None);
        for (config, want) in [
            (
                "[remote \"origin\"]\n\turl = https://example.com/o/first.git\n\turl = https://example.com/o/second.git\n",
                "second",
            ),
            (
                "[remote \"ORIGIN\"]\n\turl = https://example.com/o/shouty.git\n",
                "checkout-folder",
            ),
            (
                "[Remote \"origin\"]\n\turl = https://example.com/o/widget.git # moved\n",
                "widget",
            ),
            (
                "[remote \"origin\"]\n\turl = \"https://example.com/o/quoted.git\"\n",
                "quoted",
            ),
            (
                "[remote \"origin\"]\n\turl = https://example.com/o/repo//\n",
                "repo",
            ),
            (
                "[remote \"origin\"]\n\turl = git@example.com:\n",
                "checkout-folder",
            ),
        ] {
            fs::write(git.join("config"), config).unwrap();
            assert_eq!(project_name(&root, None).as_deref(), Some(want), "{config}");
        }
    }
}
