#![cfg(target_os = "linux")]
//! A wake is only gone when the agent has really started (2026-12-23: nine wakes were deleted by
//! their timer, then the start program refused or lost the start, and the agents slept on).
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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
        let _ = self.nib(&["wake", "-n", "a", "--clear"]).status();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Home {
    /// Agent `a` with one finished turn and a launcher that does what the file `mode` says when it
    /// has to start an agent. Timers always run. The model takes as long as the file `slow` says.
    fn new(tag: &str) -> Self {
        let one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("nib-kept-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home/.nib")).unwrap();
        let h = Home { dir, _one: one };
        let d = h.dir.display();
        script(
            &h.dir.join("model"),
            &format!(
                "cat >/dev/null\necho call >>{d}/calls\nsleep $(cat {d}/slow)\n\
                 printf '%s' '{{\"choices\":[{{\"finish_reason\":\"stop\",\"message\":{{\"role\":\"assistant\",\"content\":\"done\\n\\nnext wake: none (reason: finished)\"}}}}],\"usage\":{{}}}}'"
            ),
        );
        script(
            &h.dir.join("launcher"),
            &format!(
                "case \"$1\" in __*) exec {nib} \"$@\";; esac\nm=$(cat {d}/mode); echo start >>{d}/starts\n\
                 case $m in\n\
                 error) echo 'launcher: no key' >&2; exit 1;;\n\
                 refuse) echo 'nib: a lives with another user; refused' >&2; exit 4;;\n\
                 queued) echo 'nib: message queued for the relay'; exit 0;;\n\
                 older) echo '{{\"kind\":\"start\",\"t\":9999999999999}}' >>{d}/home/.nib/agents/a/events.jsonl; exit 0;;\n\
                 esac\nexec {nib} \"$@\"",
                nib = env!("CARGO_BIN_EXE_nib")
            ),
        );
        h.set("slow", "0");
        h.set("mode", "ok");
        let o = h.nib(&["-n", "a", "first task"]).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        for f in ["calls", "starts"] {
            let _ = fs::remove_file(h.dir.join(f));
        }
        h
    }
    fn set(&self, file: &str, text: &str) {
        fs::write(self.dir.join(file), text).unwrap();
    }
    fn nib(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        for (k, _) in std::env::vars() {
            if k.starts_with("NIB_") || k.ends_with("_API_KEY") || k == "AGENTS_ROOT" || k == "SAILBOX_ID" {
                c.env_remove(k);
            }
        }
        c.args(args).current_dir(self.dir.join("home")).env("HOME", self.dir.join("home"));
        c.env("NIB_OWNERS_FILE", "/nonexistent").env("NIB_AGENT_HOMES_FILE", "/nonexistent");
        c.env("NIB_MODEL", "good").env("NIB_MODEL_CMD", self.dir.join("model"));
        c.env("NIB_WAKE_BIN", self.dir.join("launcher")).env("NIB_WAKE_RETRY_S", "1,1,1");
        c.stdin(Stdio::null());
        c
    }
    fn wake_in(&self, when: &str) {
        let o = self.nib(&["wake", "-n", "a", "--in", when, "--reason", "look again"]).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    fn agent(&self, file: &str) -> PathBuf {
        self.dir.join("home/.nib/agents/a").join(file)
    }
    fn count(&self, file: &str) -> usize {
        fs::read_to_string(self.dir.join(file)).unwrap_or_default().lines().count()
    }
    fn events(&self, kind: &str) -> Vec<Value> {
        fs::read_to_string(self.agent("events.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|e| e["kind"] == kind)
            .collect()
    }
    /// How often the text of the wake reached the agent.
    fn told(&self) -> usize {
        fs::read_to_string(self.agent("transcript.jsonl")).unwrap_or_default().matches("[self-wake] look again").count()
    }
    fn wait(&self, what: &str, ok: impl Fn() -> bool) {
        let t = Instant::now();
        while !ok() {
            assert!(
                t.elapsed() < Duration::from_secs(20),
                "timed out waiting for {what}; events: {}",
                fs::read_to_string(self.agent("events.jsonl")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    /// The start fails at first in the way `mode` says, then works: the agent must still wake, once.
    fn wakes_after_a_failed_start(&self, mode: &str) {
        self.set("mode", mode);
        self.wake_in("1s");
        self.wait("the failed start", || self.count("starts") == 1);
        assert_eq!(self.told(), 0);
        self.set("mode", "ok");
        self.wait("the turn", || self.count("calls") == 1);
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!((self.count("calls"), self.told()), (1, 1), "exactly one turn");
        assert!(!self.agent("wake.json").exists(), "the wake is gone after the start");
        assert!(self.events("wake_failed").is_empty());
    }
}

#[test]
fn launcher_that_fails() {
    Home::new("error").wakes_after_a_failed_start("error");
}

#[test]
fn launcher_that_refuses_the_name() {
    let h = Home::new("refuse");
    h.wakes_after_a_failed_start("refuse");
    let e = h.events("wake_no_start");
    assert_eq!(e.len(), 1);
    assert!(e[0]["said"].as_str().unwrap().contains("refused"), "{e:?}");
}

/// The relay takes the message (exit code 0) and refuses it later: only a start counts.
#[test]
fn relay_that_takes_the_wake_and_loses_it() {
    Home::new("queued").wakes_after_a_failed_start("queued");
}

#[test]
fn after_three_more_tries_the_failure_is_recorded() {
    let h = Home::new("never");
    h.set("mode", "error");
    h.wake_in("1s");
    h.wait("the recorded failure", || h.events("wake_failed").len() == 1);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(h.count("starts"), 4);
    let e = h.events("wake_failed");
    assert_eq!((e.len(), &e[0]["reason"]), (1, &Value::from("look again")));
    assert!(!h.agent("wake.json").exists());
}

#[test]
fn a_running_agent_gets_the_wake_as_a_message_and_no_second_start() {
    let h = Home::new("running");
    h.set("slow", "4");
    let mut turn = h.nib(&["-n", "a", "long task"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    h.wait("the running turn", || h.count("calls") == 1);
    h.set("slow", "0");
    h.wake_in("1s");
    h.wait("the message", || h.told() == 1);
    turn.wait().unwrap();
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(h.told(), 1, "not told again");
    assert_eq!(h.events("start").len(), 2, "the first and the long task, no third start");
    assert!(!h.agent("wake.json").exists());
}

/// A turn that lasts longer than the first retry is not started or told a second time.
#[test]
fn a_long_turn_is_not_woken_again() {
    let h = Home::new("long");
    h.set("slow", "4");
    h.wake_in("1s");
    h.wait("the start", || h.events("start").len() == 2);
    h.wait("the end of the wake", || !h.agent("wake.json").exists());
    h.wait("the end of the turn", || h.events("stop").len() == 2);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!((h.count("starts"), h.count("calls"), h.told()), (1, 1, 1));
}

/// Behind the launcher may be an older nib that does not remove the wake. Its start still counts.
#[test]
fn a_start_by_an_older_nib_counts() {
    let h = Home::new("older");
    h.set("mode", "older");
    h.wake_in("1s");
    h.wait("the start", || h.count("starts") == 1);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(h.count("starts"), 1);
    assert!(!h.agent("wake.json").exists());
}

#[test]
fn a_cleared_wake_is_not_tried_again() {
    let h = Home::new("clear");
    h.set("mode", "error");
    h.wake_in("1s");
    h.wait("the failed start", || h.events("wake_no_start").len() == 1);
    assert!(h.nib(&["wake", "-n", "a", "--clear"]).status().unwrap().success());
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(h.count("starts"), 1);
}

/// The timer is gone (its process was killed), so the reaper of any nib call fires the wake.
#[test]
fn the_reaper_keeps_the_wake_too() {
    let h = Home::new("reaper");
    h.wake_in("1h");
    let mut w: Value = serde_json::from_str(&fs::read_to_string(h.agent("wake.json")).unwrap()).unwrap();
    let pid = w["timer_pid"].as_u64().unwrap().to_string();
    assert!(Command::new("kill").args(["-9", "--", &pid]).status().unwrap().success());
    w["wake_at_ms"] = Value::from(1_000);
    fs::write(h.agent("wake.json"), w.to_string()).unwrap();
    h.set("mode", "error");
    h.wait("the reaper", || {
        assert!(h.nib(&["__reap"]).stdout(Stdio::null()).status().unwrap().success());
        h.count("starts") == 1
    });
    h.set("mode", "ok");
    h.wait("the turn", || h.count("calls") == 1);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!((h.count("calls"), h.told()), (1, 1));
    assert!(!h.agent("wake.json").exists());
}

/// The agent moved to another box. When the relay confirms the delivery, the wake is done here.
#[test]
fn a_delivery_confirmed_by_the_relay_counts() {
    let h = Home::new("relay");
    fs::write(h.dir.join("owners.json"), r#"{"a":"sb_other"}"#).unwrap();
    let mut c = h.nib(&["wake", "-n", "a", "--in", "1s", "--reason", "look again"]);
    c.env("NIB_OWNERS_FILE", h.dir.join("owners.json")).env("SAILBOX_ID", "sb_here");
    // Setting a wake is refused for a foreign agent, so the owner changes after that.
    fs::rename(h.dir.join("owners.json"), h.dir.join("later.json")).unwrap();
    assert!(c.status().unwrap().success());
    fs::rename(h.dir.join("later.json"), h.dir.join("owners.json")).unwrap();
    let ops = h.dir.join("home/.nib/ops");
    let asked = || -> Vec<String> {
        let d = fs::read_dir(ops.join("outbox")).into_iter().flatten().flatten();
        d.map(|e| e.file_name().to_string_lossy().into_owned()).filter(|f| f.ends_with(".json")).collect()
    };
    h.wait("the message to the relay", || !asked().is_empty());
    let line = serde_json::json!({"file": asked()[0], "ok": true, "result": "delivered"});
    fs::write(ops.join("results.jsonl"), format!("{line}\n")).unwrap();
    h.wait("the end of the wake", || !h.agent("wake.json").exists());
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!((asked().len(), h.count("starts"), h.count("calls")), (1, 1, 0));
    assert!(h.events("wake_failed").is_empty());
}

/// The file of a due wake cannot be read and its timer is gone: still one start, after a failed one.
#[test]
fn a_damaged_wake_file_is_tried_again_too() {
    let h = Home::new("damaged");
    h.wake_in("1h");
    let w: Value = serde_json::from_str(&fs::read_to_string(h.agent("wake.json")).unwrap()).unwrap();
    let pid = w["timer_pid"].as_u64().unwrap().to_string();
    assert!(Command::new("kill").args(["-9", "--", &pid]).status().unwrap().success());
    let mut meta: Value = serde_json::from_str(&fs::read_to_string(h.agent("meta.json")).unwrap()).unwrap();
    meta["next_wake_at_ms"] = Value::from(1_000);
    fs::write(h.agent("meta.json"), meta.to_string()).unwrap();
    fs::write(h.agent("wake.json"), "{\"wake_at\":\"20").unwrap();
    h.set("mode", "error");
    h.wait("the reaper", || {
        assert!(h.nib(&["__reap"]).stdout(Stdio::null()).status().unwrap().success());
        h.count("starts") == 1
    });
    h.set("mode", "ok");
    h.wait("the turn", || h.count("calls") == 1);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!((h.count("calls"), h.told()), (1, 1));
    assert!(!h.agent("wake.json").exists());
}
