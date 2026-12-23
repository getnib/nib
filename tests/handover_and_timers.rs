#![cfg(unix)]
//! What the launcher, the wake timer and the reaper pass on to the process they start, seen from
//! outside with the real binary. Each check fails with exactly one fault that no other test
//! noticed; the letter and number is the entry in SURVIVORS.md.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One test at a time: a script being written while another test forks is "Text file busy".
static SERIAL: Mutex<()> = Mutex::new(());

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A folder with an agent `t`, removed at the end.
struct Place(PathBuf);
impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Place {
    fn new(tag: &str) -> Self {
        let d = std::env::temp_dir().join(format!("nib-handover-it-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join(".nib/agents/t/out")).unwrap();
        Self(d.canonicalize().unwrap())
    }
    fn dir(&self) -> PathBuf {
        self.0.join(".nib/agents/t")
    }
    fn read(&self, f: &str) -> String {
        fs::read_to_string(self.0.join(f)).unwrap_or_default()
    }
    /// The registry line of agent `t`.
    fn register(&self, fields: serde_json::Value) {
        let mut line = serde_json::json!({"name": "t", "pid": 0, "status": "stopped"});
        for (k, v) in fields.as_object().unwrap() {
            line[k] = v.clone();
        }
        fs::write(self.0.join(".nib/agents.jsonl"), format!("{line}\n")).unwrap();
    }
    fn wake(&self, at_ms: u64) {
        let w = serde_json::json!({"wake_at": "2026-01-01T00:00:00Z", "wake_at_ms": at_ms, "reason": "look", "set_at_ms": 1, "token": "tok"});
        fs::write(self.dir().join("wake.json"), w.to_string()).unwrap();
    }
    fn nib(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        c.args(args).current_dir(&self.0).stdin(Stdio::null());
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("NIB_") {
                c.env_remove(k);
            }
        }
        c.env("HOME", &self.0).env("NIB_ROOT", &self.0);
        c
    }
    fn with_model(&self, args: &[&str]) -> Command {
        let mut c = self.nib(args);
        c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", self.0.join("model"));
        c
    }
    fn model(&self, message: &str) {
        script(
            &self.0.join("model"),
            &format!(r#"cat >/dev/null; printf '%s' '{{"choices":[{{"finish_reason":"stop","message":{message}}}],"usage":{{}}}}'"#),
        );
    }
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(30), "waited in vain: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn text(o: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

const DONE: &str = r#"{"role":"assistant","content":"done\n\nnext wake: none (reason: finished)"}"#;

/// H03, H04, H06, H08, H10: place, options, launcher name and exit code survive the hand-over.
#[test]
fn the_launcher_gets_the_place_and_options_and_the_sender_the_exit_code() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let b = Place::new("place");
    let launcher = b.0.join("launcher");
    script(&launcher, r#"printf '%s|' "$PWD" "$NIB_ROOT" "$NIB_STATE_DIR" "$NIB_WAKE_BIN" "$*" > "$HOME/called"; exit 3"#);
    let (root, state) = (b.0.join("project"), b.0.join(".nib"));
    fs::create_dir_all(&root).unwrap();
    let start = serde_json::json!({"state_dir": state, "set": {}, "env": {"NIB_ROOT": root, "NIB_WAKE_BIN": launcher}});
    fs::write(b.dir().join("start.json"), start.to_string()).unwrap();
    b.register(serde_json::json!({}));
    let out = b.nib(&["-p", "-n", "t", "question"]).output().unwrap();
    let called = b.read("called");
    let got: Vec<&str> = called.split('|').collect();
    assert_eq!(got.len(), 6, "{called:?} {}", text(&out));
    let paths = |p: &Path| p.to_str().unwrap().to_string();
    assert_eq!(got[..4], [paths(&root), paths(&root), paths(&state), paths(&launcher)]);
    assert!(got[4].starts_with("-p "), "one-shot stays one-shot: {}", got[4]);
    assert_eq!(out.status.code(), Some(3), "a failed run is not reported as done");
}

/// H07: a launcher that cannot be started does not swallow the message.
#[test]
fn a_message_survives_a_launcher_that_cannot_start() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let b = Place::new("broken");
    b.model(DONE);
    fs::write(b.0.join("launcher"), "not a program").unwrap(); // there, but not executable
    b.register(serde_json::json!({"launcher": b.0.join("launcher")}));
    let out = b.with_model(&["-n", "t", "question"]).output().unwrap();
    assert!(out.status.success() && text(&out).contains("done"), "{}", text(&out));
    assert!(b.read(".nib/agents/t/transcript.jsonl").contains("question"));
}

/// H02: the mark of a hand-over ends with it. A job the agent leaves behind may message the
/// agent later, and that must go through the launcher again.
#[test]
fn the_restart_mark_is_not_passed_to_the_agents_own_commands() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let b = Place::new("mark");
    script(
        &b.0.join("model"),
        &format!(
            r#"cd "$(dirname "$0")"; cat >/dev/null
if [ -f asked ]; then m='{DONE}'; else touch asked
m='{{"role":"assistant","content":"","tool_calls":[{{"id":"c1","type":"function","function":{{"name":"bash","arguments":"{{\"command\":\"echo mark=$NIB_RESTARTED > \\\"$HOME/seen\\\"\"}}"}}}}]}}'; fi
printf '{{"choices":[{{"finish_reason":"stop","message":%s}}],"usage":{{}}}}' "$m""#
        ),
    );
    let out = b.with_model(&["-n", "t", "question"]).env("NIB_RESTARTED", "t").output().unwrap();
    assert_eq!(b.read("seen"), "mark=\n", "{}", text(&out));
}

/// M07: a wake that finds the agent already running is a note, not a reason to drop its next wake.
#[test]
fn a_self_wake_to_a_running_agent_keeps_its_next_wake() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let b = Place::new("selfwake");
    for (fire, kept) in [(Some("1"), true), (None, false)] {
        b.register(serde_json::json!({"pid": std::process::id(), "status": "running"}));
        b.wake(now_ms() + 3_600_000);
        let mut c = b.nib(&["-n", "t", "[self-wake] look"]);
        if let Some(v) = fire {
            c.env("NIB_WAKE_FIRE", v);
        }
        let out = c.output().unwrap();
        assert!(text(&out).contains("sent to t (running)"), "{}", text(&out));
        assert_eq!(b.dir().join("wake.json").exists(), kept, "fire {fire:?}");
    }
}

/// M09: a message to a sleeping agent replaces its wake, or it runs once more for nothing.
#[test]
fn a_message_to_a_sleeping_agent_cancels_its_wake() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let b = Place::new("sleeping");
    b.model(r#"{"role":"assistant","content":"done"}"#);
    b.register(serde_json::json!({}));
    b.wake(now_ms() + 3_600_000);
    let out = b.with_model(&["-n", "t", "question"]).env("NIB_REQUIRE_WAKE_DECISION", "0").output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(!b.dir().join("wake.json").exists());
}

/// W06, W07: an agent that got its model with `-m` is woken with that model, by timer and reaper.
#[test]
fn a_wake_carries_the_model_the_agent_was_started_with() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let b = Place::new("model");
    let bin = b.0.join("fake-nib");
    // It says that the agent has started, or the timer tries again for an hour.
    script(&bin, r#"printf '%s %s\n' "$NIB_MODEL" "$*" >> "$HOME/called"; echo '{"kind":"start"}' >> "$HOME/.nib/agents/t/events.jsonl""#);
    let start = serde_json::json!({"state_dir": b.0.join(".nib"), "set": {}, "env": {"NIB_ROOT": b.0, "NIB_WAKE_BIN": bin, "NIB_MODEL": "only-by-option"}});
    fs::write(b.dir().join("start.json"), start.to_string()).unwrap();
    fs::write(b.dir().join("meta.json"), r#"{"status":"stopped","model":"only-by-option"}"#).unwrap();
    b.register(serde_json::json!({}));
    let state = b.0.join(".nib");
    let past = (now_ms() - 1000).to_string();
    let timer = ["__wake-wait", "--dir", state.to_str().unwrap(), "--root", b.0.to_str().unwrap(), "-n", "t", "--at-ms", &past, "--token", "tok"];
    for args in [&timer[..], &["__reap"]] {
        let _ = fs::remove_file(b.0.join("called"));
        b.wake(now_ms() - 1000);
        // The model of the shell that fires the wake is another one.
        let out = b.nib(args).env("NIB_MODEL", "of-this-shell").output().unwrap();
        assert!(out.status.success(), "{}", text(&out));
        // The reaper also starts the timer for a second try.
        let woken = || b.read("called").lines().find(|l| l.contains(" -n t ") && !l.contains("__wake-wait")).map(String::from);
        until("the wake", || woken().is_some());
        assert!(woken().unwrap().starts_with("only-by-option "), "{}: {}", args[0], b.read("called"));
    }
}

/// Ends everything a command left in its process group, as a tool timeout or a closed terminal does.
fn end_group(mut c: Command) -> Output {
    let child = c.process_group(0).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let group = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
    let out = child.wait_with_output().unwrap();
    // The leader is gone; an error means that nobody else was in its group.
    let _ = rustix::process::kill_process_group(group, rustix::process::Signal::Kill);
    out
}

/// W32, W34: a wake timer and an agent started by the reaper outlive the command that started them.
#[test]
fn timers_and_woken_agents_outlive_the_command_that_started_them() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let b = Place::new("group");
    let bin = b.0.join("fake-nib");
    // stdout and stderr are not the caller's; it runs for a moment, then says that it got there.
    script(&bin, r#"sleep 1; printf '%s\n' "$1" >> "$HOME/lived""#);
    b.register(serde_json::json!({}));
    b.wake(now_ms() - 1000);
    let out = end_group({
        let mut c = b.nib(&["__reap"]);
        c.env("NIB_WAKE_BIN", &bin);
        c
    });
    assert!(out.status.success(), "{}", text(&out));
    until("the woken agent", || b.read("lived").contains("-n"));
    let out = end_group({
        let mut c = b.nib(&["wake", "-n", "t", "--in", "1h"]);
        c.env("NIB_WAKE_BIN", &bin);
        c
    });
    assert!(out.status.success(), "{}", text(&out));
    until("the timer", || b.read("lived").contains("__wake-wait"));
}

/// L06: the agent stops while a message is on its way, but its process is not gone yet. The sender
/// must wait for that process, not start a second one beside it.
#[test]
fn a_sender_waits_for_the_process_that_is_just_stopping() {
    use rustix::fs::{flock, FlockOperation};
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let b = Place::new("stopping");
    script(
        &b.0.join("model"),
        &format!(r#"cat >/dev/null; touch "$HOME/started"; printf '%s' '{{"choices":[{{"finish_reason":"stop","message":{DONE}}}],"usage":{{}}}}'"#),
    );
    let lock = |f: &str| {
        let f = fs::File::create(b.dir().join(f)).unwrap();
        flock(&f, FlockOperation::LockExclusive).unwrap();
        f
    };
    // This test is the running agent. It is just looking for messages a last time.
    let (run, transcript) = (lock("run.lock"), lock("transcript.lock"));
    b.register(serde_json::json!({"pid": std::process::id(), "status": "running"}));
    let sender = b.with_model(&["-n", "t", "question"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(700)); // the sender saw it running and waits
    b.register(serde_json::json!({})); // stopped
    drop(transcript);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!b.0.join("started").exists(), "two processes of one agent");
    drop(run); // the process is gone
    let out = sender.wait_with_output().unwrap();
    assert!(out.status.success() && text(&out).contains("done"), "{}", text(&out));
}
