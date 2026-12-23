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
    /// has to start an agent. Timers always run. The model takes as long as the file `slow` says
    /// (read before the call is counted: a test changes the file as soon as it sees the call).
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
                "cat >/dev/null\ns=$(cat {d}/slow)\necho call >>{d}/calls\nsleep $s\n\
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

// From the review of #177 (nib-opus-review): attacks on the promise "once, and only the start removes it".

impl Home {
    fn cmd(&self, retry: &str, args: &[&str]) -> Command {
        let mut c = self.nib(args);
        c.env("NIB_WAKE_RETRY_S", retry).stdout(Stdio::null()).stderr(Stdio::null());
        c
    }
    /// A wake that is overdue and has no timer (its box was restarted).
    fn overdue(&self, token: &str) {
        fs::write(
            self.agent("wake.json"),
            format!(r#"{{"wake_at":"2026-01-01T00:00:00Z","wake_at_ms":1767225600000,"reason":"look again","set_at_ms":1,"token":"{token}"}}"#),
        )
        .unwrap();
    }
    fn running(&self) -> bool {
        fs::read_to_string(self.dir.join("home/.nib/agents.jsonl")).unwrap_or_default().contains("\"status\":\"running\"")
    }
    fn rest(&self) {
        std::thread::sleep(Duration::from_millis(400));
        self.wait("the agent to rest", || !self.running());
    }
    /// The model answers with this text; it notes how many of it run at once.
    fn says(&self, text: &str) {
        let d = self.dir.display();
        script(
            &self.dir.join("model.new"),
            &format!(
                "cat >/dev/null\necho call >>{d}/calls\nmkdir -p {d}/busy; touch {d}/busy/$$; ls {d}/busy | wc -l >>{d}/peak\nsleep $(cat {d}/slow)\nrm {d}/busy/$$\n\
                 printf '%s' '{{\"choices\":[{{\"finish_reason\":\"stop\",\"message\":{{\"role\":\"assistant\",\"content\":\"done\\n\\n{text}\"}}}}],\"usage\":{{}}}}'"
            ),
        );
        fs::rename(self.dir.join("model.new"), self.dir.join("model")).unwrap();
    }
    fn peak(&self) -> u32 {
        fs::read_to_string(self.dir.join("peak")).unwrap_or_default().lines().filter_map(|l| l.trim().parse().ok()).max().unwrap_or(0)
    }
}

#[test]
fn x1_reapers_at_the_same_moment_fire_a_wake_once() {
    let h = Home::new("x1");
    h.says("next wake: none (reason: finished)");
    let mut more = Vec::new();
    for round in 1..=5 {
        std::thread::sleep(Duration::from_millis(2500)); // the timer of the round before ends
        h.overdue(&format!("tok{round}"));
        let all: Vec<_> = (0..12).map(|_| h.cmd("60,60,60", &["__reap"]).spawn().unwrap()).collect();
        for mut c in all {
            c.wait().unwrap();
        }
        h.wait("the text of this round", || h.told() >= round);
        h.rest();
        let fired = h.events("wake_fire").iter().filter(|e| e["reason"] == "look again").count();
        if fired > round + more.len() {
            more.push(round);
        }
    }
    let _ = h.cmd("60", &["wake", "-n", "a", "--clear"]).status();
    assert!(more.is_empty() && h.told() == 5, "fired more than once in rounds {more:?}; the text reached the agent {} times in 5 rounds; model calls {}; at once {}", h.told(), h.count("calls"), h.peak());
}

#[test]
fn x2_a_start_program_that_ends_late_does_not_remove_the_next_wake() {
    let h = Home::new("x2");
    let d = h.dir.display();
    // 1st start: works, but the program stays for a while. 2nd: fails. 3rd: works.
    script(
        &h.dir.join("launcher"),
        &format!(
            "case \"$1\" in __*) exec {nib} \"$@\";; esac\necho start >>{d}/starts\ncase $(wc -l <{d}/starts) in 1) {nib} \"$@\"; sleep 5;; 2) exit 1;; *) exec {nib} \"$@\";; esac",
            nib = env!("CARGO_BIN_EXE_nib")
        ),
    );
    h.says("next wake: in 2s (reason: second look)");
    assert!(h.cmd("7,7,7", &["wake", "-n", "a", "--in", "1s", "--reason", "look again"]).status().unwrap().success());
    h.wait("the failed second start", || h.count("starts") == 2);
    h.says("next wake: none (reason: finished)");
    std::thread::sleep(Duration::from_secs(12));
    let w = fs::read_to_string(h.agent("wake.json")).unwrap_or_default();
    assert!(h.count("calls") == 2, "the second wake is gone: starts {}, turns {}, wake file {w:?}", h.count("starts"), h.count("calls"));
}

#[test]
fn x3_a_launcher_that_returns_at_once_and_an_older_nib_get_one_start() {
    let h = Home::new("x3");
    let d = h.dir.display();
    // Like `setsid nib ... &` in a wrapper; the older nib writes its start event, but leaves the wake.
    script(
        &h.dir.join("launcher"),
        &format!(
            "case \"$1\" in __*) exec {nib} \"$@\";; esac\n(sleep 1; echo '{{\"kind\":\"start\",\"t\":9999999999999}}' >>{d}/home/.nib/agents/a/events.jsonl; echo turn >>{d}/turns) >/dev/null 2>&1 &\nexit 0",
            nib = env!("CARGO_BIN_EXE_nib")
        ),
    );
    assert!(h.cmd("3,3,3", &["wake", "-n", "a", "--in", "1s", "--reason", "look again"]).status().unwrap().success());
    std::thread::sleep(Duration::from_secs(13));
    assert_eq!(h.count("turns"), 1, "turns for one wake");
}

fn next_wake_of_a_running_agent(tag: &str, by_reaper: bool) {
    let h = Home::new(tag);
    h.says("next wake: in 40m (reason: later)");
    h.set("slow", "3");
    let mut run = h.cmd("60,60,60", &["-n", "a", "long work"]).spawn().unwrap();
    h.wait("the model call", || h.count("calls") == 1);
    if by_reaper {
        h.overdue("tok");
        h.cmd("60,60,60", &["__reap"]).status().unwrap();
    } else {
        assert!(h.cmd("60,60,60", &["wake", "-n", "a", "--in", "1s", "--reason", "look again"]).status().unwrap().success());
    }
    h.wait("the wake as a message", || h.events("ping").len() == 1);
    h.set("slow", "0");
    run.wait().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let w: Value = serde_json::from_str(&fs::read_to_string(h.agent("wake.json")).unwrap_or_default()).unwrap_or(Value::Null);
    assert_eq!(w["reason"], "later", "the agent said `next wake: in 40m`, stored is: {w}");
}

#[test]
fn x4_a_wake_fired_by_the_reaper_into_a_running_agent_does_not_cost_its_next_wake() {
    next_wake_of_a_running_agent("x4", true);
}

#[test]
fn x5_a_wake_fired_by_the_timer_into_a_running_agent_does_not_cost_its_next_wake() {
    next_wake_of_a_running_agent("x5", false);
}

#[test]
fn x6_a_message_and_the_wake_in_the_same_moment() {
    let h = Home::new("x6");
    h.says("next wake: none (reason: finished)");
    h.set("slow", "0.2");
    let mut twice = 0;
    for round in 0..8u64 {
        let before = h.told();
        assert!(h.cmd("60,60,60", &["wake", "-n", "a", "--in", "1s", "--reason", "look again"]).status().unwrap().success());
        std::thread::sleep(Duration::from_millis(900 + round * 30));
        let _ = h.cmd("60,60,60", &["-n", "a", &format!("MSG-{round}.")]).status();
        h.rest();
        twice += usize::from(h.told() > before + 1);
        assert!(!h.agent("wake.json").exists(), "round {round}: a wake is left over: {}", fs::read_to_string(h.agent("wake.json")).unwrap());
    }
    let t = fs::read_to_string(h.agent("transcript.jsonl")).unwrap();
    let lost: Vec<u64> = (0..8).filter(|r| t.matches(&format!("MSG-{r}.")).count() != 1).collect();
    assert!(twice == 0 && lost.is_empty() && h.peak() == 1, "wake told twice {twice}, messages not once {lost:?}, turns at once {}", h.peak());
}

#[test]
fn x7_a_wake_set_during_a_failed_try_replaces_it() {
    let h = Home::new("x7");
    let d = h.dir.display();
    script(
        &h.dir.join("launcher"),
        &format!("case \"$1\" in __*) exec {nib} \"$@\";; esac\necho start >>{d}/starts\n[ $(wc -l <{d}/starts) = 1 ] && {{ sleep 3; exit 1; }}\nexec {nib} \"$@\"", nib = env!("CARGO_BIN_EXE_nib")),
    );
    h.wake_in("1s");
    h.wait("the slow start program", || h.count("starts") == 1);
    assert!(h.nib(&["wake", "-n", "a", "--in", "4s", "--reason", "the new one"]).output().unwrap().status.success());
    std::thread::sleep(Duration::from_secs(9));
    let t = fs::read_to_string(h.agent("transcript.jsonl")).unwrap();
    assert_eq!((t.matches("the new one").count(), h.told(), h.count("calls")), (1, 0, 1), "(new, old, turns)");
}

/// How this agent was started is nobody else's business: a message it sends to another agent is
/// not that agent's self-wake.
#[test]
fn a_woken_agent_does_not_pass_the_mark_of_its_wake_on() {
    let h = Home::new("env");
    let d = h.dir.display();
    let model = fs::read_to_string(h.dir.join("model")).unwrap();
    script(&h.dir.join("model.new"), &model.replacen("#!/bin/sh\n", &format!("echo \"[$NIB_WAKE_FIRE$NIB_WAKE_TOKEN]\" >>{d}/env\n"), 1));
    fs::rename(h.dir.join("model.new"), h.dir.join("model")).unwrap();
    h.wake_in("1s");
    h.wait("the turn", || h.count("env") == 1);
    assert_eq!(fs::read_to_string(h.dir.join("env")).unwrap(), "[]\n");
}

/// An update puts a new file in the place of the running one. The timer started before it still
/// wakes the agent: `mv` as in install.sh, and with no launcher that would find nib by its name.
#[test]
fn a_replaced_binary_does_not_lose_the_wake() {
    let h = Home::new("update");
    let nib = h.dir.join("bin/nib");
    fs::create_dir_all(h.dir.join("bin")).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_nib"), &nib).unwrap();
    let run = |args: &[&str]| {
        let own = h.nib(args);
        let mut c = Command::new(&nib);
        c.args(args).current_dir(h.dir.join("home")).env_clear();
        c.envs(own.get_envs().filter_map(|(k, v)| Some((k, v?)))).env("PATH", "/usr/bin:/bin").env_remove("NIB_WAKE_BIN");
        assert!(c.status().unwrap().success(), "{args:?}");
    };
    // The agent may know the launcher from its first turn; here there is none.
    for f in ["home/.nib/agents.jsonl", "home/.nib/agents/a/start.json"] {
        let p = h.dir.join(f);
        if let Ok(t) = fs::read_to_string(&p) {
            fs::write(&p, t.replace(&h.dir.join("launcher").display().to_string(), "")).unwrap();
        }
    }
    run(&["wake", "-n", "a", "--in", "2s", "--reason", "look again"]);
    fs::copy(env!("CARGO_BIN_EXE_nib"), h.dir.join("bin/new")).unwrap();
    fs::rename(h.dir.join("bin/new"), &nib).unwrap();
    h.wait("the turn", || h.count("calls") == 1);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!((h.count("calls"), h.told()), (1, 1));
    assert!(!h.agent("wake.json").exists());
}

/// Agent `a` whose model never writes a `next wake:` line; the next call returns the tool call in
/// the file `tool`, if there is one.
fn without_wake_line(tag: &str) -> Home {
    let h = Home::new(tag);
    let d = h.dir.display();
    h.set("reply", r#"{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"All done."}}],"usage":{}}"#);
    script(
        &h.dir.join("model"),
        &format!("cat >/dev/null\necho call >>{d}/calls\nif [ -e {d}/tool ]; then mv {d}/tool {d}/used; cat {d}/used; else cat {d}/reply; fi"),
    );
    h
}

#[test]
fn nib_sets_no_wake_of_its_own_unless_asked() {
    let h = without_wake_line("own-off");
    let o = h.nib(&["-n", "a", "a task"]).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(h.count("calls"), 1, "no reminder");
    assert!(!h.agent("wake.json").exists());
}

/// Switched on, nib wakes an agent that names no wake after 45 minutes and says so. It sets the
/// next one only when the agent worked after that wake; else it would go on for ever.
#[test]
fn nib_s_own_wake_is_shown_and_ends_when_there_is_no_work() {
    let h = without_wake_line("own-on");
    let on = |args: &[&str]| {
        let o = h.nib(args).env("NIB_REQUIRE_WAKE_DECISION", "1").output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stderr).into_owned()
    };
    let said = on(&["-n", "a", "a task"]);
    assert_eq!(h.count("calls"), 2, "one reminder");
    assert!(said.contains("nib wakes a at "), "{said}");
    let reason = || {
        let w: Value = serde_json::from_str(&fs::read_to_string(h.agent("wake.json")).ok()?).ok()?;
        w["reason"].as_str().map(String::from)
    };
    let own = reason().expect("a wake");
    // The same wake, due now. The agent works, then still names no wake.
    h.set("tool", r#"{"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"true\"}"}}]}}],"usage":{}}"#);
    on(&["wake", "-n", "a", "--in", "1s", "--reason", &own]);
    h.wait("the turn with work", || h.events("stop").len() == 3);
    assert_eq!((h.count("calls"), reason()), (5, Some(own.clone())), "work, reply, reminder; set again");
    // Due again, and now there is nothing to do.
    on(&["wake", "-n", "a", "--in", "1s", "--reason", &own]);
    h.wait("the idle turn", || h.events("stop").len() == 4);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!((h.count("calls"), reason()), (7, None), "not set again");
}
