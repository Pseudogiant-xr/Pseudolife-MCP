use super::*;

fn env_of(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
    move |name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| OsString::from(value))
    }
}

#[test]
fn default_data_dir_follows_the_oracle_per_platform() {
    let home = Path::new("/home/u");
    let windows = default_data_dir(
        Platform::Windows,
        &env_of(&[("LOCALAPPDATA", "L")]),
        Some(home),
    );
    assert_eq!(windows, Some(PathBuf::from("L").join("pseudolife-mcp")));
    // An empty LOCALAPPDATA reads as unset (`os.environ.get(..) or`).
    let windows = default_data_dir(
        Platform::Windows,
        &env_of(&[("LOCALAPPDATA", "")]),
        Some(home),
    );
    assert_eq!(
        windows,
        Some(home.join("AppData").join("Local").join("pseudolife-mcp"))
    );
    let mac = default_data_dir(
        Platform::MacOs,
        &env_of(&[("XDG_DATA_HOME", "X")]),
        Some(home),
    );
    assert_eq!(
        mac,
        Some(
            home.join("Library")
                .join("Application Support")
                .join("pseudolife-mcp")
        )
    );
    let linux = default_data_dir(
        Platform::Other,
        &env_of(&[("XDG_DATA_HOME", "X")]),
        Some(home),
    );
    assert_eq!(linux, Some(PathBuf::from("X").join("pseudolife-mcp")));
    let linux = default_data_dir(Platform::Other, &env_of(&[]), Some(home));
    assert_eq!(
        linux,
        Some(home.join(".local").join("share").join("pseudolife-mcp"))
    );
    assert_eq!(default_data_dir(Platform::Other, &env_of(&[]), None), None);
}
