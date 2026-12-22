//! Regression (2026-12-22): message text must never appear in a nib process command line.
//! `--message-file PATH` / `--message-stdin` deliver the body through a file or stdin, so
//! `ps` / `/proc/<pid>/cmdline` (and anything like `pkill -f`) sees only the path.

#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn temp_root(tag: &str) -> std::path::PathBuf {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let p = std::env::temp_dir().join(format!("nib-msgfile-{tag}-{}-{ms}", std::process::id()));
    fs::create_dir_all(&p).unwrap();
    p
}

/// Mark `name` as a running agent (the ping path appends to its transcript and returns at once,
/// no model call needed) and return the transcript path.
fn seed_running_agent(root: &std::path::Path, name: &str) -> std::path::PathBuf {
    let dir = root.join(".nib").join("agents").join(name);
    fs::create_dir_all(dir.join("inbox")).unwrap();
    fs::create_dir_all(dir.join("out")).unwrap();
    let transcript = dir.join("transcript.jsonl");
    fs::write(&transcript, "").unwrap();
    let row = format!(
        "{{\"name\":\"{name}\",\"pid\":{},\"parent\":null,\"task\":\"t\",\"status\":\"running\",\"started\":0}}\n",
        std::process::id()
    );
    fs::write(root.join(".nib").join("agents.jsonl"), row).unwrap();
    transcript
}

fn cmdline(pid: u32) -> String {
    fs::read(format!("/proc/{pid}/cmdline"))
        .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
        .unwrap_or_default()
}

#[test]
fn message_file_and_stdin_never_put_the_body_in_argv() {
    let root = temp_root("ping");
    let body = "close chromium tabs";
    let transcript = seed_running_agent(&root, "target");
    let msg_file = root.join("msg.md");
    fs::write(&msg_file, body).unwrap();

    // 1. --message-file: argv carries only the path.
    let child = Command::new(env!("CARGO_BIN_EXE_nib"))
        .args(["-n", "target", "--message-file"])
        .arg(&msg_file)
        .env("NIB_ROOT", &root)
        .env_remove("NIB_STATE_DIR")
        .env_remove("NIB_AGENT")
        .env_remove("NIB_WAKE_FIRE")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut seen = String::new();
    for _ in 0..50 {
        seen = cmdline(pid);
        if !seen.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "nib --message-file failed: {stderr}");
    assert!(!seen.contains(body), "message body in child argv: {seen}");
    assert!(!stderr.contains(body), "message body in child stderr: {stderr}");
    let tr = fs::read_to_string(&transcript).unwrap();
    assert!(tr.contains(body), "message body missing from transcript: {tr}");

    // 2. --message-stdin: body arrives on stdin, nothing in argv.
    let body2 = "close chromium tabs again";
    let mut child = Command::new(env!("CARGO_BIN_EXE_nib"))
        .args(["-n", "target", "--message-stdin"])
        .env("NIB_ROOT", &root)
        .env_remove("NIB_STATE_DIR")
        .env_remove("NIB_AGENT")
        .env_remove("NIB_WAKE_FIRE")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body2.as_bytes())
        .unwrap();
    let mut seen = String::new();
    for _ in 0..50 {
        seen = cmdline(pid);
        if !seen.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "nib --message-stdin failed: {stderr}");
    assert!(!seen.contains(body2), "message body in child argv: {seen}");
    let tr = fs::read_to_string(&transcript).unwrap();
    assert!(tr.contains(body2), "stdin body missing from transcript: {tr}");

    let _ = fs::remove_dir_all(&root);
}
