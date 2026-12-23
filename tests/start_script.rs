#![cfg(target_os = "linux")]
//! On some boxes `nib` is a start script that calls the program under its own name (`exec -a`): it chooses the version
//! and gives an agent its tokens. An agent without a launcher of its own has to be woken through it as well.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/bash\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn timer_and_wake_go_through_the_start_script() {
    let dir = std::env::temp_dir().join(format!("nib-startscript-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".nib")).unwrap();
    let d = dir.canonicalize().unwrap();
    let (start, model, calls) = (d.join("nib.start"), d.join("model"), d.join("calls"));
    script(
        &model,
        "cat >/dev/null\nprintf '%s' '{\"choices\":[{\"finish_reason\":\"stop\",\"message\":{\"role\":\"assistant\",\"content\":\"ok\\n\\nnext wake: none (reason: finished)\"}}],\"usage\":{}}'",
    );
    script(&start, &format!("echo \"$*\" >>{}\nexec -a \"$0\" {} \"$@\"", calls.display(), env!("CARGO_BIN_EXE_nib")));
    fs::write(d.join(".nib/config.json"), serde_json::json!({"model": "m", "model_cmd": [model]}).to_string()).unwrap();
    let nib = |args: &[&str]| {
        let mut c = Command::new(&start);
        for (k, _) in std::env::vars() {
            if k.starts_with("NIB_") || k == "AGENTS_ROOT" || k == "SAILBOX_ID" {
                c.env_remove(k);
            }
        }
        c.env("HOME", &d).env("NIB_ROOT", &d).env("NIB_OWNERS_FILE", "/nonexistent").env("NIB_AGENT_HOMES_FILE", "/nonexistent");
        c.current_dir(&d).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        assert!(c.args(args).status().unwrap().success(), "nib {args:?}");
    };
    nib(&["-n", "w", "first"]);
    nib(&["wake", "-n", "w", "--in", "1s", "--reason", "go on"]);
    let starts = || fs::read_to_string(d.join(".nib/agents/w/events.jsonl")).unwrap().matches("\"kind\":\"start\"").count();
    let t = Instant::now();
    while starts() < 2 && t.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    let calls = fs::read_to_string(&calls).unwrap();
    let (started, seen): (usize, Vec<&str>) = (starts(), calls.lines().collect());
    let _ = fs::remove_dir_all(&d);
    assert_eq!(started, 2, "the wake did not start the agent");
    assert_eq!(seen.iter().filter(|l| l.starts_with("__wake-wait ")).count(), 1, "timer: {seen:?}");
    assert_eq!(seen.iter().filter(|l| l.starts_with("-n w ")).count(), 2, "message and wake: {seen:?}");
}
