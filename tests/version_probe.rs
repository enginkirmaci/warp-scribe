//! The support contract from T07: replacing the throwaway `main.rs` must keep
//! `--version`/`-V` answering before any lock, log, window or core starts, and
//! both binaries must print the same family line.

use std::process::Command;

fn scratch_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "warpscribe-version-probe-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch home");
    dir
}

#[test]
fn the_app_answers_version_before_creating_any_state() {
    let home = scratch_home("app");
    for arg in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_warp-scribe"))
            .arg(arg)
            // an impossible display: answering must not need one
            .env("HOME", &home)
            .env("WAYLAND_DISPLAY", "wayland-does-not-exist")
            .env("DISPLAY", ":does-not-exist")
            .output()
            .expect("warp-scribe starts");
        assert!(output.status.success(), "{arg}: {output:?}");
        let line = String::from_utf8(output.stdout).expect("utf-8 stdout");
        assert!(line.starts_with("Warp Scribe "), "{line:?}");
        assert!(line.contains(" (") && line.contains(") · "), "{line:?}");
    }
    assert!(
        !home.join(".warp").exists(),
        "answering --version must not take a lock, open a log, or start the host"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_app_and_cli_print_the_same_version_line() {
    let home = scratch_home("both");
    let app = Command::new(env!("CARGO_BIN_EXE_warp-scribe"))
        .arg("--version")
        .env("HOME", &home)
        .output()
        .expect("warp-scribe starts");
    let cli = Command::new(env!("CARGO_BIN_EXE_warp-scribe-cli"))
        .arg("--version")
        .output()
        .expect("warp-scribe-cli starts");
    assert!(app.status.success());
    assert!(cli.status.success());
    assert_eq!(
        String::from_utf8(app.stdout).unwrap().trim(),
        String::from_utf8(cli.stdout).unwrap().trim(),
        "both binaries print the one support line"
    );
    let _ = std::fs::remove_dir_all(&home);
}
