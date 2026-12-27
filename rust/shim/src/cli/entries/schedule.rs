//! The daemon's unattended update: a systemd user unit or a scheduled task
//! that names the bank's address and the run's token file in one definition
//! (`update --schedule` writes it). The clients' schedule has no token.
//!
//! The unit is changed like an app's entry. The task is only looked at: a
//! person can have set anything in it, and a new definition would drop that.
use super::{Entry, Found, Kind, Pair, Replaced, Setting, Whole};
use crate::bank_store;
use crate::cli::update::schedules::{self, Installed, NAMES, Task};
use std::path::Path;

/// What the schedule names, and what `--schedule` needs to write it again.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Seen {
    time: Option<String>,
    url: Option<String>,
    file: Option<String>,
    /// It is exactly what `--schedule` writes for these three.
    shaped: bool,
}

impl Seen {
    pub(super) fn shaped(&self) -> bool {
        self.shaped
    }

    fn of(found: &Installed) -> Self {
        Self {
            time: found.time.clone(),
            url: found.url.clone(),
            file: found.token_file.clone(),
            shaped: found.shaped,
        }
    }
}

fn setting(text: &Option<String>) -> Setting {
    text.clone().map_or(Setting::Unset, Setting::Text)
}

/// The task as an entry.
pub(super) fn looked_at(task: Task) -> Entry {
    Entry {
        kind: Kind::Settings,
        url: setting(&task.url),
        file: setting(&task.file),
        literal: false,
        whole: Whole::Task(task),
    }
}

pub(super) fn read() -> Found {
    if cfg!(windows) {
        // It answers the same for a task that does not exist and one that it
        // cannot show.
        return schedules::task(&NAMES)
            .map_or(Found::Nothing, |task| Found::Entry(looked_at(task)));
    }
    let mut found = schedules::installed_kind(&NAMES, false);
    // A run was stopped after it wrote the unit: finish that write. A move
    // names a file in a bank's folder together with that bank's address;
    // what somebody else changed and has not loaded is theirs to load.
    let moved = |found: &Installed| {
        found.unloaded
            && found
                .token_file
                .as_deref()
                .map(Path::new)
                .is_some_and(|file| {
                    matches!(bank_store::address_file(file), Ok(Some(_)))
                        && found
                            .url
                            .as_deref()
                            .is_some_and(|url| bank_store::check(file, url).is_ok())
                })
    };
    if matches!(&found, Ok(Some(found)) if moved(found)) && schedules::load_units() {
        found = schedules::installed_kind(&NAMES, false);
    }
    match found {
        Ok(Some(found)) => Found::Entry(Entry {
            kind: Kind::Settings,
            url: setting(&found.url),
            file: setting(&found.token_file),
            literal: false,
            whole: Whole::Schedule(Seen::of(&found)),
        }),
        Err(why) => Found::Unreadable(why),
        Ok(None) => Found::Nothing,
    }
}

pub(super) fn replace(expected: &Entry, new: &Pair) -> Result<Replaced, String> {
    expected.changeable()?;
    let Whole::Schedule(seen) = &expected.whole else {
        return Err("the schedule has another form".into());
    };
    let (true, Some(time)) = (seen.shaped, seen.time.as_deref()) else {
        return Err(
            "it is not exactly what `pseudolife-mcp update --schedule` writes, so it was not changed"
                .into(),
        );
    };
    let changed = std::cell::Cell::new(false);
    let check = || match schedules::installed_kind(&NAMES, false) {
        Ok(Some(found)) if Seen::of(&found) == *seen => Ok(()),
        _ => {
            changed.set(true);
            Err("it changed".to_owned())
        }
    };
    match schedules::retoken(&NAMES, time, &new.url, &new.file, &check) {
        Ok(()) => Ok(Replaced::Done { backup: None }),
        Err(_) if changed.get() => Ok(Replaced::Changed),
        Err(why) => Err(why),
    }
}
