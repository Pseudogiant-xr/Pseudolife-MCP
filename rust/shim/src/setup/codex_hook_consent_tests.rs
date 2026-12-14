//! The consent record (T1, T8) and the retry entry (T8): only the exact
//! document for this Codex home is a yes, and a retry entry is honoured
//! only for its own release and home.
use super::*;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "pseudolife-hook-consent-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn exact(home: &Path, consent: &str) -> Value {
    json!({"version": 1, "consent": consent, "plugin": PLUGIN,
           "codex_home": canonical_home(home).unwrap()})
}

fn put(home: &Path, document: &Value) {
    write_document(&record_path(home), document, false).unwrap();
}

#[test]
fn no_record_is_absent_and_only_the_exact_yes_is_a_yes() {
    let home = Scratch::new();
    assert_eq!(read(&home.0), Recorded::Absent);
    assert!(!read(&home.0).is_yes());
    write(&home.0, Consent::Yes).unwrap();
    assert_eq!(read(&home.0), Recorded::Answer(Consent::Yes));
    assert!(read(&home.0).is_yes());
    // A later explicit no replaces it.
    write(&home.0, Consent::No).unwrap();
    assert_eq!(read(&home.0), Recorded::Answer(Consent::No));
    assert!(!read(&home.0).is_yes());
}

#[test]
fn a_record_that_is_not_exactly_ours_counts_as_no() {
    let home = Scratch::new();
    let mut extra = exact(&home.0, "yes");
    extra["also"] = json!(true);
    let mut missing = exact(&home.0, "yes");
    missing.as_object_mut().unwrap().remove("plugin");
    let mut version = exact(&home.0, "yes");
    version["version"] = json!(2);
    let mut text_version = exact(&home.0, "yes");
    text_version["version"] = json!("1");
    let mut plugin = exact(&home.0, "yes");
    plugin["plugin"] = json!("other@pseudolife-mcp");
    let mut answer = exact(&home.0, "yes");
    answer["consent"] = json!("YES");
    let mut boolean = exact(&home.0, "yes");
    boolean["consent"] = json!(true);
    for document in [
        extra,
        missing,
        version,
        text_version,
        plugin,
        answer,
        boolean,
        json!(["yes"]),
    ] {
        put(&home.0, &document);
        let recorded = read(&home.0);
        assert!(
            matches!(recorded, Recorded::Unrecognised(_)),
            "{document}: {recorded:?}"
        );
        assert!(!recorded.is_yes());
    }
    // Not JSON at all.
    crate::board::state::atomic_write(&record_path(&home.0), b"yes", None).unwrap();
    assert!(matches!(read(&home.0), Recorded::Unrecognised(_)));
    // The near-miss: the exact document is a yes.
    put(&home.0, &exact(&home.0, "yes"));
    assert!(read(&home.0).is_yes());
}

#[test]
fn a_record_written_for_another_codex_home_is_not_a_yes_here() {
    let first = Scratch::new();
    let second = Scratch::new();
    write(&first.0, Consent::Yes).unwrap();
    // The first home's record, copied as it is into the second home.
    put(&second.0, &exact(&first.0, "yes"));
    assert!(matches!(read(&second.0), Recorded::Unrecognised(_)));
    assert!(read(&first.0).is_yes());
}

fn hash(c: char) -> String {
    format!("sha256:{}", c.to_string().repeat(64))
}

fn pending(release: &str) -> Pending {
    Pending {
        release: release.into(),
        old_bundle: hash('a'),
        keys: vec![(
            format!("{PLUGIN}:hooks/hooks.json:session_start:0:0"),
            hash('d'),
        )],
    }
}

#[test]
fn a_retry_entry_is_honoured_only_for_its_own_release() {
    let home = Scratch::new();
    write_pending(&home.0, &pending("0.30.0")).unwrap();
    assert_eq!(take_pending(&home.0, "0.30.0"), Some(pending("0.30.0")));
    // Taking it does not remove it: the run clears it once it is done.
    assert!(pending_path(&home.0).is_file());
    // Another release's entry is ignored and removed, never honoured.
    assert_eq!(take_pending(&home.0, "0.31.0"), None);
    assert!(!pending_path(&home.0).exists());
    assert_eq!(take_pending(&home.0, "0.30.0"), None);
}

#[test]
fn a_retry_entry_for_another_codex_home_or_of_another_shape_is_removed() {
    let first = Scratch::new();
    let second = Scratch::new();
    write_pending(&first.0, &pending("0.30.0")).unwrap();
    std::fs::create_dir_all(second.0.join("pseudolife")).unwrap();
    let bytes = crate::board::state::read(&pending_path(&first.0), LIMIT).unwrap();
    crate::board::state::atomic_write(&pending_path(&second.0), &bytes, None).unwrap();
    assert_eq!(take_pending(&second.0, "0.30.0"), None);
    assert!(!pending_path(&second.0).exists());
    // Malformed entries: a key of another plugin, a hash that is not one.
    let mut foreign = pending("0.30.0");
    foreign.keys[0].0 = "other@x:hooks/hooks.json:session_start:0:0".into();
    let mut bad_hash = pending("0.30.0");
    bad_hash.old_bundle = "md5:x".into();
    for entry in [foreign, bad_hash] {
        write_pending(&first.0, &entry).unwrap();
        assert_eq!(take_pending(&first.0, "0.30.0"), None, "{entry:?}");
        assert!(!pending_path(&first.0).exists());
    }
    clear_pending(&first.0);
}

#[test]
fn first_upgrade_distinguishes_a_visible_choice_from_a_failed_save() {
    let home = Scratch::new();
    let error = write_first_with_sync(&home.0, Consent::Yes, |_| false).unwrap_err();
    assert!(error.contains("may already be active"));
    assert!(!error.contains("could not save"));
    assert_eq!(read(&home.0), Recorded::Answer(Consent::Yes));
    let error =
        write_first_with_sync(&home.0, Consent::No, |_| panic!("not published")).unwrap_err();
    assert!(error.contains("could not save"));
    assert_eq!(read(&home.0), Recorded::Answer(Consent::Yes));
}
