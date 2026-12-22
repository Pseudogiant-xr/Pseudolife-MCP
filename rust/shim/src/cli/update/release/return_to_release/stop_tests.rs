use super::*;

const ID: &str = "0123456789abcdef0123456789abcdef";
const URL: &str = "http://127.0.0.1:9876";

fn progress(found: bool, writes: &[(Write, bool)]) -> Progress {
    Progress {
        found,
        passed: None,
        writes: writes.to_vec(),
        back: Some(WayBack {
            program: None,
            id: ID.into(),
            endpoint: URL.into(),
            version: Some("9.9.9".into()),
        }),
    }
}

/// `past.rs` cannot print: it holds no shared error, no message field, no
/// step or warning, no output and no formatted text but the Compose file's.
#[test]
fn the_code_past_the_journal_holds_no_text() {
    let source = include_str!("past.rs");
    for banned in [
        "UpdateError",
        ".message",
        ".step(",
        ".warn(",
        "print!",
        "println!",
        "output(",
        "fs::write",
        "fs::rename",
        "write_overlay",
        ".rollback_lines",
    ] {
        assert!(!source.contains(banned), "past.rs contains {banned}");
    }
    // The journal's own writes are methods of `Progress`.
    assert_eq!(source.matches("remove_file").count(), 1);
    assert_eq!(source.matches("write_atomic").count(), 1);
    // The one shared helper there that prints by itself.
    assert_eq!(source.matches(".wait_health(").count(), 2);
}

#[test]
fn a_crossing_error_keeps_its_exit_status_and_loses_its_text() {
    let shared: Result<()> = Err(UpdateError::attended("SENTINEL; nothing was changed"));
    let stop = shared.during(Cause::FindPostgres).unwrap_err();
    let error = progress(true, &[]).report(stop).error(None);
    assert_eq!((error.exit_code, error.attended_required), (4, true));
    assert!(!error.message.contains("SENTINEL"), "{}", error.message);
    assert!(!error.message.contains("nothing was changed"));
}

#[test]
fn what_was_changed_is_told_as_attempted_until_it_is_known() {
    use Write::*;
    let said = |writes: &[(Write, bool)]| progress(false, writes).changed(Some("9.9.9"));
    assert_eq!(said(&[]), "This command changed nothing.");
    assert!(said(&[(Journal, false)]).contains("may have been recorded"));
    let asked = said(&[(Journal, true), (Daemon(Side::Release), false)]);
    assert!(asked.contains("may have been replaced"), "{asked}");
    assert!(!asked.contains("in place"), "{asked}");
    let placed = said(&[(Journal, true), (Daemon(Side::Release), true)]);
    assert!(placed.contains("The release daemon is in place."));
    let cleared = said(&[
        (Journal, true),
        (Daemon(Side::Checkout), true),
        (RetireAcceptance, true),
        (ClearJournal, false),
    ]);
    assert!(cleared.contains("The checkout daemon is back in place."));
    assert!(cleared.contains("was moved aside"));
    assert!(cleared.contains("may still be there"));
    assert!(!cleared.contains("other updates stop"), "{cleared}");
}

#[test]
fn a_found_journal_is_told_until_this_command_asks_for_a_replacement() {
    let earlier = "An earlier switch to release 9.9.9, or its rollback, did not finish";
    assert!(progress(true, &[]).changed(Some("9.9.9")).contains(earlier));
    let own = [
        (Write::Journal, true),
        (Write::Daemon(Side::Checkout), true),
    ];
    assert!(
        !progress(true, &own)
            .changed(Some("9.9.9"))
            .contains("earlier")
    );
    // Once the recovery check has verified the daemon, it is known which one runs.
    let mut verified = progress(true, &[(Write::ClearJournal, false)]);
    verified.daemon_passed(Side::Release);
    let said = verified.changed(Some("9.9.9"));
    assert!(said.contains("The release daemon is in place and passed its checks."));
    assert!(!said.contains("earlier"), "{said}");
}

#[test]
fn every_failure_past_the_journal_ends_with_the_way_back() {
    let way_back = format!(
        "to roll back:\n{}",
        rollback_command(&std::env::current_exe().unwrap(), ID, URL)
    );
    for cause in [
        Cause::ComposeUp,
        Cause::FindPostgres,
        Cause::WaitHealth,
        Cause::ClearJournal,
        Cause::OtherAddress(URL.into()),
        Cause::DockerSilent,
        Cause::Unfinished,
    ] {
        let error = progress(true, &[])
            .report(Stop::check(cause))
            .error(Some("NOTE".into()));
        assert!(error.message.ends_with(&way_back), "{}", error.message);
        assert!(error.message.contains("NOTE"));
    }
    // Nothing was recorded, so there is nothing to undo.
    let before = progress(false, &[]).report(Stop::check(Cause::StaleReceipt));
    assert!(!before.text().contains("to roll back:"));
}

#[test]
fn only_a_retry_that_finishes_is_offered_as_one() {
    let text = |cause| progress(true, &[]).report(Stop::check(cause)).text();
    let finish = format!(" update --check --daemon-url {}", seams::quote(URL));
    assert!(text(Cause::OtherAddress(URL.into())).contains(&finish));
    assert!(text(Cause::ClearJournal).contains(&finish));
    assert!(!text(Cause::WaitHealth).contains("--check"));
}

#[test]
fn a_recorded_program_is_used_while_it_exists() {
    let running = std::env::current_exe().unwrap();
    for (path, used) in [
        (running.clone(), running.clone()),
        (PathBuf::from("/gone/it's here/pseudolife-mcp"), running),
    ] {
        let line = rollback_command(&path, ID, URL);
        let program = line
            .strip_suffix(&rollback_arguments(ID, URL))
            .and_then(unquoted);
        assert_eq!(program.as_ref(), Some(&path));
        let mut back = progress(true, &[]).back.unwrap();
        back.program = program;
        assert_eq!(back.roll_back(), rollback_command(&used, ID, URL));
    }
}

#[test]
fn an_address_loses_only_its_user_part() {
    for (url, bare) in [
        ("http://127.0.0.1:8765", "http://127.0.0.1:8765"),
        (
            "http://user:secret@127.0.0.1:8765/",
            "http://127.0.0.1:8765/",
        ),
        ("http://a@b@localhost:1", "http://localhost:1"),
        ("http://localhost:1/@x", "http://localhost:1/@x"),
        ("not a url", "not a url"),
    ] {
        assert_eq!(without_user(url), bare);
    }
}

#[test]
fn the_lock_words_keep_the_prefix_a_scheduled_hold_is_known_by() {
    // `unattended::busy` reads it, for the ordinary words and for these.
    let source = include_str!("stop.rs");
    let prefix = "another pseudolife-mcp update is running (pid ";
    assert_eq!(source.matches(prefix).count(), 1);
    let ordinary = UpdateError::from(LockRefusal::Held("7".into()));
    assert_eq!(
        ordinary.message,
        "another pseudolife-mcp update is running (pid 7); nothing was changed. Run this again when it has finished"
    );
    assert_eq!(ordinary.exit_code, 2);
    assert_eq!(
        UpdateError::from(LockRefusal::Denied).message,
        "cannot take the update lock; check the data directory's access and retry"
    );
}
