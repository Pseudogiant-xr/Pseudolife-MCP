//! The session's project, by name only, for the briefing (issue #1515): the
//! daemon shows the lessons that fit it. The origin remote's repository
//! name, else the main checkout's folder name (a linked worktree gives its
//! main checkout's), else the folder's own name. Never a path, and nothing
//! for the home folder or a filesystem root. Same rule as the plugin's
//! `session-start.sh` and `lifecycle.ps1`, which ask `git`; this reads the
//! repository's files instead, so the briefing starts no process.

use std::fs;
use std::path::{Path, PathBuf};

/// The longest name sent; a longer one is not a project name.
const MAX_CHARS: usize = 100;

/// The project name for `dir`, with `home` the user's home folder.
pub(super) fn project_name(dir: &Path, home: Option<&Path>) -> Option<String> {
    let name = match common_dir(dir) {
        Some(common) => origin_name(&common).or_else(|| checkout_name(&common))?,
        None => {
            if dir.parent().is_none() || home.is_some_and(|h| same_dir(h, dir)) {
                return None;
            }
            dir.file_name()?.to_string_lossy().into_owned()
        }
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
fn common_dir(dir: &Path) -> Option<PathBuf> {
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

/// The last component of `remote.origin.url` in the repository's config,
/// without a trailing `/` or `.git`.
fn origin_name(common: &Path) -> Option<String> {
    let config = fs::read_to_string(common.join("config")).ok()?;
    let mut in_origin = false;
    for raw in config.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            let header: String = line
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            in_origin = header.eq_ignore_ascii_case("remote \"origin\"");
            continue;
        }
        if !in_origin {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("url") {
            continue;
        }
        let url = value.trim().trim_matches('"');
        let url = url.trim_end_matches('/');
        let url = url.strip_suffix(".git").unwrap_or(url);
        let name = url.rsplit(['/', '\\', ':']).next().unwrap_or("");
        return (!name.is_empty()).then(|| name.to_string());
    }
    None
}

/// The main checkout's folder name (`<checkout>/.git`), or a bare
/// repository's own name without `.git`.
fn checkout_name(common: &Path) -> Option<String> {
    let common = fs::canonicalize(common).unwrap_or_else(|_| common.to_path_buf());
    let leaf = common.file_name()?.to_string_lossy().into_owned();
    if leaf == ".git" {
        Some(common.parent()?.file_name()?.to_string_lossy().into_owned())
    } else {
        Some(leaf.strip_suffix(".git").unwrap_or(&leaf).to_string())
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
            ("C:\\repos\\widget", "widget"),
            ("/srv/git/widget.git", "widget"),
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
}
