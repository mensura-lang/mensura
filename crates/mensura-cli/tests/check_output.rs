//! What `mensura check` prints for a rejected program: every diagnostic
//! shows the source line it points at, with the span underlined.

use std::process::Command;

#[test]
fn a_diagnostic_shows_the_offending_source_line() {
    let src = "unit M { id: int }\n\
               store s { unit { M } attr* { x: real } }\n\
               view v {\n  s |> assume { complete } |> map_bags |_, b| {\n    \
               let a = #b\n    let c = 2\n    (.n = a)\n  }\n}\n";
    let path = std::env::temp_dir().join(format!("check-output-{}.mensura", std::process::id()));
    std::fs::write(&path, src).expect("writable temp file");
    let out = Command::new(env!("CARGO_BIN_EXE_mensura"))
        .arg("check")
        .arg(&path)
        .output()
        .expect("runs");
    let _ = std::fs::remove_file(&path);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("5 |     let a = #b"), "{stderr}");
    assert!(
        stderr.lines().any(|l| l.trim_end().ends_with('^')),
        "{stderr}"
    );
}

/// Run `mensura <args> <file>` over `src`; the status, stdout, and stderr.
fn run(args: &[&str], src: &str, tag: &str) -> (bool, String, String) {
    let path =
        std::env::temp_dir().join(format!("check-output-{tag}-{}.mensura", std::process::id()));
    std::fs::write(&path, src).expect("writable temp file");
    let out = Command::new(env!("CARGO_BIN_EXE_mensura"))
        .args(args)
        .arg(&path)
        .output()
        .expect("runs");
    let _ = std::fs::remove_file(&path);
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn describe_and_json_report_a_failing_program() {
    let src = "unit M { id: int }\n\
               store s { unit { M } attr* { x: real } }\n\
               view v { s |> map_bags |_, b| (.n = #b) }\n";
    let (ok, stdout, stderr) = run(&["describe", "--stages"], src, "describe");
    assert!(!ok);
    assert!(stderr.contains("needs completeness"), "{stderr}");
    assert!(stdout.contains("view v (failed)"), "{stdout}");
    assert!(stdout.contains("lacks completeness"), "{stdout}");
    let (ok, stdout, _) = run(&["check", "--json"], src, "json");
    assert!(!ok);
    assert!(stdout.contains("\"ok\": false"), "{stdout}");
    assert!(stdout.contains("\"line\": 3"), "{stdout}");
}
