#![cfg(unix)]
//! A message to a stopped or crashed agent goes through the launcher it last ran under.
//! That hop must happen at most once.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::process::Command;
use std::time::Duration;

/// One test at a time: a script being written while another test forks is "Text file busy".
static SERIAL: Mutex<()> = Mutex::new(());

fn root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nib-launcher-it-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".nib")).unwrap();
    script(
        &d.join("model"),
        r#"cat >/dev/null; printf '%s' '{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"done\n\nnext wake: none (reason: finished)"}}],"usage":{}}'"#,
    );
    d
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn nib(root: &Path, bin: &Path, wake_bin: Option<&Path>, args: &[&str]) -> std::process::Output {
    let mut c = Command::new(bin);
    c.args(args).current_dir(root).env("HOME", root).env("NIB_ROOT", root);
    c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", root.join("model"));
    for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_RESTARTED", "NIB_WAKE_FIRE", "NIB_WAKE_BIN"] {
        c.env_remove(k);
    }
    if let Some(w) = wake_bin {
        c.env("NIB_WAKE_BIN", w);
    }
    c.output().unwrap()
}

/// Send a second message from a shell without NIB_WAKE_BIN; returns (delivered, restarts).
fn second_message(root: &Path, launcher: &Path) -> (bool, usize) {
    let bin = Path::new(env!("CARGO_BIN_EXE_nib"));
    let first = nib(root, launcher, Some(launcher), &["-n", "t", "first"]);
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let second = nib(root, bin, None, &["-n", "t", "SECOND"]);
    let dir = root.join(".nib/agents/t");
    let answered = || {
        let ev = std::fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
        ev.lines().filter(|l| l.contains("\"kind\":\"stop\"")).count() >= 2
    };
    for _ in 0..60 {
        if answered() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let ok = answered();
    let _ = std::fs::remove_file(launcher); // ends a runaway chain: a missing launcher is not used
    std::thread::sleep(Duration::from_millis(300));
    // Every hop says so, and shows what the next one said.
    let n = String::from_utf8_lossy(&second.stderr).matches("its turn goes on if this command ends").count();
    (ok, n)
}

#[test]
fn plain_binary_as_launcher_restarts_once() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("plain");
    let launcher = root.join("nib-bin");
    std::fs::copy(env!("CARGO_BIN_EXE_nib"), &launcher).unwrap();
    assert_eq!(second_message(&root, &launcher), (true, 1), "(delivered, restarts)");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wrapper_that_sets_another_wake_bin_restarts_once() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("wrapper");
    let launcher = root.join("wrapper");
    let bin = env!("CARGO_BIN_EXE_nib");
    // First run records `launcher`; from then on the wrapper names another program.
    script(&launcher, &format!("[ -f \"$HOME/again\" ] && export NIB_WAKE_BIN=/bin/true; touch \"$HOME/again\"\nexec {bin} \"$@\""));
    assert_eq!(second_message(&root, &launcher), (true, 1), "(delivered, restarts)");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn reply_and_options_survive_the_launcher() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("reply");
    let launcher = root.join("wrapper");
    let bin = Path::new(env!("CARGO_BIN_EXE_nib"));
    script(&launcher, &format!("export NIB_WAKE_BIN={}\nexec {} \"$@\"", launcher.display(), bin.display()));
    assert!(nib(&root, &launcher, None, &["-n", "t", "OLD TASK"]).status.success());
    // A cleanly stopped agent, asked from a shell that uses another launcher.
    let out = nib(&root, bin, None, &["-n", "t", "--fresh", "-m", "other-model", "question"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("done"), "the sender gets the reply: {text:?}");
    let dir = root.join(".nib/agents/t");
    let transcript = std::fs::read_to_string(dir.join("transcript.jsonl")).unwrap();
    assert!(!transcript.contains("OLD TASK"), "--fresh is passed on");
    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    assert!(events.contains("\"model\":\"other-model\""), "-m is passed on: {events}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn agent_finishes_its_turn_when_the_sender_is_killed() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("killed");
    let launcher = root.join("wrapper");
    let bin = Path::new(env!("CARGO_BIN_EXE_nib"));
    script(&launcher, &format!("export NIB_WAKE_BIN={}\nexec {} \"$@\"", launcher.display(), bin.display()));
    assert!(nib(&root, &launcher, None, &["-n", "t", "first"]).status.success());
    let model = std::fs::read_to_string(root.join("model")).unwrap();
    std::fs::write(root.join("model"), model.replace("cat >/dev/null;", "cat >/dev/null; sleep 2;")).unwrap();
    // Like `timeout 1 nib -n t ...`, which macOS does not have: end the sender's whole process group.
    let mut c = Command::new(bin);
    c.args(["-n", "t", "long work"]).current_dir(&root).process_group(0);
    c.env("HOME", &root).env("NIB_ROOT", &root).env("NIB_MODEL", "mock");
    c.env("NIB_MODEL_CMD", root.join("model")).env_remove("NIB_WAKE_BIN").env_remove("NIB_STATE_DIR");
    c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let mut sender = c.spawn().unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let group = rustix::process::Pid::from_raw(sender.id() as i32).unwrap();
    rustix::process::kill_process_group(group, rustix::process::Signal::Term).unwrap();
    assert!(!sender.wait().unwrap().success(), "the sender was killed");
    std::thread::sleep(Duration::from_secs(3));
    let ev = std::fs::read_to_string(root.join(".nib/agents/t/events.jsonl")).unwrap();
    assert_eq!(ev.lines().filter(|l| l.contains("\"kind\":\"stop\"")).count(), 2, "{ev}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_tool_that_starts_the_message_in_the_background_returns_at_once() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = root("tool");
    let launcher = root.join("wrapper");
    let bin = env!("CARGO_BIN_EXE_nib");
    script(&launcher, &format!("export NIB_WAKE_BIN={}\nexec {bin} \"$@\"", launcher.display()));
    assert!(nib(&root, &launcher, None, &["-n", "t", "first"]).status.success());
    let model = std::fs::read_to_string(root.join("model")).unwrap();
    std::fs::write(root.join("model"), model.replace("cat >/dev/null;", "cat >/dev/null; sleep 4;")).unwrap();
    // What an agent's bash tool does: the call ends when nobody holds its pipes any more.
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg(format!("{bin} -n t 'long work' &")).current_dir(&root);
    c.env("HOME", &root).env("NIB_ROOT", &root).env("NIB_MODEL", "mock").env("NIB_AGENT", "boss");
    c.env("NIB_MODEL_CMD", root.join("model")).env_remove("NIB_WAKE_BIN").env_remove("NIB_STATE_DIR");
    let t = std::time::Instant::now();
    c.output().unwrap();
    assert!(t.elapsed() < Duration::from_secs(3), "the tool waited {:?} for another agent's turn", t.elapsed());
    std::thread::sleep(Duration::from_secs(5));
    let ev = std::fs::read_to_string(root.join(".nib/agents/t/events.jsonl")).unwrap();
    assert_eq!(ev.lines().filter(|l| l.contains("\"kind\":\"stop\"")).count(), 2, "and the turn was done: {ev}");
    let _ = std::fs::remove_dir_all(&root);
}
