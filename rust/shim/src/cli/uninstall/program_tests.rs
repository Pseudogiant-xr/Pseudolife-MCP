use super::*;

#[test]
fn only_what_an_install_writes_is_taken_for_the_program() {
    for name in ["000001", "000012.removing-native-0b1c"] {
        assert!(version(name), "{name}");
    }
    for name in ["1", "000001.bak", "notes", "0000001"] {
        assert!(!version(name), "{name}");
    }
    let layout = Layout {
        root: "r".into(),
        launcher: Path::new("bin").join(BINARY),
        user_bin: None,
        user_path: false,
    };
    assert!(beside_launcher(
        &layout,
        &format!("{BINARY}.old-native-0b1c")
    ));
    assert!(beside_launcher(&layout, &format!("{BINARY}.json")));
    assert!(!beside_launcher(&layout, BINARY));
    assert!(!beside_launcher(&layout, "other"));
    for name in [".native-update.lock", ".in-use-000001.lock"] {
        assert!(lock_file(name), "{name}");
    }
    for name in [".in-use-my.lock", "update.lock", ".in-use-000001"] {
        assert!(!lock_file(name), "{name}");
    }
    assert!(aside(".removing-0123456789abcdef0123456789abcdef"));
    for name in [
        ".removing-",
        ".removing-old",
        ".removing-0123456789abcdef0123456789abcdeg",
    ] {
        assert!(!aside(name), "{name}");
    }
}
