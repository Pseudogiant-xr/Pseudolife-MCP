use super::*;

/// A fresh folder under the system temp folder, removed on drop.
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pseudolife-turns-{}",
            uuid::Uuid::new_v4().simple()
        ));
        // The hooks' files are read under the marker rule, which refuses a
        // folder another account can write.
        state::private_dir(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const ID: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn the_marker_is_the_three_lines_the_stop_hook_parses() {
    let marker = Marker {
        attachment: ID.into(),
        generation: None,
        admitted: false,
    };
    assert_eq!(marker.bytes(), format!("{ID}\n\n\n").into_bytes());
    let marker = Marker {
        generation: Some(7),
        admitted: true,
        ..marker
    };
    assert_eq!(marker.bytes(), format!("{ID}\n7\nadmitted\n").into_bytes());
}

#[test]
fn turn_end_records_parse_only_in_the_hooks_shape() {
    assert_eq!(
        parse_end(&format!("12\n{ID}\n3\nstop\n")),
        Some(TurnEnd {
            turn: 12,
            attachment: Some(ID.into()),
            generation: Some(3),
            failure: false
        })
    );
    assert_eq!(
        parse_end(&format!("12\r\n{ID}\r\n\r\nfailure\r\n")),
        Some(TurnEnd {
            turn: 12,
            attachment: Some(ID.into()),
            generation: None,
            failure: true
        })
    );
    // Untagged: no marker when the Stop hook ran.
    assert_eq!(
        parse_end("4\n\n\nstop\n"),
        Some(TurnEnd {
            turn: 4,
            attachment: None,
            generation: None,
            failure: false
        })
    );
    // A generation without its id is no tag.
    assert_eq!(parse_end("4\n\n9\nstop\n").unwrap().generation, None);
    for junk in [
        "",
        "4\n",
        "x\n\n\nstop\n",
        "4\nnot-an-id\n\nstop\n",
        &format!("4\n{ID}\nx\nstop\n"),
        &format!("4\n{ID}\n1\nended\n"),
        &format!("4\n{ID}\n1\nstop"),
        &format!("4\n{ID}\n1\nstop\nextra\n"),
        &format!("{}\n\n\nstop\n", "1".repeat(13)),
        &format!("4\n{}\n\nstop\n", ID.to_uppercase()),
        // The daemon's `turn_end` takes a generation from 1 (t3.rs
        // `parse_turn_end`); 0 would be refused there and block the beat.
        &format!("4\n{ID}\n0\nstop\n"),
    ] {
        assert_eq!(parse_end(junk), None, "{junk:?}");
    }
}

#[test]
fn the_relay_reads_the_hooks_files_and_omits_malformed_ones() {
    let dir = Scratch::new();
    let digest = dir.path().join("key.txt");
    assert!(report(&digest).is_empty());
    state::atomic_write(&sequence_path(&digest), b"41\n", None).unwrap();
    state::atomic_write(
        &end_path(&digest),
        format!("40\n{ID}\n2\nstop\n").as_bytes(),
        None,
    )
    .unwrap();
    let values = report(&digest);
    assert_eq!(values["turn"], json!(41));
    assert_eq!(
        values["turn_end"],
        json!({"turn": 40, "attachment": ID, "generation": 2})
    );
    std::fs::write(sequence_path(&digest), "4x\n").unwrap();
    std::fs::write(end_path(&digest), "junk\n").unwrap();
    assert!(report(&digest).is_empty());
}

#[test]
fn a_marker_on_disk_names_its_attachment_only_when_well_formed() {
    let dir = Scratch::new();
    let path = marker_path(&dir.path().join("key.txt"));
    assert_eq!(path.file_name().unwrap(), "key.t3");
    assert_eq!(marker_attachment(&path), None);
    state::atomic_write(&path, format!("{ID}\n3\nadmitted\n").as_bytes(), None).unwrap();
    assert_eq!(marker_attachment(&path).as_deref(), Some(ID));
    std::fs::write(&path, "nothex\n").unwrap();
    assert_eq!(marker_attachment(&path), None);
}

#[test]
fn the_wake_hook_setting_is_read_as_hooks_json_reads_it() {
    let env = |wake: Option<&str>, coordination: Option<&str>| {
        let (wake, coordination) = (wake.map(str::to_owned), coordination.map(str::to_owned));
        wake_hook_enabled(move |key| match key {
            "PSEUDOLIFE_AGENT_WAKE_HOOK" => wake.clone(),
            "PSEUDOLIFE_AGENT_COORDINATION" => coordination.clone(),
            _ => None,
        })
    };
    assert!(env(None, None));
    assert!(env(Some("1"), Some(" Yes ")));
    assert!(env(Some("anything"), Some("ON")));
    for off in ["0", "false", " OFF ", "No"] {
        assert!(!env(Some(off), None), "{off}");
    }
    for off in ["0", "off", "maybe"] {
        assert!(!env(None, Some(off)), "{off}");
    }
}
