use std::process::{Command, Stdio};

#[test]
fn noninteractive_tui_fails_before_opening_database_or_emitting_escapes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("should-not-exist.db");
    for args in [
        vec!["--mock", "--tui"],
        vec!["serve", "--tui", "--routes", "examples/routes.toml"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_scram"))
            .args(args)
            .arg("--db")
            .arg(&path)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stderr).contains("interactive terminal"));
        assert!(!output.stdout.contains(&0x1b) && !path.exists());
    }
}
#[test]
fn conflicting_display_flags_are_rejected_and_headless_matches_default() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_scram"))
            .args(args)
            .output()
            .unwrap()
    };
    for command in ["serve", "--mock"] {
        let result = run(&[command, "--headless", "--tui"]);
        assert_eq!(result.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&result.stderr).contains("conflict"));
    }
    let plain = run(&["--mock"]);
    let headless = run(&["--mock", "--headless"]);
    assert!(plain.status.success() && headless.status.success());
    assert_eq!(plain.stdout, headless.stdout);
}

#[test]
fn missing_routes_identifies_the_file_before_database_creation() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_scram"))
        .current_dir(dir.path())
        .args(["serve", "--routes", "absent.toml", "--db", "proxy.db"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cannot read routes file absent.toml")
    );
    assert!(!dir.path().join("proxy.db").exists());
}
