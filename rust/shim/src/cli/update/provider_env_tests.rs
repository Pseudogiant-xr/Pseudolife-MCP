use super::*;

const KEYS: [&str; 5] = [
    "PSEUDOLIFE_DREAM_API_KEY",
    "PSEUDOLIFE_DREAM_FALLBACK_API_KEY",
    "PSEUDOLIFE_JUDGE_API_KEY",
    "PSEUDOLIFE_JUDGE_SECOND_API_KEY",
    "PSEUDOLIFE_JUDGE_THIRD_API_KEY",
];
/// Address, key and model of the two providers that have all three.
const TRIPLES: [[&str; 3]; 2] = [
    [
        "PSEUDOLIFE_DREAM_BASE_URL",
        "PSEUDOLIFE_DREAM_API_KEY",
        "PSEUDOLIFE_DREAM_MODEL",
    ],
    [
        "PSEUDOLIFE_DREAM_FALLBACK_BASE_URL",
        "PSEUDOLIFE_DREAM_FALLBACK_API_KEY",
        "PSEUDOLIFE_DREAM_FALLBACK_MODEL",
    ],
];

/// Address, key, model: what the shell exports, what the file sets and what
/// the container gets. `s` and `f` are the shell's and the file's value, `e`
/// an empty one, `-` no such variable or line, and in the last column no value.
/// Written by hand from the rule in the guide (docs/guide/dreaming.md).
const TABLE: &[(&str, &str, &str)] = &[
    // Nothing in the file: the shell's values, whatever they are.
    ("- - -", "- - -", "- - -"),
    ("s - -", "- - -", "s - -"),
    ("- s -", "- - -", "- s -"),
    ("- - s", "- - -", "- - s"),
    ("s s -", "- - -", "s s -"),
    ("s s s", "- - -", "s s s"),
    ("e s s", "- - -", "- s s"),
    ("s e s", "- - -", "s - s"),
    // Everything in the file: the file's, except a model exported alone or
    // beside the key alone.
    ("- - -", "f f f", "f f f"),
    ("s - -", "f f f", "f f f"),
    ("- s -", "f f f", "f f f"),
    ("- - s", "f f f", "f f s"),
    ("- s s", "f f f", "f f s"),
    ("s - s", "f f f", "f f f"),
    ("s s -", "f f f", "f f f"),
    ("s s s", "f f f", "f f f"),
    ("e s s", "f f f", "f f f"),
    ("s e s", "f f f", "f f f"),
    ("e e e", "f f f", "f f f"),
    ("s s e", "f f f", "f f f"),
    // The key alone in the file: an exported pair goes as one, an address
    // exported alone stays.
    ("s s -", "- f -", "- f -"),
    ("s s s", "- f -", "- f s"),
    ("s s s", "- f f", "- f f"),
    ("s e s", "- f f", "- f f"),
    ("e s s", "- f f", "- f f"),
    ("s - -", "- f -", "s f -"),
    ("s - s", "- f f", "s f s"),
    ("e - -", "- f -", "- f -"),
    ("- s -", "- f -", "- f -"),
    ("- e -", "- f -", "- f -"),
    ("- s s", "- f f", "- f s"),
    // An empty key line says there is no key.
    ("s s s", "- e -", "- - s"),
    ("s s s", "f e f", "f - f"),
    ("- s -", "f e -", "f - -"),
    // The address without the key in the file, as the installer writes it: an
    // exported pair stays as one, an address exported alone goes.
    ("s s s", "f - f", "s s s"),
    ("s s -", "f - f", "s s f"),
    ("s e s", "f - f", "s - s"),
    ("e s s", "f - f", "- s s"),
    ("s - s", "f - f", "f - f"),
    ("s - s", "f - -", "f - s"),
    ("s - e", "f - f", "f - f"),
    ("e - s", "f - f", "f - f"),
    ("- s -", "f - f", "f s f"),
    ("- s s", "f - f", "f s s"),
    ("- - s", "f - f", "f - s"),
    // An empty address line says there is no address of its own.
    ("s - s", "e - -", "- - s"),
    ("s s s", "e - -", "s s s"),
    ("s s s", "e f f", "- f f"),
    // The model alone in the file never moves the shell's.
    ("s s s", "- - f", "s s s"),
    ("s - s", "- - f", "s - s"),
    ("- - s", "- - f", "- - s"),
];

fn cells(row: &str) -> Vec<&str> {
    row.split(' ').collect()
}

fn shell(names: &[&str; 3], row: &str) -> Environment {
    names
        .iter()
        .zip(cells(row))
        .filter(|(_, cell)| *cell != "-")
        .map(|(name, cell)| {
            let value = if cell == "e" { "" } else { "shell" };
            ((*name).to_owned(), value.to_owned())
        })
        .collect()
}

fn file(names: &[&str; 3], row: &str) -> String {
    names
        .iter()
        .zip(cells(row))
        .filter(|(_, cell)| *cell != "-")
        .map(|(name, cell)| format!("{name}={}\n", if cell == "e" { "" } else { "file" }))
        .collect()
}

/// What Compose puts into `${NAME:-}`: the environment wins over the file,
/// also with an empty value.
fn composed(names: &[&str; 3], env: &Environment, file: &str) -> String {
    let cell = |name: &&str| match env.get(*name).map(String::as_str) {
        Some("shell") => "s",
        Some(_) => "-",
        None if file.contains(&format!("{name}=file\n")) => "f",
        None => "-",
    };
    names.iter().map(cell).collect::<Vec<_>>().join(" ")
}

#[test]
fn the_container_gets_the_shells_pair_or_the_files_settings() {
    for names in &TRIPLES {
        for (exports, lines, expected) in TABLE {
            let mut env = shell(names, exports);
            let text = file(names, lines);
            let left = decided(std::slice::from_ref(&text), &|name| env.contains_key(name));
            env.retain(|name, _| !left.contains(&name.as_str()));
            assert_eq!(
                composed(names, &env, &text),
                *expected,
                "{}: shell {exports}, file {lines}",
                names[1]
            );
        }
    }
}

/// The printed lines, run by the real shell from each row's environment,
/// leave Compose what the update itself passes it. A variable the row does not
/// export is set in the shell alone, which neither Compose nor the update sees.
#[test]
fn the_printed_lines_leave_the_same_settings_in_every_shell() {
    let windows = cfg!(windows);
    let rows: Vec<_> = TRIPLES
        .iter()
        .flat_map(|names| TABLE.iter().map(move |row| (names, row)))
        // PowerShell before 7.5 cannot hold an empty variable.
        .filter(|(_, (exports, ..))| !windows || !exports.contains('e'))
        .collect();
    // One shell for all rows: each sets its variables, runs the lines and
    // prints what is left.
    let mut script = String::new();
    for (at, (names, (exports, lines, _))) in rows.iter().enumerate() {
        let exports = shell(names, exports);
        for name in names.iter() {
            script.push_str(&match (exports.get(*name), windows) {
                (Some(value), true) => format!("$env:{name}='{value}'\n"),
                (Some(value), false) => format!("export {name}='{value}'\n"),
                (None, true) => {
                    format!("Remove-Item Env:{name} -ErrorAction SilentlyContinue\n")
                }
                (None, false) => format!("unset {name}; {name}=local\n"),
            });
        }
        for line in unset(&[file(names, lines)], windows) {
            script.push_str(&line);
            script.push('\n');
        }
        for name in names.iter() {
            script.push_str(&if windows {
                format!("if (Test-Path Env:{name}) {{ \"{at} {name}=$env:{name}\" }}\n")
            } else {
                format!("env | sed -n 's/^{name}=/{at} &/p'\n")
            });
        }
    }
    let folder = super::super::seams::private_scratch("provider-env").unwrap();
    let path = folder.join(if windows { "rows.ps1" } else { "rows.sh" });
    std::fs::write(&path, &script).unwrap();
    let mut command = std::process::Command::new(if windows { "pwsh" } else { "sh" });
    if windows {
        command.args(["-NoProfile", "-NonInteractive", "-File"]);
    } else {
        command.args(["-e", "-u"]);
    }
    let output = command.arg(&path).output().unwrap();
    std::fs::remove_dir_all(folder).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let output = String::from_utf8_lossy(&output.stdout).into_owned();
    for (at, (names, (exports, lines, expected))) in rows.iter().enumerate() {
        let env: Environment = output
            .lines()
            .filter_map(|line| line.trim().strip_prefix(&format!("{at} "))?.split_once('='))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        let text = file(names, lines);
        assert_eq!(
            composed(names, &env, &text),
            *expected,
            "{}: shell {exports}, file {lines}\n{}",
            names[1],
            unset(&[text], windows).join("\n")
        );
    }
}

/// A printed line that cannot ask what is exported leaves neither the address
/// nor the key of the shell, so the file's settings count.
#[cfg(unix)]
#[test]
fn a_printed_line_that_cannot_ask_lets_the_pair_go() {
    for names in TRIPLES {
        for lines in ["f - -", "- f -", "f f -", "f f f"] {
            let mut script = "sh() { return 127; }\n".to_owned();
            for name in names {
                script.push_str(&format!("export {name}=shell\n"));
            }
            let text = unset(&[file(&names, lines)], false).join("\n");
            script.push_str(&format!("{text}\nenv\n"));
            let output = std::process::Command::new("sh")
                .args(["-e", "-u", "-c", &script])
                .output()
                .unwrap();
            assert!(output.status.success(), "{text}");
            let output = String::from_utf8_lossy(&output.stdout).into_owned();
            for name in &names[..2] {
                let kept = format!("{name}=");
                assert!(
                    !output.lines().any(|line| line.starts_with(&kept)),
                    "{text}"
                );
            }
        }
    }
}

#[test]
fn each_key_with_a_line_in_the_file_is_the_files() {
    for key in KEYS {
        let left = |text: &str| decided(&[text.to_owned()], &|_| true).contains(&key);
        assert!(left(&format!("{key}=file\n")), "{key}");
        assert!(left(&format!("{key}=\n")), "{key}");
        assert!(!left("OTHER=file\n"), "{key}");
        assert!(!left(&format!("#{key}=file\n")), "{key}");
        assert!(!left(&format!("{key}_OLD=file\n")), "{key}");
    }
}

/// The forms tried with Docker Compose 5.7.1.
#[test]
fn an_env_files_lines_count_as_compose_reads_them() {
    let name = "PSEUDOLIFE_DREAM_API_KEY";
    for text in [
        "@=file",
        "@=",
        "export @=file",
        "export\t  @=file",
        "  @=file",
        "@ = file",
        "@: file",
        "@:file",
        "A=1\r\n@=file\r\n",
        "\u{a0}@=file",
        "@='${@}'",
        "@=ab # was ${@}",
        "@=${OTHER:-file}",
        "@=$@_OLD",
        "@=${@}\n@=file",
        "# don't\n@=file",
        "A=x\"y\n@=file",
        "A=x # don't\n@=file",
        "A=\"x\\\\\"\n@=file",
        "A='x\ny'\n@=file",
        "A.B: C=1\n@=file",
    ] {
        assert!(sets(&text.replace('@', name), name), "{text}");
    }
    for text in [
        "",
        "#@=file",
        "# @=file",
        "@",
        "export @",
        "export@=file",
        "@_OLD=file",
        "OLD_@=file",
        "@=$@",
        "@=${@}",
        "@=\"${@}\"",
        "@=${@:-file}",
        "A=\"x\n@=inner\n\"",
        "A='x\n@=inner\n'",
        "A= \"x\n@=inner\n\"",
        "A=\"x\\\"\n@=inner\n\"",
        "A=1\r@=file\r",
    ] {
        assert!(!sets(&text.replace('@', name), name), "{text}");
    }
    assert_eq!(
        sets("pseudolife_dream_api_key=file", name),
        cfg!(windows),
        "only Windows ignores the case of a name"
    );
}

#[test]
fn env_files_are_read_as_bytes_and_any_of_them_counts() {
    let folder = super::super::seams::private_scratch("provider-env").unwrap();
    let write = |name: &str, bytes: &[u8]| {
        let path = folder.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let judge = "PSEUDOLIFE_JUDGE_API_KEY";
    let marked = write("marked", b"\xef\xbb\xbfPSEUDOLIFE_JUDGE_API_KEY=file\n");
    let latin = write("latin", b"# caf\xe9\nPSEUDOLIFE_JUDGE_API_KEY=file\n");
    let other = write("other", b"OTHER=1\n");
    let missing = folder.join("missing");
    for files in [
        vec![marked],
        vec![latin.clone()],
        vec![latin.clone(), other.clone()],
        vec![other.clone(), latin],
    ] {
        assert_eq!(left_to_file(&files), [judge]);
    }
    assert!(left_to_file(&[other, missing]).is_empty());
    std::fs::remove_dir_all(folder).unwrap();
}

/// A provider key in the file is no bearer: the bearer pair keeps its own
/// rule, `--allow-auth-change` included.
#[test]
fn a_provider_key_is_no_bearer_and_a_bearer_no_provider_key() {
    use super::super::seams::env_file_sets_credentials;
    let folder = super::super::seams::private_scratch("provider-env").unwrap();
    let path = folder.join("env");
    for key in KEYS {
        std::fs::write(&path, format!("{key}=file\n")).unwrap();
        assert!(!env_file_sets_credentials(std::slice::from_ref(&path)));
    }
    std::fs::write(&path, "PSEUDOLIFE_MCP_TOKEN=file\n").unwrap();
    assert!(env_file_sets_credentials(std::slice::from_ref(&path)));
    assert!(left_to_file(std::slice::from_ref(&path)).is_empty());
    assert!(unset_lines(std::slice::from_ref(&path)).is_empty());
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn an_address_left_out_without_a_line_of_its_own_is_named_once() {
    let [address, key, _] = TRIPLES[0];
    let said = |exports: &str, lines: &str| {
        let env = shell(&TRIPLES[0], exports);
        unused(&[file(&TRIPLES[0], lines)], &|name| env.contains_key(name))
    };
    let lines = said("s s s", "- f -");
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains(address) && lines[0].contains(key));
    assert!(!lines[0].contains("shell\"") && !lines[0].contains("=file"));
    for (exports, lines) in [
        ("s s s", "f f f"),
        ("s s s", "f - -"),
        ("s s s", "- - -"),
        ("- s -", "- - -"),
        ("- s -", "- f -"),
        ("s - -", "- f -"),
        ("s - -", "f - -"),
    ] {
        assert!(said(exports, lines).is_empty(), "{exports}, {lines}");
    }
}
