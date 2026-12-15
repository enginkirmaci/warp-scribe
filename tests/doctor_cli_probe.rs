//! T29 CLI wiring: doctor/verify-key parsing, exit codes and safe no-state
//! error paths. Successful checks with fakes live in the core doctor tests;
//! these subprocess tests never touch the live API, microphone, real fcitx5,
//! compositor or owner key.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const CLI: &str = env!("CARGO_BIN_EXE_warp-scribe-cli");

fn run(args: &[&str], home: Option<&Path>) -> Output {
    let mut command = Command::new(CLI);
    command.args(args).env_clear();
    if let Some(home) = home {
        command.env("HOME", home);
    }
    command.output().expect("spawn warp-scribe-cli")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("UTF-8 stderr")
}

#[test]
fn doctor_and_verify_key_help_and_usage_exit_codes() {
    for args in [
        &["doctor", "--help"][..],
        &["doctor", "-h"][..],
        &["verify-key", "--help"][..],
    ] {
        let output = run(args, None);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    let text = stdout(&run(&["doctor", "--help"], None));
    assert!(
        text.contains("Usage: warp-scribe-cli doctor [--json] [--online]"),
        "{text}"
    );
    assert!(text.contains("--json"), "{text}");
    assert!(text.contains("--online"), "{text}");
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("no audio is uploaded"), "{text}");
    let text = stdout(&run(&["verify-key", "--help"], None));
    assert!(text.contains("Usage: warp-scribe-cli verify-key"), "{text}");
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(flat.contains("no audio is uploaded"), "{text}");

    for args in [
        &["doctor", "--bogus"][..],
        &["doctor", "--json", "--bogus"][..],
        &["verify-key", "extra"][..],
    ] {
        let output = run(args, None);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {}", stdout(&output));
        assert!(!stderr(&output).is_empty(), "{args:?}");
    }
    let err = stderr(&run(&["doctor", "--bogus"], None));
    assert!(err.contains("unexpected argument `--bogus`"), "{err}");
    assert!(err.contains("Usage: warp-scribe-cli doctor"), "{err}");

    let help = stdout(&run(&["--help"], None));
    assert!(help.contains("doctor [--json] [--online]"), "{help}");
    assert!(help.contains("verify-key"), "{help}");
}

#[test]
fn doctor_without_home_prints_pretty_valid_json_and_exits_one_without_network() {
    for args in [
        &["doctor", "--json"][..],
        &["doctor", "--json", "--online"][..],
    ] {
        let output = run(args, None);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{args:?}: {}", stderr(&output));
        let text = stdout(&output);
        assert!(text.contains("\n  {"), "pretty JSON expected: {text}");
        let parsed: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed.len(), 1, "{text}");
        let check = &parsed[0];
        assert_eq!(check["id"], "paths");
        assert_eq!(check["level"], "fail");
        assert!(
            check["message"]
                .as_str()
                .unwrap()
                .contains("cannot resolve Warp Scribe's directories"),
            "{text}"
        );
        assert!(check["hint"].as_str().unwrap().contains("HOME"), "{text}");
        assert!(check.get("extra").is_none(), "{text}");
    }

    let output = run(&["doctor"], None);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    assert!(text.contains("warp-scribe doctor: 1 failure(s)"), "{text}");
    assert!(text.contains("paths:"), "{text}");
    assert!(text.contains("hint:"), "{text}");
}

#[test]
fn verify_key_without_a_key_exits_one_without_writing_or_network() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let output = run(&["verify-key"], Some(home));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let err = stderr(&output);
    assert!(err.contains("no ElevenLabs API key"), "{err}");
    assert!(err.contains("ELEVENLABS_API_KEY"), "{err}");
    assert!(
        !home.join(".warp").exists(),
        "verify-key must not create settings/state when no key exists"
    );

    // A malformed settings file is an error before any network/key attempt and
    // is left byte-identical (no .bak, no created state).
    let config_dir = home.join(".warp/scribe");
    fs::create_dir_all(&config_dir).unwrap();
    let settings = config_dir.join("settings.json");
    let bad = r#"{"schema_version":1,"model":"#;
    fs::write(&settings, bad).unwrap();
    let output = run(&["verify-key"], Some(home));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    let err = stderr(&output);
    assert!(err.contains("invalid settings"), "{err}");
    assert_eq!(fs::read_to_string(&settings).unwrap(), bad);
    assert!(!config_dir.join("settings.json.bak").exists());
}
