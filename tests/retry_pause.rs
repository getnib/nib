#![cfg(unix)]
//! A model that does not answer for hours (limit used up): nib asks it less and less often, and the
//! wake that brings each try stands in the transcript once.

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn the_pause_after_model_errors_grows_until_the_model_answers() {
    let root = std::env::temp_dir().join(format!("nib-pause-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".nib")).unwrap();
    let done = r#"{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"done\n\nnext wake: none (reason: finished)"}}],"usage":{}}"#;
    let model = root.join("model");
    std::fs::write(&model, format!("#!/bin/sh\ncat >/dev/null; [ -e \"$NIB_ROOT/works\" ] || {{ echo limit used up >&2; exit 2; }}\nprintf '%s' '{done}'\n")).unwrap();
    std::fs::set_permissions(&model, std::fs::Permissions::from_mode(0o755)).unwrap();
    let nib = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        c.args(args).current_dir(&root).env("HOME", &root).env("NIB_ROOT", &root);
        c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", &model).env("NIB_AUTO_REARM_DELAY_S", "1");
        for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_RESTARTED", "NIB_WAKE_FIRE", "NIB_WAKE_BIN", "NIB_EXTERNAL_WAKE_SCHEDULER", "NIB_AUTO_REARM"] {
            c.env_remove(k);
        }
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success()
    };
    let delays = || -> Vec<u64> {
        let ev = std::fs::read_to_string(root.join(".nib/agents/a/events.jsonl")).unwrap_or_default();
        let ev = ev.lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok());
        ev.filter(|e| e["kind"] == "auto_rearm").map(|e| e["delay_s"].as_u64().unwrap()).collect()
    };
    let until = |n: usize| {
        let t = Instant::now();
        while delays().len() < n {
            assert!(t.elapsed() < Duration::from_secs(120), "{:?}", delays());
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    assert!(!nib(&["-n", "a", "hello"]));
    until(3);
    std::fs::write(root.join("works"), "").unwrap();
    // A message does not wait for the pause.
    assert!(nib(&["-n", "a", "again"]));
    assert_eq!(delays(), [1, 2, 4]);
    let transcript = std::fs::read_to_string(root.join(".nib/agents/a/transcript.jsonl")).unwrap();
    assert_eq!(transcript.matches("auto-rearm after model_error").count(), 1, "{transcript}");
    std::fs::remove_file(root.join("works")).unwrap();
    assert!(!nib(&["-n", "a", "third"]));
    assert_eq!(delays(), [1, 2, 4, 1], "the model had answered in between");
    nib(&["wake", "-n", "a", "--clear"]);
    let _ = std::fs::remove_dir_all(&root);
}
