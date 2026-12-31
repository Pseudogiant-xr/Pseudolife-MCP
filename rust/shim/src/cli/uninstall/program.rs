//! The program: its earlier versions first, then the launcher, the version
//! that is running this, and the way to it from the command line.
//!
//! Until the launcher goes, the same command goes on from where a run
//! stopped. After it nothing starts Pseudolife any more, and what a run that
//! stops there leaves is files without a use: the guide names their folder,
//! and an install or the next run of any copy of this program finishes it.
//!
//! A program that runs keeps its file on Windows. The file can be renamed,
//! so it moves into a folder of its own beside the others, and a small
//! command removes that folder once nothing runs from it any more.
use super::apps::{remove_file, remove_folder};
use super::{Machine, Plan};
use crate::runtime::{self, BINARY, Layout};
use std::path::{Path, PathBuf};

pub(super) const GROUP: &str = "Program";

/// Files in the launcher's folder that an install writes beside it.
fn beside_launcher(layout: &Layout, name: &str) -> bool {
    let launcher = layout
        .launcher
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    name == format!("{launcher}.json")
        || name.starts_with(&format!("{launcher}.old-native-"))
        || name.starts_with(".native-launcher-")
        || name.starts_with(".python-launcher-record.old-native-")
}

/// Whether the program is where an install puts it by itself, in folders
/// that are ours. Anywhere else the user chose the folder
/// (`PSEUDOLIFE_SHIM_RUNTIMES` and `PSEUDOLIFE_SHIM_LAUNCHER`, or a link), so
/// a name alone proves nothing there, and no folder goes for being empty.
fn own_place(layout: &Layout) -> bool {
    let Some(base) = layout.root.parent() else {
        return false;
    };
    let bin = base.join("bin");
    base.file_name()
        .is_some_and(|name| name == "pseudolife-mcp")
        && layout.root == base.join("runtimes")
        && layout.launcher == bin.join(BINARY)
        && [base, &layout.root, &bin].iter().all(|folder| {
            !std::fs::symlink_metadata(folder).is_ok_and(|meta| runtime::redirect(&meta))
        })
}

/// Whether the folder holds the record that an install writes into each
/// version.
fn marked(folder: &Path) -> bool {
    let record = folder.join(runtime::MARKER);
    runtime::plain_file(&record)
        && std::fs::read(record)
            .is_ok_and(|text| serde_json::from_slice::<runtime::Marker>(&text).is_ok())
}

/// The versions' folders, and what an update left of one.
fn versions(layout: &Layout) -> Vec<PathBuf> {
    let ours = own_place(layout);
    let mut found = entries(&layout.root, version);
    found.retain(|folder| {
        super::apps::link_to(&layout.root, folder).is_none() && (ours || marked(folder))
    });
    found
}

/// Whether the file beside the launcher is the record of the earlier Python
/// client, which names the folder of the versions.
fn python_record(layout: &Layout, file: &Path) -> bool {
    std::fs::read(file)
        .ok()
        .and_then(|text| serde_json::from_slice::<serde_json::Value>(&text).ok())
        .and_then(|record| Some(PathBuf::from(record.get("root")?.as_str()?)))
        .is_some_and(|root| runtime::same_path(&root, &layout.root))
}

/// What an install wrote beside the launcher.
fn beside(layout: &Layout) -> Vec<PathBuf> {
    let ours = own_place(layout);
    let bin = layout.launcher.parent().unwrap_or(Path::new(""));
    let mut found = entries(bin, |name| beside_launcher(layout, name));
    found.retain(|file| {
        let record = file.extension().is_some_and(|kind| kind == "json");
        ours || !record || python_record(layout, file)
    });
    found
}

/// A version's folder, or what an update left of one, by its name.
fn version(name: &str) -> bool {
    let number = name.split('.').next().unwrap_or_default();
    runtime::sequence(number).is_some()
        && (name == number || name[number.len()..].starts_with(".removing-native-"))
}

fn lock_file(name: &str) -> bool {
    name == ".native-update.lock"
        || name
            .strip_prefix(".in-use-")
            .and_then(|name| name.strip_suffix(".lock"))
            .is_some_and(|name| runtime::sequence(name).is_some())
}

/// A folder that [`remove_program`] made.
fn aside(name: &str) -> bool {
    name.strip_prefix(".removing-")
        .is_some_and(|id| id.len() == 32 && uuid::Uuid::parse_str(id).is_ok())
}

fn entries(folder: &Path, wanted: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            wanted(&entry.file_name().to_string_lossy()).then(|| entry.path())
        })
        .collect();
    found.sort();
    found
}

/// The version that the launcher starts now.
fn current(layout: &Layout) -> Option<PathBuf> {
    runtime::current_runtime(layout).map(|runtime| runtime.path)
}

fn earlier(layout: &Layout) -> Vec<PathBuf> {
    let current = current(layout);
    versions(layout)
        .into_iter()
        .filter(|path| current.as_ref() != Some(path))
        .collect()
}

/// Whether the launcher is one that an installer of ours wrote: this
/// program, or the earlier Python client's, which has a record beside it.
fn launcher_is_ours(layout: &Layout) -> bool {
    !runtime::launcher_is_foreign(layout)
        || beside(layout)
            .iter()
            .any(|file| file.extension().is_some_and(|kind| kind == "json"))
}

pub(super) fn add<'a>(machine: &'a Machine, plan: &mut Plan<'a>) {
    let layout = &machine.layout;
    let launcher = std::fs::symlink_metadata(&layout.launcher).is_ok();
    if launcher && !launcher_is_ours(layout) {
        plan.stays(
            GROUP,
            format!(
                "{} (it is not this program)",
                machine.shown(&layout.launcher)
            ),
        );
    }
    let base = layout.root.parent().unwrap_or(&layout.root);
    let bin = layout.launcher.parent().unwrap_or(Path::new(""));
    let place = if own_place(layout) {
        base
    } else {
        &layout.root
    };
    // An overridden layout can lie in any folder of the user's.
    if base.join("bin") == bin {
        let others = entries(base, |name| {
            !matches!(name, "bin" | "runtimes" | "extractor-settings")
                && !super::files::LOCKS.contains(&name)
        });
        for path in others {
            plan.stays(
                GROUP,
                format!(
                    "{} (it belongs to a memory bank, or is not Pseudolife's)",
                    machine.shown(&path)
                ),
            );
        }
    }
    if !earlier(layout).is_empty() {
        plan.step(GROUP, "its earlier versions", move || {
            // What an earlier run moved out of the way can still be in use.
            for folder in entries(&layout.root, aside) {
                let _ = remove_folder(&layout.root, &folder);
            }
            earlier(layout)
                .iter()
                .try_for_each(|path| remove_version(layout, path))
        });
    }
    if (launcher && launcher_is_ours(layout))
        || current(layout).is_some()
        || !beside(layout).is_empty()
    {
        plan.step(
            GROUP,
            format!("the program in {}", machine.shown(place)),
            move || {
                if launcher_is_ours(layout) {
                    // The last look before Codex could no longer start.
                    // `codex mcp add` in another window waits for no lock.
                    if let Some(why) = super::codex::needs_program(machine) {
                        return Err(why);
                    }
                    remove_program(layout, &layout.launcher)?;
                    crate::fault::point();
                }
                for path in beside(layout) {
                    remove_program(layout, &path)?;
                }
                for path in versions(layout) {
                    remove_version(layout, &path)?;
                }
                Ok(())
            },
        );
    }
    if let Some(link) = link(layout) {
        plan.step(
            GROUP,
            format!("the command {}", machine.shown(&link)),
            move || {
                // Looked at again: it can lead elsewhere by now.
                match self::link(layout) {
                    Some(link) => remove_file(&link),
                    None => Ok(()),
                }
            },
        );
    }
    #[cfg(windows)]
    if layout.user_path && path::listed(layout) {
        plan.step(GROUP, "its folder in your PATH", move || {
            path::remove(layout)
        });
    }
}

/// How many programs of ours run besides this one and its launcher.
pub(super) fn others_running(layout: &Layout) -> usize {
    let Ok(evidence) = runtime::collect_evidence(layout) else {
        return 0;
    };
    let me = std::process::id();
    let parent = evidence.processes.iter().find(|p| p.0 == me).map(|p| p.1);
    // On Linux a process can be in the list twice.
    let others: std::collections::BTreeSet<u32> = evidence
        .processes
        .iter()
        .filter(|(pid, _, image)| {
            *pid != me
                && Some(*pid) != parent
                && (image.starts_with(&layout.root) || runtime::same_path(image, &layout.launcher))
        })
        .map(|process| process.0)
        .collect();
    others.len()
}

/// The link in the user's folder for commands, when it leads to our launcher.
fn link(layout: &Layout) -> Option<PathBuf> {
    let link = layout.user_bin.as_ref()?.join(BINARY);
    let meta = std::fs::symlink_metadata(&link).ok()?;
    if !meta.file_type().is_symlink() {
        return None;
    }
    // Also when the launcher is gone already: a run that was stopped.
    let target = std::fs::read_link(&link).ok()?;
    (target == layout.launcher || runtime::same_path(&link, &layout.launcher)).then_some(link)
}

/// Removes a version's folder. Its program can be running. It goes first, so
/// that what a run that is stopped here leaves still holds its record.
fn remove_version(layout: &Layout, folder: &Path) -> Result<(), String> {
    let program = folder.join(BINARY);
    if super::apps::link_to(&layout.root, &program).is_none() && program.is_file() {
        remove_program(layout, &program)?;
        crate::fault::point();
    }
    remove_folder(&layout.root, folder)?;
    crate::fault::point();
    Ok(())
}

/// Removes one program file, or moves it out of the way while it runs.
fn remove_program(layout: &Layout, file: &Path) -> Result<(), String> {
    let refused = match remove_file(file) {
        Ok(()) => return Ok(()),
        Err(why) => why,
    };
    if !cfg!(windows) {
        return Err(refused);
    }
    let away = entries(&layout.root, aside)
        .into_iter()
        .find(|folder| folder.is_dir())
        .unwrap_or_else(|| {
            layout
                .root
                .join(format!(".removing-{}", uuid::Uuid::new_v4().simple()))
        });
    std::fs::create_dir_all(&away).map_err(|why| format!("{}: {why}", away.display()))?;
    runtime::rename_retry(
        file,
        &away.join(format!("{}.exe", uuid::Uuid::new_v4().simple())),
    )
    .map_err(|why| format!("{refused}, and it could not be moved: {why}"))
}

/// Whether lock files are left where no program is any more.
pub(super) fn locks_left(machine: &Machine) -> bool {
    super::files::locks_left(machine) || !entries(&machine.layout.root, lock_file).is_empty()
}

/// What a run could not remove after the launcher was gone. Never the folder
/// that holds these: a memory bank can be in there.
pub(super) fn left(layout: &Layout) -> Vec<String> {
    let mut left = beside(layout);
    left.extend(versions(layout));
    left.extend(entries(&layout.root, aside));
    left.extend(link(layout));
    #[allow(unused_mut)]
    let mut left: Vec<_> = left.iter().map(|path| path.display().to_string()).collect();
    #[cfg(windows)]
    if layout.user_path && path::listed(layout) {
        let bin = layout.launcher.parent().unwrap_or(Path::new(""));
        left.push(format!("{} in your user PATH", bin.display()));
    }
    left
}

/// The last files and the empty folders, after both locks are released.
/// Says what is left, when something is.
pub(super) fn finish(machine: &Machine) -> Option<String> {
    super::files::finish(machine);
    let layout = &machine.layout;
    for left in entries(&layout.root, |name| lock_file(name) || aside(name)) {
        let _ = remove_folder(&layout.root, &left);
    }
    if !own_place(layout) {
        // The folders are the user's, also when nothing is left in them.
        let left = entries(&layout.root, |name| aside(name) || lock_file(name));
        let left: Vec<_> = left.iter().map(|path| path.display().to_string()).collect();
        return (!left.is_empty()).then(|| {
            format!(
                "Close the apps that still run Pseudolife, then delete what they kept in use: {}",
                left.join(", ")
            )
        });
    }
    let bin = layout.launcher.parent().map(Path::to_owned);
    let base = layout.root.parent().map(Path::to_owned);
    // Each only goes when it is empty.
    for folder in [Some(layout.root.clone()), bin, base.clone()]
        .into_iter()
        .flatten()
    {
        let _ = std::fs::remove_dir(folder);
    }
    if entries(&layout.root, |name| aside(name) || lock_file(name)).is_empty() {
        return None;
    }
    let shown = layout.root.display();
    if !cfg!(windows) {
        return Some(format!(
            "Delete the folder {shown} yourself; it could not be removed."
        ));
    }
    #[cfg(windows)]
    if later::start(layout).is_ok() {
        return Some(format!(
            "Windows removes the last files, in {shown}, a moment after this command ends. An app that still runs Pseudolife keeps its files there: close it, then delete that folder."
        ));
    }
    Some(format!(
        "Windows keeps the files of a program that still runs. Once your apps are closed, delete the folder {shown}."
    ))
}

/// The command that removes the last files once this program has ended.
#[cfg(windows)]
mod later {
    use super::*;
    use std::os::windows::process::CommandExt;

    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// For a minute it tries once a second. Names come from the environment,
    /// so no letter of a path is read as part of the command. A new install
    /// ends it.
    const SCRIPT: &str = concat!(
        "/d /q /c \"for /l %i in (1,1,60) do (",
        "(if exist \"%PSEUDOLIFE_LAUNCHER%\" exit) & ",
        "(for /d %d in (\"%PSEUDOLIFE_ROOT%\\.removing-*\") do rmdir /s /q \"%d\") & ",
        "del /f /q /a \"%PSEUDOLIFE_ROOT%\\.in-use-*.lock\" \"%PSEUDOLIFE_ROOT%\\.native-update.lock\" & ",
        "rmdir \"%PSEUDOLIFE_ROOT%\" & rmdir \"%PSEUDOLIFE_BASE%\" & ",
        "(if not exist \"%PSEUDOLIFE_ROOT%\" exit) & ",
        "ping -n 2 127.0.0.1)\"",
    );

    pub(super) fn start(layout: &Layout) -> std::io::Result<()> {
        let system = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from);
        let base = layout.root.parent().unwrap_or(&layout.root);
        std::process::Command::new(system.join("System32").join("cmd.exe"))
            .raw_arg(SCRIPT)
            // A process keeps the folder it stands in.
            .current_dir(&system)
            .env("PSEUDOLIFE_LAUNCHER", &layout.launcher)
            .env("PSEUDOLIFE_ROOT", &layout.root)
            .env("PSEUDOLIFE_BASE", base)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            // The launcher ends everything that it started when it ends.
            .creation_flags(CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW)
            .spawn()
            .map(drop)
    }
}

/// The launcher's folder in the user's PATH (`HKCU\Environment`), which the
/// installer put there (`ops/add-user-path.ps1`).
#[cfg(windows)]
mod path {
    use super::*;

    /// Reads the value without filling `%NAME%` in, and writes it back with
    /// its kind, so that every other entry stays byte for byte.
    const SCRIPT: &str = r#"
$ErrorActionPreference='Stop'
$dir=$env:PSEUDOLIFE_BIN.TrimEnd([char]92)
$key=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment',$env:PSEUDOLIFE_REMOVE -eq 'yes')
if(-not $key){[Console]::Out.Write('absent');exit 0}
try{
 if(-not ($key.GetValueNames() -contains 'Path')){[Console]::Out.Write('absent');exit 0}
 $raw=[string]$key.GetValue('Path','',[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
 $kind=$key.GetValueKind('Path')
 $all=@($raw -split ';')
 $rest=@($all | Where-Object {([Environment]::ExpandEnvironmentVariables($_).TrimEnd([char]92)) -ine $dir})
 if($rest.Count -eq $all.Count){[Console]::Out.Write('absent');exit 0}
 if($env:PSEUDOLIFE_REMOVE -ne 'yes'){[Console]::Out.Write('present');exit 0}
 $key.SetValue('Path',($rest -join ';'),$kind)
}finally{$key.Close()}
Add-Type -Namespace PseudolifeUserPath -Name Native -MemberDefinition '[System.Runtime.InteropServices.DllImport("user32.dll",SetLastError=true,CharSet=System.Runtime.InteropServices.CharSet.Unicode)] public static extern System.IntPtr SendMessageTimeout(System.IntPtr hWnd,uint Msg,System.UIntPtr wParam,string lParam,uint fuFlags,uint uTimeout,out System.UIntPtr lpdwResult);'
$result=[System.UIntPtr]::Zero
[void][PseudolifeUserPath.Native]::SendMessageTimeout([System.IntPtr]0xffff,0x1A,[System.UIntPtr]::Zero,'Environment',2,5000,[ref]$result)
[Console]::Out.Write('removed')
"#;

    fn run(layout: &Layout, remove: bool) -> Result<String, String> {
        let bin = layout.launcher.parent().unwrap_or(Path::new(""));
        let argv = crate::windows_powershell::encoded(SCRIPT)?;
        let mut environment: std::collections::BTreeMap<String, String> = std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect();
        environment.insert("PSEUDOLIFE_BIN".into(), bin.display().to_string());
        environment.insert(
            "PSEUDOLIFE_REMOVE".into(),
            if remove { "yes" } else { "no" }.into(),
        );
        match crate::cli::update::run_cli(&argv, Some(&environment), 60, false) {
            (0, said) => Ok(said.trim().to_owned()),
            (_, said) => Err(format!(
                "your PATH could not be changed ({}). Take {} out of it yourself",
                said.lines().next().unwrap_or_default().trim(),
                bin.display()
            )),
        }
    }

    pub(super) fn listed(layout: &Layout) -> bool {
        run(layout, false).is_ok_and(|said| said == "present")
    }

    pub(super) fn remove(layout: &Layout) -> Result<(), String> {
        run(layout, true).map(drop)
    }
}

#[cfg(test)]
#[path = "program_tests.rs"]
mod tests;
