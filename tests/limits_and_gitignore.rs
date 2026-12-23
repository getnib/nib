#![cfg(unix)]
//! A limit that is reached ends a named agent until a message starts it, and `.nib` stays out of git.
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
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
        let _ = self.nib(&["wake", "-n", "a", "--clear"]).output();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

const TOOL: &str = r#"{"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":"","tool_calls":[{"id":"cID","type":"function","function":{"name":"bash","arguments":"{\"command\":\"CMD\"}"}}]}}],"usage":{"prompt_tokens":1000,"completion_tokens":0}}"#;
const STOP: &str = r#"{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"done\n\nnext wake: WAKE"}}],"usage":{"prompt_tokens":1000,"completion_tokens":0}}"#;

impl Home {
    /// An agent whose model works on for ever: one tool call after the other. 1 dollar for a million
    /// tokens, 1000 tokens a call. A restart after a failure comes after 1 second.
    fn new(tag: &str) -> Self {
        let one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("nib-limits-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".nib")).unwrap();
        fs::write(
            dir.join(".nib/config.json"),
            r#"{"auto_rearm_delay_s":1,"model_prices":{"m":{"in":1.0,"cached":1.0,"out":1.0}}}"#,
        )
        .unwrap();
        let h = Home { dir, _one: one };
        h.says("reply", &TOOL.replace("CMD", "true"));
        let d = h.dir.display();
        fs::write(
            h.dir.join("model"),
            format!("#!/bin/sh\ncat >{d}/request.new; mv {d}/request.new {d}/request\necho x >>{d}/calls\nn=$(wc -l <{d}/calls | tr -d ' ')\nsleep $(cat {d}/slow 2>/dev/null || echo 0)\nf={d}/reply$n; [ -f $f ] || f={d}/reply; sed s/cID/c$n/ $f\n"),
        )
        .unwrap();
        fs::set_permissions(h.dir.join("model"), fs::Permissions::from_mode(0o755)).unwrap();
        h
    }
    /// `reply3` is the answer to the third call, `reply` to every other.
    fn says(&self, file: &str, text: &str) {
        fs::write(self.dir.join(file), text).unwrap();
    }
    fn nib(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        for (k, _) in std::env::vars() {
            if k.starts_with("NIB_") || k == "AGENTS_ROOT" || k == "SAILBOX_ID" {
                c.env_remove(k);
            }
        }
        c.args(args).current_dir(&self.dir).env("HOME", &self.dir).stdin(Stdio::null());
        c.env("NIB_ROOT", &self.dir).env("NIB_STATE_DIR", self.dir.join(".nib")).env("NIB_OWNERS_FILE", "/nonexistent");
        c.env("NIB_MODEL", "m").env("NIB_MODEL_CMD", self.dir.join("model"));
        c
    }
    fn run(&self, args: &[&str]) -> Output {
        self.nib(args).output().unwrap()
    }
    fn calls(&self) -> usize {
        fs::read_to_string(self.dir.join("calls")).unwrap_or_default().lines().count()
    }
    fn file(&self, name: &str) -> String {
        fs::read_to_string(self.dir.join(".nib/agents/a").join(name)).unwrap_or_default()
    }
    fn wait(&self, what: &str, ok: impl Fn() -> bool) {
        let t = Instant::now();
        while !ok() {
            assert!(t.elapsed() < Duration::from_secs(20), "timed out waiting for {what}: {}", self.file("events.jsonl"));
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    /// Nothing starts the agent by itself any more.
    fn rests(&self, calls: usize) {
        std::thread::sleep(Duration::from_secs(5));
        assert_eq!(self.calls(), calls, "paid model calls; it started again by itself: {}", self.file("events.jsonl"));
        assert_eq!(self.file("wake.json"), "", "a wake is left");
    }
}

fn a_limit_ends_it(tag: &str, limit: &str, calls: usize) {
    let h = Home::new(tag);
    let o = h.run(&["-n", "a", limit, "work"]);
    let said = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(said.contains(limit.split('=').next().unwrap()), "{said}");
    assert_eq!(h.calls(), calls);
    h.rests(calls);
    // A message starts it again; its limit is that of the message.
    h.run(&["-n", "a", "max_turns=3", "go on"]);
    assert_eq!(h.calls(), calls + 3);
}

#[test]
fn max_turns_ends_a_named_agent() {
    a_limit_ends_it("turns", "max_turns=2", 2);
}

#[test]
fn max_cost_usd_ends_a_named_agent() {
    a_limit_ends_it("cost", "max_cost_usd=0.0025", 3);
}

#[test]
fn max_minutes_ends_a_named_agent() {
    let h = Home::new("minutes");
    h.says("slow", "0.4");
    let o = h.run(&["-n", "a", "max_minutes=0.01", "work"]); // 0.6 seconds
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
    h.rests(h.calls());
}

#[test]
fn max_minutes_that_run_out_during_a_model_call_end_it_too() {
    let h = Home::new("minutes-http");
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", l.local_addr().unwrap());
    let log = h.dir.join("calls");
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            let _ = writeln!(fs::OpenOptions::new().create(true).append(true).open(&log).unwrap(), "x");
            let _ = s.read(&mut [0u8; 1024]);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(30)); // never answers
                drop(s);
            });
        }
    });
    let mut c = h.nib(&["-n", "a", "max_minutes=0.03", "work"]);
    c.env_remove("NIB_MODEL_CMD").env("NIB_API_BASE", base).env("NIB_API_FORMAT", "openai").env("NIB_API_KEY", "k");
    let o = c.output().unwrap();
    assert!(h.file("meta.json").contains(r#""reason":"max_minutes""#), "{}", String::from_utf8_lossy(&o.stderr));
    h.rests(h.calls());
}

#[test]
fn a_wake_the_agent_set_itself_does_not_get_around_its_limit() {
    let h = Home::new("own-wake");
    h.says("reply1", &TOOL.replace("CMD", &format!("{} wake --in 1s --reason more", env!("CARGO_BIN_EXE_nib"))));
    h.run(&["-n", "a", "max_turns=2", "work"]);
    h.rests(2);
}

#[test]
fn a_run_after_its_own_wake_keeps_the_limits_of_the_command_line() {
    let h = Home::new("carried");
    h.says("reply1", &STOP.replace("WAKE", "in 1s (reason: look again)"));
    assert!(h.run(&["-n", "a", "max_turns=2", "work"]).status.success());
    h.wait("the wake", || h.calls() >= 2);
    h.wait("the limit", || h.file("events.jsonl").contains(r#""reason":"max_turns""#));
    h.rests(3);
    // A message without a limit is a new order: the old limit does not stay for ever.
    h.says("reply8", &STOP.replace("WAKE", "none (reason: finished)"));
    assert!(h.run(&["-n", "a", "go on"]).status.success());
    assert_eq!(h.calls(), 8);
}

/// Nobody chose the 200 turns nib has by default: a long job goes on after them.
#[test]
fn the_default_of_200_turns_does_not_end_a_long_job() {
    let h = Home::new("default");
    h.says("reply202", &STOP.replace("WAKE", "none (reason: finished)"));
    let o = h.run(&["-n", "a", "work"]);
    assert_eq!(o.status.code(), Some(2), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(h.calls(), 200);
    h.wait("the rest of the job", || h.calls() == 202);
    h.rests(202);
}

#[test]
fn a_message_that_arrives_when_the_limit_is_reached_is_answered() {
    let h = Home::new("late");
    h.says("slow", "1");
    let mut run = h.nib(&["-n", "a", "max_turns=1", "work"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    h.wait("the first call", || h.calls() == 1);
    std::thread::sleep(Duration::from_millis(200));
    let o = h.run(&["-n", "a", "NEW MESSAGE"]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("(running)"));
    run.wait().unwrap();
    assert!(fs::read_to_string(h.dir.join("request")).unwrap().contains("NEW MESSAGE"), "the message was never read");
    h.rests(2);
}

// `.nib/.gitignore` was promised in README and SECRETS.md, but never written.

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let o = Command::new("git").args(args).current_dir(dir).env("HOME", dir).output().unwrap();
    assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn a_new_state_folder_stays_out_of_git() {
    let h = Home::new("git");
    h.says("reply", &STOP.replace("WAKE", "none (reason: finished)"));
    for (i, first) in [&["-n", "a", "SECRET task"][..], &["goal", "-n", "a", "--no-ping", "SECRET goal"], &["wake", "-n", "a", "--in", "1h"]].iter().enumerate() {
        let project = h.dir.join(format!("project{i}"));
        fs::create_dir_all(&project).unwrap();
        git(&project, &["init", "-q"]);
        let o = h.nib(first).current_dir(&project).env("NIB_ROOT", &project).env("NIB_STATE_DIR", project.join(".nib")).output().unwrap();
        assert!(o.status.success(), "{first:?}: {}", String::from_utf8_lossy(&o.stderr));
        assert!(project.join(".nib/agents/a").is_dir());
        git(&project, &["add", "-A"]);
        let added = git(&project, &["diff", "--cached", "--name-only"]);
        assert!(!added.contains("agents/") && !added.contains("agents.jsonl") && !added.contains("agents.lock"), "{first:?} puts into git: {added}");
        let _ = h.nib(&["wake", "-n", "a", "--clear"]).env("NIB_ROOT", &project).env("NIB_STATE_DIR", project.join(".nib")).output();
    }
}

#[test]
fn a_gitignore_that_is_there_is_not_touched() {
    let h = Home::new("git-own");
    h.says("reply", &STOP.replace("WAKE", "none (reason: finished)"));
    fs::write(h.dir.join(".nib/.gitignore"), "mine\n").unwrap();
    h.run(&["-n", "a", "task"]);
    assert_eq!(fs::read_to_string(h.dir.join(".nib/.gitignore")).unwrap(), "mine\n");
}
