#![cfg(target_os = "linux")]
//! nib is killed while a bash command of the agent runs. The command goes on; the agent must hear
//! that, or it starts the same command a second time beside the first one.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A model that runs `command` once, and answers as soon as the last message is not a tool call of
/// its own any more. Every request is kept as req-N.
fn root(tag: &str, command: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nib-cutoff-it-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".nib")).unwrap();
    let call = format!(
        r#"{{"choices":[{{"finish_reason":"tool_calls","message":{{"role":"assistant","content":"","tool_calls":[{{"id":"c1","type":"function","function":{{"name":"bash","arguments":"{{\"command\":\"{command}\"}}"}}}}]}}}}],"usage":{{}}}}"#
    );
    std::fs::write(d.join("call.json"), call).unwrap();
    let done = r#"{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"done\n\nnext wake: none (reason: finished)"}}],"usage":{}}"#;
    std::fs::write(d.join("done.json"), done).unwrap();
    let body = "cd \"$NIB_ROOT\"; echo x >> calls; n=$(wc -l < calls); cat > req-$n; if [ $n = 1 ]; then cat call.json; else cat done.json; fi";
    std::fs::write(d.join("model"), format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(d.join("model"), std::fs::Permissions::from_mode(0o755)).unwrap();
    d
}

fn nib(root: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
    c.args(args).current_dir(root).env("HOME", root).env("NIB_ROOT", root).stdin(Stdio::null());
    c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", root.join("model"));
    for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_RESTARTED", "NIB_WAKE_FIRE", "NIB_WAKE_BIN"] {
        c.env_remove(k);
    }
    c.stdout(Stdio::null()).stderr(Stdio::null());
    c
}

fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(20), "{what} did not come");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Kill the agent's nib during its command, `then` wait for something, send a message, and give back
/// what the model was sent with it.
fn after_a_kill(root: &Path, then: impl Fn()) -> String {
    let mut first = nib(root, &["-n", "a", "long job"]).spawn().unwrap();
    // nib notes the command right after its start.
    until("the command", || root.join("runs").exists() && root.join(".nib/agents/a/command.json").exists());
    let meta = std::fs::read_to_string(root.join(".nib/agents/a/meta.json")).unwrap();
    let pid = serde_json::from_str::<serde_json::Value>(&meta).unwrap()["pid"].as_i64().unwrap();
    let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::Kill).unwrap();
    first.wait().unwrap();
    then();
    assert!(nib(root, &["-n", "a", "go on"]).status().unwrap().success());
    std::fs::read_to_string(root.join("req-2")).unwrap()
}

#[test]
fn the_agent_hears_that_its_command_still_runs() {
    let root = root("runs", "echo run >> runs; sleep 4; echo finished >> runs");
    let sent = after_a_kill(&root, || {});
    assert!(sent.contains("STILL RUNNING (pid ") && sent.contains("sleep 4"), "{sent}");
    until("the end of the command, which nobody ended", || {
        std::fs::read_to_string(root.join("runs")).unwrap().contains("finished")
    });
    // Said once.
    assert!(nib(&root, &["-n", "a", "and now"]).status().unwrap().success());
    let later = std::fs::read_to_string(root.join("req-3")).unwrap();
    assert_eq!(later.matches("STILL RUNNING").count(), 1, "{later}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_agent_hears_that_its_command_has_ended_and_where_its_output_is() {
    let root = root("ended", "echo run >> runs; sleep 1; echo RESULT-42; echo finished >> runs");
    let sent = after_a_kill(&root, || {
        until("the end of the command", || std::fs::read_to_string(root.join("runs")).unwrap().contains("finished"));
        std::thread::sleep(Duration::from_millis(300));
    });
    assert!(sent.contains("It has ended since") && !sent.contains("STILL RUNNING"), "{sent}");
    let at = sent.find("Its output: ").expect("names the output") + "Its output: ".len();
    let file: String = sent[at..].chars().take_while(|c| *c != '"').collect();
    assert!(std::fs::read_to_string(&file).unwrap().contains("RESULT-42"), "{file}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_command_that_was_not_cut_off_is_not_mentioned() {
    let root = root("whole", "echo run >> runs");
    assert!(nib(&root, &["-n", "a", "short job"]).status().unwrap().success());
    assert!(!root.join(".nib/agents/a/command.json").exists());
    assert!(nib(&root, &["-n", "a", "go on"]).status().unwrap().success());
    let sent = std::fs::read_to_string(root.join("req-3")).unwrap();
    assert!(!sent.contains("nib was ended while"), "{sent}");
    let _ = std::fs::remove_dir_all(&root);
}
