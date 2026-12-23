#![cfg(unix)]
//! The end of a sender (`timeout`, Ctrl-C, a tool's time limit, a closed terminal) does not end the
//! turn of a named agent. `nib -p` stays part of its caller.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_nib");
const DONE: &str = r#"{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"THE ANSWER\n\nnext wake: none (reason: finished)"}}],"usage":{}}"#;

/// One test at a time: a script being written while another test forks is "Text file busy".
static SERIAL: Mutex<()> = Mutex::new(());

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A folder whose model answers after `secs` seconds.
fn root(tag: &str, secs: u32) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nib-sender-it-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".nib")).unwrap();
    script(&d.join("model"), &format!("cat >/dev/null; echo x >> \"$0.calls\"; sleep {secs}; printf '%s' '{DONE}'"));
    d
}

fn cmd(root: &Path, program: &str) -> Command {
    let mut c = Command::new(program);
    c.current_dir(root).env("HOME", root).env("NIB_ROOT", root);
    c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", root.join("model"));
    for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_RESTARTED", "NIB_WAKE_FIRE", "NIB_WAKE_BIN", "NIB_QUIET"] {
        c.env_remove(k);
    }
    c.stdin(Stdio::null());
    c
}

fn count(root: &Path, name: &str, kind: &str) -> usize {
    let ev = std::fs::read_to_string(root.join(format!(".nib/agents/{name}/events.jsonl"))).unwrap_or_default();
    ev.lines().filter(|l| l.contains(&format!("\"kind\":\"{kind}\""))).count()
}

fn until(secs: u64, f: impl Fn() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    f()
}

/// Start a sender in a process group of its own and end the whole group while the model works.
fn sender_ended(root: &Path, args: &[&str], signal: rustix::process::Signal) {
    let mut c = cmd(root, BIN);
    let mut sender = c.args(args).process_group(0).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    assert!(until(20, || root.join("model.calls").exists()), "the model was asked");
    let group = rustix::process::Pid::from_raw(sender.id() as i32).unwrap();
    rustix::process::kill_process_group(group, signal).unwrap();
    assert!(!sender.wait().unwrap().success(), "the sender was ended");
}

#[test]
fn sender_ends_the_turn() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    use rustix::process::Signal;
    for (tag, signal) in [("term", Signal::Term), ("int", Signal::Int), ("hup", Signal::Hup), ("kill", Signal::Kill)] {
        let root = root(tag, 2);
        sender_ended(&root, &["-n", "b", "long work"], signal);
        until(8, || count(&root, "b", "stop") > 0);
        assert_eq!((count(&root, "b", "start"), count(&root, "b", "stop")), (1, 1), "(started, finished) after {tag}");
        let calls = std::fs::read_to_string(root.join("model.calls")).unwrap();
        assert_eq!(calls.lines().count(), 1, "the model was asked once");
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// `woken`: agent a itself was started by its timer.
fn time_limit(tag: &str, woken: bool) {
    let root = root(tag, 6);
    let call = format!(
        r#"{{"choices":[{{"finish_reason":"tool_calls","message":{{"role":"assistant","content":"","tool_calls":[{{"id":"c1","type":"function","function":{{"name":"bash","arguments":"{{\"command\":\"NIB_MODEL_CMD=$NIB_ROOT/model {BIN} -n b work\",\"timeout_s\":3}}"}}}}]}}}}],"usage":{{}}}}"#
    );
    std::fs::write(root.join("call.json"), call).unwrap();
    script(&root.join("boss"), &format!("if grep -q '\"role\":\"tool\"'; then printf '%s' '{DONE}'; else cat \"$NIB_ROOT/call.json\"; fi"));
    let mut a = cmd(&root, BIN);
    a.args(["-n", "a", "go"]).env("NIB_MODEL_CMD", root.join("boss"));
    if woken {
        a.env("NIB_WAKE_FIRE", "1");
    }
    let out = a.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    until(12, || count(&root, "b", "stop") > 0);
    assert_eq!((count(&root, "b", "start"), count(&root, "b", "stop")), (1, 1), "(started, finished)");
    let seen = std::fs::read_to_string(root.join(".nib/agents/a/transcript.jsonl")).unwrap();
    assert!(seen.contains("killed after 3s") && seen.contains("goes on"), "agent a is told: {seen}");
    let registry = std::fs::read_to_string(root.join(".nib/agents.jsonl")).unwrap();
    let b = registry.lines().find(|l| l.contains("\"name\":\"b\"")).unwrap();
    assert!(b.contains("\"parent\":\"a\""), "b still knows who made it: {b}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_tools_time_limit_does_not_end_the_other_agent() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    time_limit("tool", false);
}

#[test]
fn nor_when_the_sending_agent_was_woken_by_its_timer() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    time_limit("woken", true);
}

#[test]
fn the_sender_still_gets_everything() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("reply", 0);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/AGENTS.md"), "RULE-OF-SUB\n").unwrap();
    // The first call uses a tool: its line on stderr is the progress a person sees.
    let call = r#"{"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"sleep 2; echo progress\"}"}}]}}],"usage":{}}"#;
    script(&root.join("model"), &format!("cat > \"$NIB_ROOT/req\"; if grep -q '\"role\":\"tool\"' \"$NIB_ROOT/req\"; then printf '%s' '{DONE}'; else printf '%s' '{call}'; fi"));
    let mut c = cmd(&root, BIN);
    c.args(["-n", "b", "-"]).current_dir(root.join("sub")).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut sender = c.spawn().unwrap();
    use std::io::{BufRead, Read, Write};
    sender.stdin.take().unwrap().write_all(b"KEY=value, from stdin").unwrap();
    let mut err = std::io::BufReader::new(sender.stderr.take().unwrap()).lines();
    let first = err.next().unwrap().unwrap();
    assert!(first.contains("goes on"), "first line: {first}");
    let progress = err.next().unwrap().unwrap();
    assert!(progress.contains("echo progress") && sender.try_wait().unwrap().is_none(), "progress comes during the turn: {progress}");
    let rest: Vec<String> = err.map(|l| l.unwrap()).collect();
    assert!(rest.iter().any(|l| l.contains("done")), "{rest:?}");
    let mut out = String::new();
    sender.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    assert!(sender.wait().unwrap().success());
    assert_eq!(out.matches("THE ANSWER").count(), 1, "{out}");
    let sent = std::fs::read_to_string(root.join("req")).unwrap();
    assert!(sent.contains("RULE-OF-SUB"), "the rules of the folder it was started in: {sent}");
    let text = std::fs::read_to_string(root.join(".nib/agents/b/transcript.jsonl")).unwrap();
    assert!(text.contains("KEY=value, from stdin"), "{text}");
    let registry = std::fs::read_to_string(root.join(".nib/agents.jsonl")).unwrap();
    assert!(registry.contains("\"launcher\":null"), "no launcher is made up: {registry}");
    let left: Vec<_> = std::fs::read_dir(root.join(".nib/agents/b/out")).unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| n.starts_with("restart-")).collect();
    assert!(left.is_empty(), "nothing is left over: {left:?}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_agent_that_cannot_start_says_why() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("error", 0);
    let mut c = cmd(&root, BIN);
    c.env_remove("NIB_MODEL").env_remove("NIB_MODEL_CMD");
    let out = c.args(["-n", "b", "hello"]).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no model"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_message_in_the_background_of_a_tool_returns_at_once() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("background", 4);
    let t = Instant::now();
    cmd(&root, "/bin/sh").arg("-c").arg(format!("{BIN} -n b 'long work' &")).env("NIB_AGENT", "a").output().unwrap();
    assert!(t.elapsed() < Duration::from_secs(3), "the tool waited {:?}", t.elapsed());
    assert!(until(10, || count(&root, "b", "stop") == 1), "and the turn was done");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn print_mode_still_ends_with_its_caller() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("print", 2);
    sender_ended(&root, &["-p", "-n", "b", "one task"], rustix::process::Signal::Term);
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!((count(&root, "b", "start"), count(&root, "b", "stop")), (1, 0), "(started, finished)");
    let _ = std::fs::remove_dir_all(&root);
}

/// The files `run_turn_apart` left in the agent's folder.
fn left(root: &Path) -> Vec<String> {
    let files = std::fs::read_dir(root.join(".nib/agents/b/out")).unwrap();
    files.map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| n.starts_with("restart-")).collect()
}

#[test]
fn ended_senders_do_not_fill_the_folder() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("files", 1);
    for i in 1..4 {
        let _ = std::fs::remove_file(root.join("model.calls"));
        sender_ended(&root, &["-n", "b", "work"], rustix::process::Signal::Kill);
        assert!(until(10, || count(&root, "b", "stop") == i), "turn {i} ends");
        std::thread::sleep(Duration::from_millis(300));
        assert!(!left(&root).iter().any(|n| n.ends_with(".txt")), "the message was taken: {:?}", left(&root));
    }
    assert!(cmd(&root, BIN).args(["-n", "b", "last"]).output().unwrap().status.success());
    assert!(left(&root).is_empty(), "{:?}", left(&root));
    let _ = std::fs::remove_dir_all(&root);
}

/// `nib -n b SECOND` where no file can grow over 20 KB (`ulimit -f`), as on a nearly full disk.
#[cfg(target_os = "linux")]
fn without_room(root: &Path, launcher: Option<&Path>) -> std::process::Output {
    let mut first = cmd(root, BIN);
    if let Some(l) = launcher {
        first.env("NIB_WAKE_BIN", l);
    }
    assert!(first.args(["-n", "b", "first"]).output().unwrap().status.success());
    cmd(root, "sh").args(["-c", "trap '' XFSZ; ulimit -f 40; exec \"$0\" -n b SECOND", BIN]).output().unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_disk_does_not_lose_the_message() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("full", 0);
    let out = without_room(&root, None);
    let (text, err) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && text.contains("THE ANSWER"), "{text} {err}");
    assert!(!err.contains("goes on"), "the turn ran in this process, so it does not: {err}");
    assert!(std::fs::read_to_string(root.join(".nib/agents/b/transcript.jsonl")).unwrap().contains("SECOND"));
    assert!(left(&root).is_empty(), "{:?}", left(&root));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
#[test]
fn a_full_disk_never_starts_an_agent_without_its_launcher() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("full-launcher", 0);
    let launcher = root.join("launcher");
    script(&launcher, &format!("exec {BIN} \"$@\""));
    let out = without_room(&root, Some(&launcher));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && err.contains("was not delivered"), "{err}");
    assert_eq!(count(&root, "b", "start"), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
#[test]
fn a_line_that_cannot_be_written_does_not_end_the_turn() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("devfull", 0);
    let full = || std::fs::OpenOptions::new().write(true).open("/dev/full").unwrap();
    // As the turn's own process, and as its sender.
    for (n, restarted) in [(1, "b"), (2, "")] {
        let mut c = cmd(&root, BIN);
        c.args(["-n", "b", "work"]).env("NIB_RESTARTED", restarted).stdout(full()).stderr(full());
        let status = c.status().unwrap();
        assert!(status.success(), "{status}");
        assert_eq!(count(&root, "b", "stop"), n);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_message_that_was_not_taken_is_kept_and_the_sender_hears_where() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("refused", 0);
    let launcher = root.join("launcher");
    script(&launcher, &format!("[ -e \"$NIB_ROOT/broken\" ] && exit 3; exec {BIN} \"$@\""));
    assert!(cmd(&root, BIN).args(["-n", "b", "first"]).env("NIB_WAKE_BIN", &launcher).output().unwrap().status.success());
    std::fs::write(root.join("broken"), "").unwrap();
    let out = cmd(&root, BIN).args(["-n", "b", "SECOND"]).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{err}");
    let file = err.lines().find_map(|l| l.split_once("kept in ")).expect("says where").1.to_string();
    assert_eq!(std::fs::read_to_string(file).unwrap(), "SECOND");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
#[test]
fn the_turn_keeps_the_name_nib_was_called_by() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("name", 2);
    let mut sender = cmd(&root, BIN).arg0("/somewhere/nib.harness").args(["-n", "b", "work"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    assert!(until(20, || root.join("model.calls").exists()), "the model was asked");
    let meta = std::fs::read_to_string(root.join(".nib/agents/b/meta.json")).unwrap();
    let pid = serde_json::from_str::<serde_json::Value>(&meta).unwrap()["pid"].as_u64().unwrap();
    assert_ne!(pid, u64::from(sender.id()), "a process of its own");
    let called = std::fs::read_to_string(format!("/proc/{pid}/cmdline")).unwrap().replace('\0', " ");
    assert!(called.starts_with("/somewhere/nib.harness -n b "), "{called}");
    assert!(sender.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&root);
}
