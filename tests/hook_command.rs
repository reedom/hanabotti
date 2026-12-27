use std::io::Write;
use std::process::{Command, Stdio};

/// Runs `hanabotti hook` with its own home directory.
fn run_hook(input: &str) -> (std::process::Output, tempfile::TempDir) {
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_hanabotti"))
        .arg("hook")
        .env("HOME", home.path())
        .env("REX_BLOCK", "block:1")
        .env_remove("HANABOTTI_SESSION")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    (child.wait_with_output().unwrap(), home)
}

#[test]
fn invalid_json_exits_zero_with_empty_stdout_and_a_log() {
    let (output, home) = run_hook("not json");
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    let log = std::fs::read_to_string(home.path().join("Library/Logs/hanabotti/hook.log")).unwrap();
    assert!(log.contains("expected"), "{log}");
}

#[test]
fn permission_request_is_stored() {
    let (output, home) = run_hook(
        r#"{"hook_event_name":"PermissionRequest","session_id":"s1","cwd":"/w/a","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
    );
    assert!(output.status.success() && output.stdout.is_empty());
    let path = home.path().join("Library/Application Support/hanabotti/hanabotti.db");
    let items = hanabotti::store::Store::open(&path).unwrap().items(false).unwrap();
    assert_eq!(items[0].key, "claude:s1");
}
