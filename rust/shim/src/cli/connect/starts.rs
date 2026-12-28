//! The folders that a session of Claude Code or of Codex starts in, as far as
//! this computer knows them. Both list a repository once, by its main folder,
//! and use the settings of the folder that a session starts in: that can be any
//! subfolder of the main folder or of a linked worktree. A folder outside a
//! repository, and a repository inside another one, are listed by themselves.
//! (Claude Code 2.1.358 and Codex 0.180.0 on 26 December 2026.)
//!
//! Claude Code does not list the folder of a run that nobody attends
//! (`claude -p`). It keeps a record of each session, which names the folder.
use super::files;
use crate::cli::project_name;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The most folders of one repository that are looked at, its worktrees
/// included; those nearest to the top come first. 52,000 with 10 files each
/// took a second on 26 December 2026, on a local disk.
#[cfg(not(test))]
const MOST: usize = 50_000;
#[cfg(test)]
const MOST: usize = 300;

/// The longest search of one repository, and of the records of sessions: a
/// folder can lie on a slow network.
const LONGEST: Duration = Duration::from_secs(30);
/// One that took this long is not repeated in the same run.
const SLOW: Duration = Duration::from_secs(2);

/// The repository of a folder.
#[derive(Default)]
pub(in crate::cli) struct Repository {
    /// Its main folder, or git's own folder where it has none.
    pub main: PathBuf,
    /// The top of each worktree, and the folders below them with a file that
    /// `connect` looks for.
    pub folders: Vec<PathBuf>,
    /// It has more folders than were looked at.
    pub cut: bool,
    slow: bool,
    /// What cannot be read, and why.
    pub unread: Vec<String>,
}

/// The folders that the records of sessions name.
struct Records {
    folders: Rc<Vec<PathBuf>>,
    /// Where they are, when they could not all be read in time.
    cut: Option<PathBuf>,
    slow: bool,
}

/// What was found, kept while the run looks at the same places.
#[derive(Default)]
pub(in crate::cli) struct Starts {
    /// By git's own folder and the main one: a worktree can lead to another main
    /// folder than the checkout itself.
    walked: RefCell<BTreeMap<(PathBuf, PathBuf), Rc<Repository>>>,
    recorded: RefCell<Option<Records>>,
}

/// A path as it is without links, and as a person writes it.
fn plain(path: &Path) -> Option<PathBuf> {
    let path = std::fs::canonicalize(path).ok()?;
    Some(super::paths::strip_verbatim(path))
}

/// The common git folder of `folder` and the main folder of its repository. The
/// two are the same where there is no main folder. (Claude Code 2.1.358 on 27
/// December 2026.)
fn repository(folder: &Path) -> Option<(PathBuf, PathBuf)> {
    let is_git = |dir: &Path| dir.join("HEAD").is_file() && dir.join("objects").is_dir();
    let Some(top) = folder.ancestors().find(|dir| dir.join(".git").exists()) else {
        // One without a working folder is listed by its own.
        let bare = plain(folder).filter(|dir| is_git(dir))?;
        return Some((bare.clone(), bare));
    };
    let common = plain(&project_name::common_dir(folder)?)?;
    // Only a linked worktree leads away from the folder with `.git` in it.
    let linked = std::fs::read_to_string(top.join(".git")).is_ok_and(|text| {
        let own = text
            .lines()
            .next()
            .and_then(|line| line.strip_prefix("gitdir:"));
        own.is_some_and(|own| top.join(own.trim()).join("commondir").is_file())
    });
    let main = if !linked {
        plain(top)?
    } else if common.file_name().is_some_and(|name| name == ".git") {
        common.parent()?.to_owned()
    } else {
        common.clone()
    };
    Some((common, main))
}

/// The folders of the linked worktrees of the repository at `common`.
fn worktrees(common: &Path, unread: &mut Vec<String>) -> Vec<PathBuf> {
    let list = common.join("worktrees");
    let entries = match std::fs::read_dir(&list) {
        Ok(entries) => entries,
        Err(error) => {
            if list.is_dir() {
                unread.push(format!(
                    "{} cannot be read ({})",
                    list.display(),
                    files::os_error_name(&error)
                ));
            }
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        // One that was removed by hand is still listed.
        if let Ok(text) = std::fs::read_to_string(entry.path().join("gitdir"))
            && let Some(top) = entry.path().join(text.trim()).parent().and_then(plain)
        {
            found.push(top);
        }
    }
    found.sort();
    found
}

/// Search `tops` and what is below them, level by level, for as long as `most`;
/// with `others`, in the repositories inside them as well.
fn walk(tops: Vec<PathBuf>, others: bool, most: Duration, found: &mut Repository) {
    let started = Instant::now();
    let known: BTreeSet<PathBuf> = tops.iter().cloned().collect();
    let mut next: VecDeque<PathBuf> = known.iter().cloned().collect();
    let mut looked = 0;
    while let Some(dir) = next.pop_front() {
        found.slow = started.elapsed() > SLOW;
        if looked == MOST || started.elapsed() > most {
            found.cut = true;
            return;
        }
        looked += 1;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            // The files in it may be readable all the same.
            found.folders.push(dir);
            continue;
        };
        let mut below = Vec::new();
        let mut named = false;
        // Another repository, or a folder that a program fills by itself: a
        // cache (it has the tag for that) or a Python environment.
        let mut other = false;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let is = |text: &str| name.eq_ignore_ascii_case(text);
            other |= (is(".git") && !others) || is("CACHEDIR.TAG") || is("pyvenv.cfg");
            named |= is(".claude") || is(".mcp.json") || is(".codex");
            if !is(".git")
                && !is("node_modules")
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                below.push(entry.path());
            }
        }
        if other && !known.contains(&dir) {
            continue;
        }
        below.retain(|dir| !known.contains(dir));
        below.sort();
        next.extend(below);
        // What lies above a top counts for it, whatever it has itself.
        if named || known.contains(&dir) {
            found.folders.push(dir);
        }
    }
}

impl Starts {
    /// Look again from here on. What a slow search found stays, and only the
    /// files there are read again.
    pub(in crate::cli) fn forget(&self) {
        self.walked.borrow_mut().retain(|_, found| found.slow);
        self.recorded.borrow_mut().take_if(|found| !found.slow);
    }

    /// The repository of `folder`, searched when a session can start anywhere in
    /// it; `None` outside one.
    pub(in crate::cli) fn repository(&self, folder: &Path) -> Option<Rc<Repository>> {
        let (common, main) = repository(folder)?;
        Some(self.walked((common.clone(), main.clone()), || {
            let mut unread = Vec::new();
            let mut tops = worktrees(&common, &mut unread);
            // One without a working folder has nothing to start in.
            if main != common {
                tops.push(main);
            }
            (tops, false, unread)
        }))
    }

    /// Everything below `folder`, whatever repositories it is in or has inside.
    pub(in crate::cli) fn below(&self, folder: &Path) -> Rc<Repository> {
        let key = (PathBuf::new(), folder.to_owned());
        self.walked(key, || (vec![folder.to_owned()], true, Vec::new()))
    }

    fn walked(
        &self,
        key: (PathBuf, PathBuf),
        tops: impl FnOnce() -> (Vec<PathBuf>, bool, Vec<String>),
    ) -> Rc<Repository> {
        if let Some(known) = self.walked.borrow().get(&key) {
            return Rc::clone(known);
        }
        let (tops, others, unread) = tops();
        let mut found = Repository {
            main: key.1.clone(),
            unread,
            ..Repository::default()
        };
        walk(tops, others, LONGEST, &mut found);
        let found = Rc::new(found);
        self.walked.borrow_mut().insert(key, Rc::clone(&found));
        found
    }

    /// The main folder of the repository that `folder` is in, whose local
    /// settings count there as well.
    pub(in crate::cli) fn main_of(folder: &Path) -> Option<PathBuf> {
        let (common, main) = repository(folder)?;
        (main != common).then_some(main)
    }

    /// The folders that Claude Code's records of its sessions name; `records`
    /// has a folder for each of them.
    pub(in crate::cli) fn recorded(&self, records: &Path) -> Rc<Vec<PathBuf>> {
        if let Some(known) = &*self.recorded.borrow() {
            return Rc::clone(&known.folders);
        }
        let started = Instant::now();
        let list = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten();
        // Two folders can share one for their records (`a/b` and `a-b`), so each
        // record counts.
        let files = list(records).flat_map(|folder| list(&folder.path()));
        let sessions = files
            .map(|file| file.path())
            .filter(|file| file.extension().is_some_and(|kind| kind == "jsonl"));
        let mut found = BTreeSet::new();
        let mut cut = false;
        for file in sessions {
            let in_time = || started.elapsed() < LONGEST;
            found.extend(started_in(&file, in_time));
            if !in_time() {
                cut = true;
                break;
            }
        }
        let folders = Rc::new(found.into_iter().collect());
        *self.recorded.borrow_mut() = Some(Records {
            folders: Rc::clone(&folders),
            cut: cut.then(|| records.to_owned()),
            slow: started.elapsed() > SLOW,
        });
        folders
    }

    /// What could not be read, and why.
    pub(in crate::cli) fn unread(&self) -> Vec<String> {
        let walked = self.walked.borrow();
        let unread = walked.values().flat_map(|found| found.unread.clone());
        unread.collect()
    }

    /// What is too large to be looked at as a whole.
    pub(in crate::cli) fn cut(&self) -> Vec<PathBuf> {
        let walked = self.walked.borrow();
        let cut = walked.values().filter(|found| found.cut);
        let recorded = self.recorded.borrow();
        let records = recorded.iter().filter_map(|found| found.cut.clone());
        cut.map(|found| found.main.clone()).chain(records).collect()
    }
}

/// The folder that the session of this record started in: nothing else of it is
/// kept.
fn started_in(record: &Path, in_time: impl Fn() -> bool) -> Option<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Line {
        cwd: Option<PathBuf>,
    }
    let file = std::fs::File::open(record).ok()?;
    let mut lines = BufReader::new(file)
        .split(b'\n')
        .map_while(Result::ok)
        .take_while(|_| in_time());
    lines.find_map(|line| serde_json::from_slice::<Line>(&line).ok()?.cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let folder =
                std::env::temp_dir().join(format!("connect-starts-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&folder).unwrap();
            Self(plain(&folder).unwrap())
        }
        fn put(&self, file: &str, text: &str) -> PathBuf {
            let path = self.0.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path.parent().unwrap().to_owned()
        }
        fn at(&self, folder: &str) -> PathBuf {
            self.0.join(folder)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The files that git writes for a repository and for a worktree of it.
    fn repository_with_a_worktree(home: &Folder, git: &str, worktree: &str, relative: bool) {
        home.put(&format!("{git}/HEAD"), "ref: refs/heads/main\n");
        std::fs::create_dir_all(home.at(git).join("objects")).unwrap();
        let own = format!("{git}/worktrees/w");
        let link = home.at(worktree).join(".git");
        let link = if relative {
            format!("../../../../{worktree}/.git")
        } else {
            link.to_str().unwrap().to_owned()
        };
        home.put(&format!("{own}/gitdir"), &format!("{link}\n"));
        home.put(&format!("{own}/commondir"), "../..\n");
        let to = home.at(&own);
        home.put(
            &format!("{worktree}/.git"),
            &format!("gitdir: {}\n", to.to_str().unwrap()),
        );
    }

    #[test]
    fn a_repository_is_searched_with_its_worktrees_and_not_with_what_is_no_part_of_it() {
        for relative in [false, true] {
            let home = Folder::new();
            repository_with_a_worktree(&home, "app/.git", "fix", relative);
            for file in [
                "app/a/b/.claude/settings.json",
                "app/.mcp.json",
                "fix/c/.codex/config.toml",
                // Not the repository's own.
                "app/other/.git/HEAD",
                "app/other/.mcp.json",
                "app/other/x/.mcp.json",
                "app/node_modules/x/.mcp.json",
                "app/target/CACHEDIR.TAG",
                "app/target/x/.mcp.json",
                "app/env/pyvenv.cfg",
                "app/env/x/.mcp.json",
                "beside/.mcp.json",
            ] {
                home.put(file, "{}");
            }
            // A worktree that was removed by hand.
            home.put("app/.git/worktrees/gone/gitdir", "/none/here/.git\n");
            let starts = Starts::default();
            for from in ["app", "app/a", "fix", "fix/c"] {
                let found = starts.repository(&home.at(from)).unwrap();
                assert_eq!(found.main, home.at("app"), "{from}");
                assert_eq!(Starts::main_of(&home.at(from)), Some(home.at("app")));
                let mut folders = found.folders.clone();
                folders.sort();
                // Each top counts for what lies above it, with files or without.
                let expected = ["app", "app/a/b", "fix", "fix/c"].map(|folder| home.at(folder));
                assert_eq!(folders, expected, "{from}");
                assert!(!found.cut && found.unread.is_empty());
            }
            // The one inside it is a repository of its own.
            let other = starts.repository(&home.at("app/other/x")).unwrap();
            assert_eq!(other.main, home.at("app/other"));
            assert!(starts.repository(&home.at("beside")).is_none());
            // What is new counts when the run looks again.
            home.put("fix/d/.mcp.json", "{}");
            let count = || starts.repository(&home.at("app")).unwrap().folders.len();
            assert_eq!(count(), 4);
            starts.forget();
            assert_eq!(count(), 5);
        }
    }

    #[test]
    fn a_worktree_of_a_bare_repository_and_a_submodule_are_found_as_they_are_listed() {
        let home = Folder::new();
        repository_with_a_worktree(&home, "bare.git", "work", false);
        home.put("work/sub/.mcp.json", "{}");
        for from in ["bare.git", "work", "work/sub"] {
            let found = Starts::default().repository(&home.at(from)).unwrap();
            assert_eq!(found.main, home.at("bare.git"), "{from}");
            let expected = [home.at("work"), home.at("work/sub")];
            assert_eq!(found.folders, expected, "{from}");
            // It has no local settings that count elsewhere.
            assert_eq!(Starts::main_of(&home.at(from)), None, "{from}");
        }
        home.put("app/.git/modules/part/HEAD", "ref: refs/heads/main\n");
        home.put("app/part/.git", "gitdir: ../.git/modules/part\n");
        home.put("app/part/x/.mcp.json", "{}");
        let found = Starts::default()
            .repository(&home.at("app/part/x"))
            .unwrap();
        assert_eq!(found.main, home.at("app/part"));
        let expected = [home.at("app/part"), home.at("app/part/x")];
        assert_eq!(found.folders, expected);
    }

    /// The main folder is the one with `.git` in it, wherever the files of git
    /// itself lie. A linked worktree leads to those: beside a folder named `.git`
    /// is its main folder, and else it has none.
    #[test]
    fn the_main_folder_is_found_wherever_git_keeps_its_own_files() {
        let home = Folder::new();
        // `git init --separate-git-dir`, with a name that looks like a main one.
        repository_with_a_worktree(&home, "store/.git", "wt", false);
        home.put("work/.git", "gitdir: ../store/.git\n");
        home.put("work/sub/.mcp.json", "{}");
        // A folder without files of its own, with git's beside its worktrees.
        repository_with_a_worktree(&home, "proj/.bare", "proj/feat", false);
        home.put("proj/.git", "gitdir: ./.bare\n");
        home.put("proj/feat/x/.mcp.json", "{}");
        for turned in [false, true] {
            let starts = Starts::default();
            let mut cases = vec![
                ("work", Some("work"), "work/sub"),
                ("work/sub", Some("work"), "work/sub"),
                ("wt", Some("store"), "wt"),
                ("store", Some("store"), "wt"),
                ("proj", Some("proj"), "proj/feat/x"),
                ("proj/.bare", Some("proj"), "proj/feat/x"),
                ("proj/feat", None, "proj/feat/x"),
            ];
            if turned {
                cases.reverse();
            }
            for (from, main, found) in cases {
                let main = main.map(|main| home.at(main));
                assert_eq!(Starts::main_of(&home.at(from)), main, "{from}");
                let folders = &starts.repository(&home.at(from)).unwrap().folders;
                assert!(folders.contains(&home.at(found)), "{from}: {folders:?}");
            }
        }
    }

    #[test]
    fn a_very_large_repository_is_searched_from_the_top_and_named() {
        let home = Folder::new();
        home.put("app/.git/HEAD", "");
        home.put("app/z/.mcp.json", "{}");
        for number in 0..MOST {
            std::fs::create_dir_all(home.at(&format!("app/a/{number:04}"))).unwrap();
        }
        home.put(&format!("app/a/{:04}/.mcp.json", MOST - 1), "{}");
        let starts = Starts::default();
        let found = starts.repository(&home.at("app")).unwrap();
        assert!(found.cut);
        assert_eq!(found.folders, [home.at("app"), home.at("app/z")]);
        assert_eq!(starts.cut(), [home.at("app")]);
        // One that takes too long ends as well, and is not repeated.
        let mut late = Repository::default();
        walk(vec![home.at("app")], false, Duration::ZERO, &mut late);
        assert!(late.cut && late.folders.is_empty());
        late.slow = true;
        let starts = Starts::default();
        starts
            .walked
            .borrow_mut()
            .insert(("slow".into(), "slow".into()), Rc::new(late));
        starts.forget();
        assert_eq!(starts.cut().len(), 1);
    }

    #[test]
    fn the_records_of_sessions_name_the_folder_each_started_in() {
        let home = Folder::new();
        let line = |folder: &str| serde_json::json!({"type": "user", "cwd": folder}).to_string();
        let first = format!(
            "{}\nnot json\n{}\n{}\n",
            "{\"type\":\"mode\"}",
            line("/a/b"),
            line("/c")
        );
        home.put("projects/-a-b/1.jsonl", &first);
        home.put("projects/-d/2.jsonl", &line("/d"));
        home.put("projects/-e/3.jsonl", "{}\n");
        home.put("projects/-e/note.txt", &line("/e"));
        // Two folders whose records have one name, behind many without a folder,
        // and a first line that is very long.
        for number in 0..10 {
            home.put(&format!("projects/-f-g/{number}.jsonl"), "{}\n");
        }
        home.put("projects/-f-g/98.jsonl", &line("/f/g"));
        home.put("projects/-f-g/99.jsonl", &line("/f-g"));
        let long = serde_json::json!({"text": "x".repeat(3 << 20), "cwd": "/h"}).to_string();
        home.put("projects/-h/1.jsonl", &long);
        let starts = Starts::default();
        let found = starts.recorded(&home.at("projects"));
        let expected = ["/a/b", "/d", "/f-g", "/f/g", "/h"].map(PathBuf::from);
        let expected: BTreeSet<PathBuf> = expected.into();
        assert_eq!(found.iter().cloned().collect::<BTreeSet<_>>(), expected);
        assert!(Starts::default().recorded(&home.at("none")).is_empty());
    }
}
