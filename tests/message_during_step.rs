#![cfg(unix)]
//! A message that arrives during a step which ends in a tool call stands after that step, once. Filed
//! before the call, the model takes it as dealt with: it made the call without knowing the message. Filed
//! after the step, the model answers only it and forgets what it was asked before: `UNANSWERED` tells it.
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// One test at a time: a script being written while another test forks is "Text file busy".
static SERIAL: Mutex<()> = Mutex::new(());

struct Home {
    dir: PathBuf,
    _one: MutexGuard<'static, ()>,
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Home {
    /// The first answer calls bash with `command`, every later one is "done". An answer takes as many
    /// seconds as `slow` says. `req-N` is the Nth request.
    fn new(tag: &str, command: &str, slow: &str) -> Self {
        let one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("nib-step-it-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".nib")).unwrap();
        let args = serde_json::json!({"command": command}).to_string();
        let call = serde_json::json!({"choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "content": "",
            "tool_calls": [{"id": "call-1", "type": "function", "function": {"name": "bash", "arguments": args}}]}}], "usage": {}});
        let done = serde_json::json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant",
            "content": "done\n\nnext wake: none (reason: finished)"}}], "usage": {}});
        fs::write(dir.join("call.json"), call.to_string()).unwrap();
        fs::write(dir.join("done.json"), done.to_string()).unwrap();
        fs::write(dir.join("slow"), slow).unwrap();
        let body = "cd \"$NIB_ROOT\"; echo x >>calls; n=$(wc -l <calls | tr -d ' '); cat >req-$n.new; mv req-$n.new req-$n; sleep $(cat slow); if [ $n = 1 ]; then cat call.json; else cat done.json; fi";
        fs::write(dir.join("model"), format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(dir.join("model"), fs::Permissions::from_mode(0o755)).unwrap();
        Home { dir, _one: one }
    }
    fn nib(&self, message: &str) -> Child {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        for (k, _) in std::env::vars() {
            if k.starts_with("NIB_") || k == "AGENTS_ROOT" || k == "SAILBOX_ID" {
                c.env_remove(k);
            }
        }
        c.args(["-n", "a", message]).current_dir(&self.dir).env("HOME", &self.dir).stdin(Stdio::null());
        c.env("NIB_ROOT", &self.dir).env("NIB_STATE_DIR", self.dir.join(".nib")).env("NIB_OWNERS_FILE", "/nonexistent");
        c.env("NIB_MODEL", "m").env("NIB_MODEL_CMD", self.dir.join("model"));
        c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    }
    fn wait(&self, file: &str) {
        let t = Instant::now();
        while !self.dir.join(file).exists() {
            assert!(t.elapsed() < Duration::from_secs(20), "{file} did not come");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    /// The messages of a request or of the transcript in short: the text of a user message, `call`,
    /// `result` with its first line, `UNANSWERED` for nib's line about it, or the text of an answer.
    fn short(messages: &[Value]) -> Vec<String> {
        let first = |m: &Value| m["content"].as_str().unwrap_or("").lines().next().unwrap_or("").to_string();
        messages.iter().filter(|m| m["role"] != "system" && m["role"] != "developer").map(|m| match m["role"].as_str() {
            Some("tool") => format!("result {}", first(m)),
            Some("assistant") if m["tool_calls"].is_array() => "call".into(),
            _ if first(m).starts_with("[nib] The message(s) just above came while") => "UNANSWERED".into(),
            _ => first(m),
        }).collect()
    }
    fn request(&self, n: usize) -> Vec<String> {
        let v: Value = serde_json::from_str(&fs::read_to_string(self.dir.join(format!("req-{n}"))).unwrap()).unwrap();
        Self::short(v["messages"].as_array().unwrap())
    }
    fn transcript(&self) -> Vec<String> {
        let t = fs::read_to_string(self.dir.join(".nib/agents/a/transcript.jsonl")).unwrap();
        Self::short(&t.lines().map(|l| serde_json::from_str(l).unwrap()).collect::<Vec<Value>>())
    }
}

#[test]
fn a_message_during_the_model_call_stands_after_the_step() {
    let h = Home::new("model", "echo out", "1");
    let mut run = h.nib("A");
    h.wait("req-1");
    assert!(h.nib("B").wait().unwrap().success());
    assert!(h.nib("C").wait().unwrap().success());
    assert!(run.wait().unwrap().success());
    assert_eq!(h.request(2), ["A", "call", "result out", "B", "C", "UNANSWERED"]);
    assert_eq!(h.transcript(), ["A", "call", "result out", "B", "C", "UNANSWERED", "done"]);
}

/// The same when nib has added a line of its own to the request, here the reminder about the last stop.
#[test]
fn a_message_during_a_call_with_a_reminder_stands_after_the_step() {
    let h = Home::new("reminder", "echo out", "1");
    fs::create_dir_all(h.dir.join(".nib/agents/a")).unwrap();
    fs::write(h.dir.join(".nib/agents/a/advise_state.json"), r#"{"wake_reminder":true}"#).unwrap();
    let mut run = h.nib("A");
    h.wait("req-1");
    let reminder = h.request(1)[1].clone();
    assert!(reminder.starts_with("[wake] "), "{reminder}");
    assert!(h.nib("B").wait().unwrap().success());
    assert!(run.wait().unwrap().success());
    assert_eq!(h.request(2), ["A", &reminder, "call", "result out", "B", "UNANSWERED"]);
    assert_eq!(h.transcript(), ["A", &reminder, "call", "result out", "B", "UNANSWERED", "done"]);
}

#[test]
fn a_message_during_the_tool_stands_after_its_result() {
    let h = Home::new("tool", "touch tool-runs; sleep 1; echo out", "0");
    let mut run = h.nib("A");
    h.wait("tool-runs");
    assert!(h.nib("B").wait().unwrap().success());
    assert!(run.wait().unwrap().success());
    assert_eq!(h.request(2), ["A", "call", "result out", "B", "UNANSWERED"]);
    assert_eq!(h.transcript(), ["A", "call", "result out", "B", "UNANSWERED", "done"], "the call stands there once");
}

#[test]
fn messages_during_both_keep_their_order() {
    let h = Home::new("both", "touch tool-runs; sleep 1; echo out", "1");
    let mut run = h.nib("A");
    h.wait("req-1");
    assert!(h.nib("B").wait().unwrap().success());
    h.wait("tool-runs");
    assert!(h.nib("C").wait().unwrap().success());
    assert!(run.wait().unwrap().success());
    assert_eq!(h.request(2), ["A", "call", "result out", "B", "C", "UNANSWERED"]);
}

/// nib is killed while the tool runs: the waiting message is still there, after the call.
#[test]
fn a_crash_in_the_step_keeps_the_message() {
    let h = Home::new("crash", "touch tool-runs; sleep 2; echo out", "1");
    let mut run = h.nib("A");
    h.wait("req-1");
    assert!(h.nib("B").wait().unwrap().success());
    h.wait("tool-runs");
    let meta: Value = serde_json::from_str(&fs::read_to_string(h.dir.join(".nib/agents/a/meta.json")).unwrap()).unwrap();
    let pid = rustix::process::Pid::from_raw(meta["pid"].as_i64().unwrap() as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::Kill).unwrap();
    let _ = run.wait();
    assert!(h.nib("C").wait().unwrap().success());
    let sent = h.request(2);
    let at = |t: &str| sent.iter().position(|m| m == t).unwrap_or_else(|| panic!("{t} is missing: {sent:?}"));
    assert!(at("call") < at("B") && at("B") < at("C"), "{sent:?}");
    assert_eq!(sent.iter().filter(|m| *m == "call" || *m == "B").count(), 2, "{sent:?}");
}

/// Somebody shortens the transcript while the tool runs, and a message comes. The edit counts, the
/// message is there, and the result has a call to belong to.
#[test]
fn a_cut_during_the_tool_loses_nothing() {
    let h = Home::new("cut", "touch tool-runs; sleep 1; echo out", "0");
    let mut run = h.nib("A");
    h.wait("tool-runs");
    let t = h.dir.join(".nib/agents/a/transcript.jsonl");
    fs::write(&t, "{\"role\":\"user\",\"content\":\"NOTES\"}\n").unwrap();
    assert!(h.nib("B").wait().unwrap().success());
    assert!(run.wait().unwrap().success());
    assert_eq!(h.request(2), ["NOTES", "B", "call", "result out"]);
}
