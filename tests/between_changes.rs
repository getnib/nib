#![cfg(unix)]
//! What happens where two changes of this version meet: a message that arrives during a reply that
//! already waits for a reminder, on the last allowed turn, or while the agent is still starting.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// One test at a time: a script being written while another test forks is "Text file busy".
static SERIAL: Mutex<()> = Mutex::new(());

struct Lab(PathBuf, #[allow(dead_code)] MutexGuard<'static, ()>);

impl Lab {
    /// A model that gives `replies` in turn, the last one again and again, each after `delay` seconds.
    fn new(tag: &str, delay: &str, replies: &[&str]) -> Self {
        let one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("nib-between-it-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".nib/agents/t")).unwrap();
        for (i, r) in replies.iter().enumerate() {
            let body = format!(r#"{{"choices":[{{"finish_reason":"stop","message":{{"role":"assistant","content":"{r}"}}}}],"usage":{{}}}}"#);
            std::fs::write(root.join(format!("r{}", i + 1)), body).unwrap();
        }
        let lab = Lab(root, one);
        lab.script("model", &format!(
            "cat >/dev/null; cd {}; echo x >> calls; n=$(($(wc -l < calls))); [ -f r$n ] || n={}; sleep {delay}; cat r$n",
            lab.0.display(), replies.len()
        ));
        lab
    }
    fn script(&self, name: &str, body: &str) {
        let p = self.0.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn send(&self, args: &[&str]) -> Child {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        c.args(["-n", "t"]).args(args).current_dir(&self.0);
        for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_WAKE_FIRE", "NIB_RESTARTED", "NIB_EXTERNAL_WAKE_SCHEDULER"] {
            c.env_remove(k);
        }
        c.env("HOME", &self.0).env("NIB_ROOT", &self.0).env("NIB_WAKE_BIN", "/bin/true");
        c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", self.0.join("model"));
        c.env("NIB_REQUIRE_WAKE_DECISION", "1"); // the stop reminder is opt-in
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
    }
    fn calls(&self) -> usize {
        std::fs::read_to_string(self.0.join("calls")).unwrap_or_default().lines().count()
    }
    fn until_call(&self, n: usize) {
        let t = Instant::now();
        while self.calls() < n {
            assert!(t.elapsed() < Duration::from_secs(20), "model call {n} did not come");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn file(&self, p: &str) -> String {
        std::fs::read_to_string(self.0.join(p)).unwrap_or_default()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn out(c: Child) -> String {
    let o = c.wait_with_output().unwrap();
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn at(text: &str, what: &str) -> usize {
    text.find(what).unwrap_or_else(|| panic!("{what:?} was not delivered: {text:?}"))
}

/// Stop reminder (a reply without `next wake`) and #160.
#[test]
fn a_message_during_the_reply_to_the_stop_reminder_does_not_cost_the_answer() {
    let lab = Lab::new("nudge", "0.6", &["ANSWER ONE", "next wake: none (reason: finished)", "ANSWER TWO\\n\\nnext wake: none (reason: finished)"]);
    let first = lab.send(&["question one"]);
    lab.until_call(2);
    out(lab.send(&["question two"]));
    let text = out(first);
    assert!(at(&text, "ANSWER ONE") < at(&text, "ANSWER TWO"));
}

/// #158 (answer given before the before_close reminder) and #160.
#[test]
fn a_message_during_the_reply_to_a_before_close_reminder_does_not_mix_two_answers() {
    let lab = Lab::new("close", "0.6", &["ANSWER ONE\\n\\nnext wake: none (reason: finished)", "Noted.\\n\\nnext wake: none (reason: finished)", "ANSWER TWO\\n\\nnext wake: none (reason: finished)"]);
    std::fs::write(lab.0.join(".nib/agents/t/advise.json"), r#"{"plan":"p","conditions":[{"id":"before_close","text":"before closing"}]}"#).unwrap();
    let first = lab.send(&["question one"]);
    lab.until_call(2);
    out(lab.send(&["question two"]));
    let text = out(first);
    assert!(at(&text, "ANSWER ONE") < at(&text, "Noted."), "the first answer belongs to the first reply: {text:?}");
    let events = lab.file(".nib/agents/t/events.jsonl");
    let stop = events.lines().rfind(|l| l.contains(r#""kind":"stop""#)).unwrap();
    assert!(!stop.contains("ANSWER ONE"), "the answer to question two carries the old one: {stop}");
}

/// #160 on the last allowed turn; a `no_tools` agent has only one.
#[test]
fn a_message_during_the_last_allowed_turn_is_answered() {
    let lab = Lab::new("lastturn", "0.8", &["ANSWER ONE\\n\\nnext wake: none (reason: finished)", "ANSWER TWO\\n\\nnext wake: none (reason: finished)"]);
    let first = lab.send(&["max_turns=1", "question one"]);
    lab.until_call(1);
    out(lab.send(&["max_turns=1", "question two"]));
    out(first);
    std::thread::sleep(Duration::from_millis(500));
    let armed = lab.0.join(".nib/agents/t/wake.json").exists();
    assert!(lab.calls() == 2 || armed, "question two is in the transcript, nobody answers it and no wake is set");
}

/// #163: the process holds `run.lock`, but registers only after its MCP servers have started.
#[test]
fn a_slow_start_does_not_let_a_second_process_in() {
    let lab = Lab::new("slow", "14", &["ANSWER\\n\\nnext wake: none (reason: finished)"]);
    lab.script("mcp", "sleep 11");
    let cfg = format!(r#"{{"mcpServers":{{"slow":{{"command":"{}"}}}}}}"#, lab.0.join("mcp").display());
    std::fs::write(lab.0.join(".mcp.json"), cfg).unwrap();
    let began = Instant::now();
    let first = lab.send(&["question one"]);
    std::thread::sleep(Duration::from_millis(500));
    let second = lab.send(&["question two"]);
    out(first);
    out(second);
    let events = lab.file(".nib/agents/t/events.jsonl");
    // One process at a time: after a start comes its stop, before the next start.
    let order: Vec<&str> = events.lines().filter_map(|l| {
        ["start", "stop"].into_iter().find(|k| l.contains(&format!(r#""kind":"{k}""#)))
    }).collect();
    assert!(order.windows(2).all(|w| w[0] != w[1]), "two processes at once: {order:?}");
    assert!(began.elapsed() > Duration::from_secs(25), "the slow server was not used");
}

/// A process that is killed frees `run.lock` at once, also while its children live on.
#[test]
fn the_lock_of_a_killed_process_is_free_at_once() {
    let lab = Lab::new("killed", "0.1", &["ANSWER\\n\\nnext wake: none (reason: finished)"]);
    lab.script("model", &format!("cat >/dev/null; cd {}; echo x >> calls; [ $(wc -l < calls) = 1 ] && sleep 6; cat r1", lab.0.display()));
    let mut first = lab.send(&["question one"]);
    lab.until_call(1);
    // The agent's own nib; ending the sender does not end the turn.
    let meter = std::fs::read_to_string(lab.0.join(".nib/agents/t/meta.json")).unwrap();
    let pid = serde_json::from_str::<serde_json::Value>(&meter).unwrap()["pid"].as_u64().unwrap();
    let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
    rustix::process::kill_process(pid, rustix::process::Signal::Kill).unwrap();
    first.wait().unwrap();
    let t = Instant::now();
    let text = out(lab.send(&["question two"]));
    assert!(text.contains("ANSWER"), "{text:?}");
    assert!(t.elapsed() < Duration::from_secs(4), "waited {:?} for a dead process", t.elapsed());
}
