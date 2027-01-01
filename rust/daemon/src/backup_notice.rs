//! The line a session starts with when the bank's backups stopped, or when
//! the bank holds far less than it did a few days ago. It reads the two files
//! the client writes into the data directory: `last-backup.json` (the last
//! good backup) and `backup-job.json` (whether a daily backup is wanted, why
//! the last try failed, and what the bank lost).
use std::path::Path;

use serde_json::Value;

/// Two missed days: one is a computer that was off.
const LATE_HOURS: f64 = 48.0;
/// Room for the command that a reason may end with.
const REASON_CHARS: usize = 700;

/// The line for this data directory, or empty.
pub fn line(data_dir: &Path) -> String {
    let job = std::fs::read(data_dir.join("backup-job.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    line_at(
        crate::health::last_backup(data_dir).as_ref(),
        job.as_ref(),
        chrono::Utc::now().timestamp(),
    )
}

/// The first characters of `text`, on one line.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(REASON_CHARS)
        .collect()
}

fn seconds(value: &Value) -> Option<i64> {
    let at = chrono::NaiveDateTime::parse_from_str(value.as_str()?, "%Y-%m-%dT%H:%M:%SZ").ok()?;
    Some(at.and_utc().timestamp())
}

fn line_at(last: Option<&Value>, job: Option<&Value>, now: i64) -> String {
    late(last, job, now)
        .or_else(|| shrunk(last, job))
        .map_or_else(String::new, |said| format!("Pseudolife-MCP: {said}"))
}

/// Information only: no backup is kept or removed because of it. It ends by
/// itself once the last week's backups hold no more than the bank does, or
/// when no backup looks again.
fn shrunk(last: Option<&Value>, job: Option<&Value>) -> Option<String> {
    if last?["age_hours"].as_f64()? > LATE_HOURS {
        return None;
    }
    let lost = plain(job?["shrunk"].as_str()?);
    Some(format!(
        "the memory bank holds far less than within the last week ({lost}). Tell the user. If that was not on purpose, a backup from before brings it back; the backups are on the computer that runs the bank, by default in `~/.pseudolife-mcp/backups`, and `pseudolife-mcp restore --help` there says how."
    ))
}

fn late(last: Option<&Value>, job: Option<&Value>, now: i64) -> Option<String> {
    let hours = |since: i64| now.saturating_sub(since) as f64 / 3600.0;
    // Without a good backup yet, a bank with a daily job is late from the
    // day the job was set up. One nobody ever backed up has no line here.
    let age = match last {
        Some(last) => last["age_hours"].as_f64(),
        None => job.and_then(|job| seconds(&job["since"])).map(hours),
    }?;
    if age <= LATE_HOURS || job.is_some_and(|job| job["wanted"] == "off") {
        return None;
    }
    // The last try, unless a good backup came after it.
    let reason = job.map(|job| &job["failed"]).and_then(|failed| {
        let at = seconds(&failed["at"])?;
        (last.is_none() || hours(at) < age).then(|| failed["reason"].as_str())?
    });
    let days = (age / 24.0).round();
    let mut line = match last {
        Some(_) => format!("the memory bank has had no good backup for {days:.0} days."),
        None => format!(
            "the memory bank has no backup at all, {days:.0} days after daily backups were set up."
        ),
    };
    line.push_str(&match reason {
        Some(reason) => format!(
            " The last try failed: {}. Tell the user.",
            plain(reason).trim().trim_end_matches('.')
        ),
        None => " If the computer that runs the bank was off, its daily job makes the backup up within about an hour; if it was on, tell the user.".to_owned(),
    });
    line.push_str(
        " On that computer, `pseudolife-mcp backup` makes one now and `pseudolife-mcp doctor` says whether the daily job still runs.",
    );
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_798_700_400; // 2026-12-31T07:00:00Z

    fn last(age_hours: f64) -> Value {
        json!({"at": "x", "age_hours": age_hours, "rotation": "ok"})
    }

    fn at(hours_ago: i64) -> String {
        chrono::DateTime::from_timestamp(NOW - hours_ago * 3600, 0)
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    }

    #[test]
    fn a_fresh_backup_and_a_bank_nobody_backs_up_say_nothing() {
        assert_eq!(line_at(Some(&last(47.0)), None, NOW), "");
        assert_eq!(line_at(None, None, NOW), "");
        for job in [
            json!({"wanted": "on", "since": at(5), "failed": null, "shrunk": null}),
            json!({"wanted": "pending", "since": null}),
        ] {
            assert_eq!(line_at(None, Some(&job), NOW), "");
        }
    }

    #[test]
    fn a_failed_try_is_said_with_its_reason() {
        let job = json!({"wanted": "on", "since": at(900), "failed":
            {"at": at(3), "reason": "less than 3 GiB is free\nin /b."}});
        let line = line_at(Some(&last(72.0)), Some(&job), NOW);
        assert!(line.contains("no good backup for 3 days."), "{line}");
        assert!(
            line.contains("The last try failed: less than 3 GiB is free in /b. Tell the user."),
            "{line}"
        );
        // One that a later good backup has overtaken is no reason.
        let old = json!({"wanted": "on", "failed": {"at": at(100), "reason": "old"}});
        let line = line_at(Some(&last(72.0)), Some(&old), NOW);
        assert!(!line.contains("old"), "{line}");
    }

    #[test]
    fn without_a_failure_the_line_allows_for_a_computer_that_was_off() {
        assert_eq!(line_at(Some(&last(48.0)), None, NOW), "");
        let line = line_at(Some(&last(48.1)), None, NOW);
        assert!(
            line.contains("no good backup for 2 days. If the computer that runs the bank was off"),
            "{line}"
        );
    }

    #[test]
    fn a_new_bank_whose_first_backup_never_came_is_named() {
        let job = json!({"wanted": "on", "since": at(200), "failed": null});
        assert!(line_at(None, Some(&job), NOW).contains("no backup at all, 8 days after"));
    }

    #[test]
    fn a_job_the_user_switched_off_is_not_nagged_about() {
        let job = json!({"wanted": "off", "since": at(900), "failed": null});
        assert_eq!(line_at(Some(&last(500.0)), Some(&job), NOW), "");
    }

    #[test]
    fn what_the_bank_lost_is_said_only_after_a_recent_backup() {
        let mut job = json!({"wanted": "on", "shrunk": "notes 1200 to 300"});
        let line = line_at(Some(&last(2.0)), Some(&job), NOW);
        assert!(
            line.starts_with("Pseudolife-MCP: the memory bank holds far less")
                && line.contains("(notes 1200 to 300). Tell the user."),
            "{line}"
        );
        let late = line_at(Some(&last(300.0)), Some(&job), NOW);
        assert!(late.contains("13 days") && !late.contains("1200"), "{late}");
        // Nobody backs up any more, so nothing would ever end the line.
        job["wanted"] = json!("off");
        assert_eq!(line_at(Some(&last(300.0)), Some(&job), NOW), "");
        assert_eq!(line_at(None, Some(&job), NOW), "");
    }

    #[test]
    fn the_files_of_the_data_directory_are_read() {
        let dir = std::env::temp_dir().join(format!("pl-notice-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(line(&dir), "");
        std::fs::write(
            dir.join("last-backup.json"),
            r#"{"created_at": "2026-01-01T00:00:00Z", "rotation": "ok", "container": "x"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("backup-job.json"),
            r#"{"wanted": "on", "since": null, "failed": {"at": "2026-01-03T00:00:00Z", "reason": "the disk is full"}}"#,
        )
        .unwrap();
        let said = line(&dir);
        assert!(said.contains("The last try failed: the disk is full. Tell the user."));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
