#![cfg(target_os = "linux")]
//! Several senders write to one agent that is running, stopping, stopped or killed. Every message
//! must be answered exactly once, by one process at a time, and nothing may be left over.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The scripted model answers what came in after its last reply (keys are sorted in the request, so
/// the text of a message stands before its role). It notes how many calls run at the same time.
const MODEL: &str = r#"#!/bin/sh
cd "$(dirname "$0")"; touch "busy/$$"; ls busy | wc -l >> peak
new=$(sed 's/.*"role":"assistant"//' | grep -o 'M-[0-9]*-' | sort -u | tr '\n' ' ')
sleep "$(cat delay)"; rm -f "busy/$$"
printf '{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"ANSWER %s\\n\\nnext wake: none (reason: finished)"}}],"usage":{}}' "$new"
"#;

fn send(root: &Path, n: &mut usize) -> Child {
    *n += 1;
    let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
    c.args(["-n", "t", &format!("M-{n}-")]).current_dir(root);
    for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_WAKE_FIRE", "NIB_RESTARTED"] {
        c.env_remove(k);
    }
    c.env("HOME", root).env("NIB_ROOT", root).env("NIB_WAKE_BIN", "/bin/true");
    c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", root.join("model"));
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
}

fn registry_line(root: &Path) -> String {
    let text = std::fs::read_to_string(root.join(".nib/agents.jsonl")).unwrap_or_default();
    text.lines().find(|l| l.contains("\"name\":\"t\"")).unwrap_or("").to_string()
}

/// Wait for the senders, then until no process works in this test's folder any more.
fn settle(root: &Path, senders: Vec<Child>) {
    for mut c in senders {
        c.wait().unwrap();
    }
    let t = Instant::now();
    while registry_line(root).contains("\"status\":\"running\"") {
        assert!(t.elapsed() < Duration::from_secs(60), "still running: {}", registry_line(root));
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn every_message_is_answered_exactly_once() {
    let root = std::env::temp_dir().join(format!("nib-once-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".nib")).unwrap();
    std::fs::create_dir_all(root.join("busy")).unwrap();
    std::fs::write(root.join("model"), MODEL).unwrap();
    std::fs::set_permissions(root.join("model"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut n = 0;

    // Bursts at a stopped agent with a fast model: starts, last replies and stops overlap.
    std::fs::write(root.join("delay"), "0.02").unwrap();
    for round in 0..25u64 {
        let mut all = Vec::new();
        for i in 0..6u64 {
            all.push(send(&root, &mut n));
            std::thread::sleep(Duration::from_millis((round * 7 + i * 13) % 31));
        }
        settle(&root, all);
    }
    // The agent is killed in the middle of a model call; more messages follow.
    std::fs::write(root.join("delay"), "0.5").unwrap();
    for _ in 0..3 {
        let mut all = vec![send(&root, &mut n)];
        // On a busy machine the start itself can take longer than the 300 ms.
        let t = Instant::now();
        while !registry_line(&root).contains("\"status\":\"running\"") && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(300));
        let line = registry_line(&root);
        let pid = line.split("\"pid\":").nth(1).unwrap().split(',').next().unwrap().to_string();
        assert!(line.contains("\"status\":\"running\""), "{line}");
        assert!(Command::new("kill").args(["-9", "--", &pid]).status().unwrap().success());
        // A message sent while the process is still dying waits for the reaper or the next message.
        let dead = || {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            stat.is_empty() || stat.contains(") Z ")
        };
        while !dead() {
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..4 {
            all.push(send(&root, &mut n));
        }
        settle(&root, all);
        std::thread::sleep(Duration::from_millis(600)); // the killed run's model ends by itself
    }

    let transcript = std::fs::read_to_string(root.join(".nib/agents/t/transcript.jsonl")).unwrap();
    let mut wrong = Vec::new();
    for i in 1..=n {
        let token = format!("M-{i}-");
        let count = |role: &str| {
            transcript.lines().filter(|l| l.contains(role) && l.contains(&token)).count()
        };
        let (filed, answered) = (count("\"role\":\"user\""), count("\"role\":\"assistant\""));
        if (filed, answered) != (1, 1) {
            wrong.push((token, filed, answered));
        }
    }
    assert!(wrong.is_empty(), "{} of {n} messages (name, filed, answered): {wrong:?}", wrong.len());
    let left = std::fs::read_dir("/proc").unwrap().flatten().filter(|p| {
        std::fs::read_to_string(p.path().join("cmdline"))
            .is_ok_and(|c| c.contains(root.to_str().unwrap()))
    });
    assert_eq!(left.count(), 0, "processes left over");
    let _ = std::fs::remove_dir_all(&root);
}
