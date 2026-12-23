#![cfg(target_os = "linux")]
//! wake.json keeps the process number of its timer. After a restart of the box that number may
//! belong to any other program: nib never ends a program by it. A real timer ends by itself.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nib-timer-it-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".nib")).unwrap();
    let body = r#"cat >/dev/null; printf '%s' '{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"done\n\nnext wake: none (reason: finished)"}}],"usage":{}}'"#;
    std::fs::write(d.join("model"), format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(d.join("model"), std::fs::Permissions::from_mode(0o755)).unwrap();
    d
}

fn nib(root: &Path, args: &[&str]) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
    c.args(args).current_dir(root).env("HOME", root).env("NIB_ROOT", root).stdin(Stdio::null());
    c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", root.join("model"));
    for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_RESTARTED", "NIB_WAKE_FIRE", "NIB_WAKE_BIN", "NIB_EXTERNAL_WAKE_SCHEDULER"] {
        c.env_remove(k);
    }
    let out = c.output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// Process numbers of the timers that wait for agents below `root`.
fn timers(root: &Path) -> Vec<String> {
    let mark = root.display().to_string();
    let list = std::fs::read_dir("/proc").unwrap().filter_map(|e| e.ok()?.file_name().into_string().ok());
    list.filter(|p| {
        let args = std::fs::read(format!("/proc/{p}/cmdline")).unwrap_or_default();
        let args = String::from_utf8_lossy(&args);
        args.contains("__wake-wait") && args.contains(&mark)
    })
    .collect()
}

#[test]
fn a_program_with_an_old_timer_number_is_left_alone() {
    let root = root("number");
    nib(&root, &["-n", "a", "first"]);
    let ways: [&[&str]; 4] = [
        &["-n", "a", "message"],
        &["wake", "-n", "a", "--in", "1h", "--reason", "later"],
        &["wake", "-n", "a", "--clear"],
        &["-n", "a", "--fresh", "again"],
    ];
    for way in ways {
        let mut other = Command::new("sleep").arg("60").spawn().unwrap();
        let wake = format!(
            r#"{{"wake_at":"2099-01-01T00:00:00Z","wake_at_ms":4070908800000,"reason":"x","set_at_ms":1,"token":"t","timer_pid":{}}}"#,
            other.id()
        );
        std::fs::write(root.join(".nib/agents/a/wake.json"), wake).unwrap();
        nib(&root, way);
        std::thread::sleep(Duration::from_millis(200));
        let ended = other.try_wait().unwrap();
        let _ = other.kill();
        let _ = other.wait();
        assert!(ended.is_none(), "{way:?} ended a program that is not a timer: {ended:?}");
    }
    nib(&root, &["wake", "-n", "a", "--clear"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_replaced_or_cleared_timer_ends_by_itself() {
    let root = root("ends");
    nib(&root, &["-n", "a", "first"]);
    let until = |n: usize| {
        let t = Instant::now();
        while timers(&root).len() != n {
            assert!(t.elapsed() < Duration::from_secs(10), "timers: {:?}, expected {n}", timers(&root));
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    for _ in 0..3 {
        nib(&root, &["wake", "-n", "a", "--in", "1h", "--reason", "later"]);
    }
    until(1);
    nib(&root, &["wake", "-n", "a", "--clear"]);
    until(0);
    let _ = std::fs::remove_dir_all(&root);
}
