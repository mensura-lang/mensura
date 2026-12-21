//! `mensura scaffold` in two steps (`docs/toolkit/08-batch-io.md`,
//! "Scaffolding a program"): the profile, then a file's declaration from
//! what it means, with its `load` entry added to one bindings file.

use std::path::Path;
use std::process::Command;

fn scaffold(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_mensura"))
        .arg("scaffold")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("runs");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn scaffold_profiles_then_declares_one_file_at_a_time() {
    let dir = std::env::temp_dir().join(format!("scaffold-steps-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a temp dir");
    std::fs::write(dir.join("log.csv"), "machine,temp\nm1,20.5\nm1,21.0\n").expect("writes");
    std::fs::write(dir.join("machines.csv"), "machine,site\nm1,A\n").expect("writes");

    // Without the decisions: the profile, and the questions.
    let (ok, out, _) = scaffold(&dir, &["log.csv", "machines.csv"]);
    assert!(ok);
    assert!(out.contains("1 value, up to 2 rows each"), "{out}");
    assert!(out.contains("--rows one | several"), "{out}");

    // Every decision, and only one file, is needed.
    for (args, needle) in [
        (
            &["log.csv", "--key", "machine"][..],
            "also needs `--rows one|several`",
        ),
        (
            &[
                "log.csv",
                "machines.csv",
                "--by-position",
                "--rows",
                "one",
                "--partial",
            ],
            "declare one file at a time",
        ),
        (
            &["log.csv", "--key", "machine", "--rows", "one", "--partial"],
            "`m1` is on records 1 and 2",
        ),
    ] {
        let (ok, _, err) = scaffold(&dir, args);
        assert!(!ok && err.contains(needle), "`{needle}` not in: {err}");
    }

    // Each declaration adds its entry to the same bindings file.
    for args in [
        &[
            "log.csv",
            "--by-position",
            "--rows",
            "one",
            "--partial",
            "--bindings",
            "load.toml",
        ][..],
        &[
            "machines.csv",
            "--key",
            "machine",
            "--rows",
            "one",
            "--complete",
            "--bindings",
            "load.toml",
        ],
    ] {
        let (ok, out, err) = scaffold(&dir, args);
        assert!(ok, "{err}");
        assert!(out.contains("unit "), "{out}");
    }
    let bindings = std::fs::read_to_string(dir.join("load.toml")).expect("written");
    assert_eq!(bindings.matches("[[load]]").count(), 2, "{bindings}");
    let (ok, _, err) = scaffold(
        &dir,
        &[
            "machines.csv",
            "--key",
            "machine",
            "--rows",
            "one",
            "--complete",
            "--bindings",
            "load.toml",
        ],
    );
    assert!(!ok && err.contains("already loads `machines`"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
