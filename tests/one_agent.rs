#![cfg(target_os = "linux")]
//! One agent = one folder, one model, one turn at a time (2026-12-22 incidents).
//! A message is only delivered: the folder it is sent from and the environment of the sender
//! never decide where an agent lives, which model it runs on, or that a second one starts.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// One test at a time: a script being written while another test forks is "Text file busy".
static SERIAL: Mutex<()> = Mutex::new(());

struct Box_ {
    dir: PathBuf,
    _one: MutexGuard<'static, ()>,
}

impl Drop for Box_ {
    fn drop(&mut self) {
        for pid in self.lines("pids") {
            let _ = Command::new("kill").args(["-9", "--", &format!("-{pid}")]).stderr(Stdio::null()).status();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Box_ {
    /// A home folder that already has nib state, and two scripted models, `good` and `cheap`.
    fn new(tag: &str) -> Self {
        let one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("nib-one-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home/.nib")).unwrap();
        let b = Box_ { dir, _one: one };
        for m in ["good", "cheap"] {
            b.model(m, "");
        }
        b
    }
    /// A model program: notes its name, its pid (= its process group) and whether an earlier one
    /// is still alive, then runs `extra` in a child process and answers.
    fn model(&self, name: &str, extra: &str) {
        let d = self.dir.display();
        let p = self.dir.join(name);
        let body = format!(
            "#!/bin/sh\ncat >/dev/null\necho $$ >>{d}/pids; echo {name} >>{d}/calls\n\
             for p in $(cat {d}/pids); do [ $p != $$ ] && [ -r /proc/$p/stat ] && ! grep -q ') Z' /proc/$p/stat && echo $p >>{d}/overlap; done\n{extra}\n\
             printf '%s' '{{\"choices\":[{{\"finish_reason\":\"stop\",\"message\":{{\"role\":\"assistant\",\"content\":\"done\\n\\nnext wake: none (reason: finished)\"}}}}],\"usage\":{{}}}}'\n"
        );
        fs::write(&p, body).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }
    fn agent(&self, name: &str) -> PathBuf {
        self.home().join(".nib/agents").join(name)
    }
    fn lines(&self, file: &str) -> Vec<String> {
        fs::read_to_string(self.dir.join(file)).unwrap_or_default().lines().map(String::from).collect()
    }
    /// A git worktree outside the home folder. Like this repository it has a checked-in `.nib/bin`.
    fn worktree(&self) -> PathBuf {
        let wt = self.dir.join("wt");
        fs::create_dir_all(wt.join(".nib/bin")).unwrap();
        wt
    }
    /// The person agrees to the projects of these tests; tests/trust.rs is about the question.
    fn agree(&self) {
        for project in fs::read_dir(&self.dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.join(".nib").is_dir()) {
            let _ = Command::new(env!("CARGO_BIN_EXE_nib")).args(["trust", "--yes"]).arg(project).env("HOME", self.home()).output();
        }
    }
    /// `nib ARGS` from `cwd`, with the sender's own `NIB_MODEL` / `NIB_MODEL_CMD` when `model` is set.
    fn nib(&self, cwd: &Path, model: Option<&str>, args: &[&str]) -> Command {
        self.agree();
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        for (k, _) in std::env::vars() {
            if k.starts_with("NIB_") || k.ends_with("_API_KEY") || k == "AGENTS_ROOT" || k == "SAILBOX_ID" {
                c.env_remove(k);
            }
        }
        c.args(args).current_dir(cwd).env("HOME", self.home()).stdin(Stdio::null());
        c.env("NIB_OWNERS_FILE", "/nonexistent").env("NIB_AGENT_HOMES_FILE", "/nonexistent");
        if let Some(m) = model {
            c.env("NIB_MODEL", m).env("NIB_MODEL_CMD", self.dir.join(m));
        }
        c
    }
    fn run(&self, cwd: &Path, model: Option<&str>, args: &[&str]) -> String {
        let o = self.nib(cwd, model, args).output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert!(o.status.success(), "nib {args:?}: {text}");
        text
    }
    fn start(&self, args: &[&str]) -> Child {
        self.nib(&self.home(), Some("good"), args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    }
    /// End the agent's own nib, not the sender: ending that one does not end the turn.
    fn end_nib(&self, name: &str, signal: &str) {
        let meter: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(self.agent(name).join("meta.json")).unwrap()).unwrap();
        let pid = meter["pid"].as_u64().filter(|p| *p > 1).unwrap();
        assert!(Command::new("kill").args([signal, "--", &pid.to_string()]).status().unwrap().success());
    }
    fn transcript(&self, name: &str) -> String {
        fs::read_to_string(self.agent(name).join("transcript.jsonl")).unwrap_or_default()
    }
    fn wait(&self, what: &str, ok: impl Fn() -> bool) {
        let t = Instant::now();
        while !ok() {
            assert!(t.elapsed() < Duration::from_secs(20), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Is any process of this group still there? One that ended but was not collected does not count.
fn alive(group: &str) -> bool {
    fs::read_dir("/proc").unwrap().flatten().any(|e| {
        let stat = fs::read_to_string(e.path().join("stat")).unwrap_or_default();
        let f: Vec<&str> = stat.rsplit(')').next().unwrap_or("").split_whitespace().collect();
        f.len() > 2 && f[0] != "Z" && f[2] == group
    })
}

// a) `nib -n NAME` from a git worktree made a hidden second agent there.

#[test]
fn a_message_from_a_worktree_reaches_the_agent_in_the_home_folder() {
    let b = Box_::new("a1");
    b.run(&b.home(), Some("good"), &["-n", "lead", "first"]);
    let wt = b.worktree();
    b.run(&wt, Some("good"), &["-n", "lead", "SECOND"]);
    assert!(!wt.join(".nib/agents/lead").exists(), "a second lead was made in the worktree");
    assert!(b.transcript("lead").contains("SECOND"));
}

#[test]
fn a_hidden_copy_left_by_an_older_version_is_not_used() {
    let b = Box_::new("a2");
    let wt = b.worktree();
    fs::remove_dir_all(b.home().join(".nib")).unwrap();
    b.run(&wt, Some("good"), &["-n", "lead", "hidden copy"]);
    fs::remove_file(wt.join(".nib/agents/lead/start.json")).unwrap(); // older versions write none
    fs::create_dir_all(b.home().join(".nib")).unwrap();
    b.run(&b.home(), Some("good"), &["-n", "lead", "first"]);
    b.run(&wt, Some("good"), &["-n", "lead", "SECOND"]);
    let hidden = fs::read_to_string(wt.join(".nib/agents/lead/transcript.jsonl")).unwrap_or_default();
    assert!(!hidden.contains("SECOND"), "the hidden copy got the message");
    assert!(b.transcript("lead").contains("SECOND"));
}

#[test]
fn a_new_agent_started_from_a_worktree_lives_in_the_home_folder() {
    let b = Box_::new("a3");
    b.run(&b.home(), Some("good"), &["-n", "lead", "first"]);
    let wt = b.worktree();
    b.run(&wt, Some("good"), &["-n", "helper", "first"]);
    b.run(&b.home(), Some("good"), &["-n", "helper", "SECOND"]);
    assert!(!wt.join(".nib/agents/helper").exists(), "helper has a second folder in the worktree");
    let t = b.transcript("helper");
    assert!(t.contains("first") && t.contains("SECOND"), "{t}");
}

// c) A plain message ran an agent on the sender's model.

#[test]
fn c_the_senders_model_never_replaces_the_agents_model() {
    let b = Box_::new("c1");
    b.run(&b.home(), Some("good"), &["-n", "opus", "first"]);
    b.run(&b.home(), Some("cheap"), &["-n", "opus", "from another shell"]);
    b.run(&b.home(), None, &["-n", "opus", "from a shell without a model"]);
    assert_eq!(b.lines("calls"), ["good", "good", "good"]);
}

#[test]
fn c_an_agent_with_its_own_root_keeps_that_roots_model() {
    // Model and model_cmd are in the config of its own project root.
    let b = Box_::new("c2");
    let root = b.dir.join("advisor-root");
    fs::create_dir_all(root.join(".nib")).unwrap();
    let good = b.dir.join("good");
    fs::write(root.join(".nib/config.json"), format!(r#"{{"model":"good","model_cmd":["{}"]}}"#, good.display())).unwrap();
    let state = b.home().join(".nib");
    let o = b.nib(&root, None, &["-n", "advisor", "first"]).env("NIB_ROOT", &root).env("NIB_STATE_DIR", &state).output().unwrap();
    assert!(o.status.success());
    b.run(&b.home(), Some("cheap"), &["-n", "advisor", "SECOND"]);
    assert_eq!(b.lines("calls"), ["good", "good"]);
    assert!(b.transcript("advisor").contains("SECOND"));
}

#[test]
fn c_dash_m_still_changes_the_model_and_it_stays_changed() {
    let b = Box_::new("c3");
    b.run(&b.home(), Some("good"), &["-n", "x", "first"]);
    b.run(&b.home(), Some("good"), &["-m", "other", "-n", "x", "change it"]);
    b.run(&b.home(), Some("good"), &["-n", "x", "third"]);
    let meta = fs::read_to_string(b.agent("x").join("meta.json")).unwrap();
    assert!(meta.contains(r#""model":"other""#), "{meta}");
}

/// An agent with its own project root with the model in its config, started
/// through its own launcher script.
fn advisor(b: &Box_) -> (PathBuf, PathBuf) {
    let root = b.dir.join("advisor-root");
    fs::create_dir_all(root.join(".nib")).unwrap();
    let good = b.dir.join("good");
    fs::write(root.join(".nib/config.json"), format!(r#"{{"model":"good","model_cmd":["{}"]}}"#, good.display())).unwrap();
    let launcher = b.dir.join("launcher");
    let text = format!(
        "#!/bin/sh\nunset NIB_MODEL NIB_MODEL_CMD\nexport NIB_ROOT={} NIB_STATE_DIR={} NIB_WAKE_BIN={}\nexec {} \"$@\"\n",
        root.display(), b.home().join(".nib").display(), launcher.display(), env!("CARGO_BIN_EXE_nib")
    );
    fs::write(&launcher, text).unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
    b.launch(&launcher, &["first"]);
    assert_eq!(b.lines("calls"), ["good"]);
    (root, launcher)
}

impl Box_ {
    fn launch(&self, launcher: &Path, args: &[&str]) {
        self.agree();
        let mut c = Command::new(launcher);
        c.args(["-n", "advisor"]).args(args).env("HOME", self.home()).stdin(Stdio::null());
        for k in ["NIB_AGENT", "NIB_RESTARTED", "NIB_WAKE_FIRE", "NIB_EXTERNAL_WAKE_SCHEDULER", "SAILBOX_ID"] {
            c.env_remove(k);
        }
        let o = c.env("NIB_OWNERS_FILE", "/nonexistent").env("NIB_AGENT_HOMES_FILE", "/nonexistent").output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    /// Change the registry line of the only agent.
    fn row(&self, edit: impl Fn(&mut serde_json::Value)) {
        let reg = self.home().join(".nib/agents.jsonl");
        let mut v: serde_json::Value = serde_json::from_str(fs::read_to_string(&reg).unwrap().trim()).unwrap();
        edit(&mut v);
        fs::write(&reg, format!("{v}\n")).unwrap();
    }
    /// As nib 0.3.15 leaves an agent: no start.json, no project or launcher in the registry.
    fn as_left_by_0_3_15(&self) {
        self.older("advisor");
    }
    fn older(&self, name: &str) {
        let _ = fs::remove_file(self.agent(name).join("start.json"));
        self.row(|v| {
            for k in ["root", "launcher", "state_dir"] {
                v.as_object_mut().unwrap().remove(k);
            }
        });
    }
}

#[test]
fn c_an_agent_of_an_older_version_never_runs_on_the_senders_model() {
    let b = Box_::new("c4");
    let (root, launcher) = advisor(&b);
    b.as_left_by_0_3_15();
    // Nothing on disk says how to start it: the message is kept, no model is called.
    let o = b.nib(&b.home(), Some("cheap"), &["-n", "advisor", "SECOND"]).output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!o.status.success() && err.contains("its own launcher"), "{err}");
    assert!(!err.contains("HTTP"), "called some server: {err}");
    assert!(b.transcript("advisor").contains("SECOND"));
    assert_eq!(b.lines("calls"), ["good"], "ran on the sender's model");
    // Its own launcher starts it, and from then on every message does.
    b.launch(&launcher, &["THIRD"]);
    b.run(&b.home(), Some("cheap"), &["-n", "advisor", "FOURTH"]);
    b.wait("the answer to FOURTH", || b.lines("calls").len() == 3);
    assert_eq!(b.lines("calls"), ["good", "good", "good"]);
    let start = fs::read_to_string(b.agent("advisor").join("start.json")).unwrap();
    assert!(start.contains(&*root.to_string_lossy()), "{start}");
}

#[test]
fn c_an_older_agent_that_last_ran_on_the_wrong_model_is_put_right_with_dash_m() {
    let b = Box_::new("c5");
    let (_, launcher) = advisor(&b);
    b.as_left_by_0_3_15();
    let meta = b.agent("advisor").join("meta.json");
    let text = fs::read_to_string(&meta).unwrap().replace(r#""model":"good""#, r#""model":"cheap""#);
    fs::write(&meta, text).unwrap();
    b.launch(&launcher, &["-m", "good", "SECOND"]);
    b.run(&b.home(), Some("cheap"), &["-n", "advisor", "THIRD"]);
    b.wait("the answer to THIRD", || b.lines("calls").len() == 3);
    assert_eq!(b.lines("calls"), ["good", "good", "good"]);
}

#[test]
fn e_a_wake_is_not_lost_when_the_launcher_is_gone() {
    let b = Box_::new("e4");
    let (_, launcher) = advisor(&b);
    fs::remove_file(launcher).unwrap();
    b.run(&b.home(), Some("cheap"), &["wake", "-n", "advisor", "--in", "1s", "--reason", "x"]);
    b.wait("the wake", || b.lines("calls").len() == 2);
    assert_eq!(b.lines("calls"), ["good", "good"]);
}

/// Seen live: the reaper armed dead agents with the project root of whoever ran it.
fn rearmed(tag: &str, prepare: impl Fn(&Box_)) {
    let b = Box_::new(tag);
    let (root, launcher) = advisor(&b);
    b.row(|v| {
        v["status"] = "running".into();
        v["pid"] = 99_999_999.into();
    });
    prepare(&b);
    b.run(&b.home(), Some("cheap"), &["__reap"]);
    let wake = fs::read_to_string(b.agent("advisor").join("wake.json")).unwrap();
    let wake: serde_json::Value = serde_json::from_str(&wake).unwrap();
    let pid = wake["timer_pid"].as_u64().unwrap();
    let proc_file = |f: &str| fs::read_to_string(format!("/proc/{pid}/{f}")).unwrap_or_default().replace('\0', "\n");
    let want = format!("--root\n{}\n", root.display());
    b.wait("the timer", || proc_file("cmdline").contains("__wake-wait"));
    let (args, vars) = (proc_file("cmdline"), proc_file("environ"));
    let _ = Command::new("kill").arg(pid.to_string()).status();
    assert!(args.contains(&want), "timer of another project: {args}");
    assert!(vars.contains(&format!("NIB_WAKE_BIN={}\n", launcher.display())), "timer without the agent's launcher");
}

#[test]
fn e_a_rearmed_agent_keeps_its_own_root_and_launcher() {
    rearmed("e1", |_| {});
}

#[test]
fn e_a_rearmed_agent_known_only_from_the_registry_keeps_them_too() {
    rearmed("e2", |b| {
        let _ = fs::remove_file(b.agent("advisor").join("start.json"));
    });
}

#[test]
fn e_a_wake_set_from_another_shell_fires_on_the_agents_own_model() {
    let b = Box_::new("e3");
    advisor(&b);
    b.run(&b.home(), Some("cheap"), &["wake", "-n", "advisor", "--in", "1s", "--reason", "x"]);
    b.wait("the wake", || b.lines("calls").len() == 2);
    assert_eq!(b.lines("calls"), ["good", "good"]);
}

// d) A sender under `timeout` killed nib, the model program lived on, and the next message started
//    a second turn beside it.

fn killed_sender(tag: &str, signal: &str) {
    let b = Box_::new(tag);
    b.model("good", "sleep 60");
    let mut first = b.start(&["-n", "w", "first"]);
    b.wait("the first model call", || b.lines("pids").len() == 1);
    b.end_nib("w", signal);
    first.wait().unwrap();
    b.model("good", "");
    b.run(&b.home(), Some("good"), &["-n", "w", "SECOND"]);
    assert_eq!(b.lines("overlap"), [""; 0], "two model programs of one agent ran at once");
    assert!(!alive(&b.lines("pids")[0]), "the left-over model program still runs");
    let t = b.transcript("w");
    assert!(t.contains("first") && t.contains("SECOND"), "{t}");
}

#[test]
fn d_no_second_turn_beside_the_model_of_a_terminated_nib() {
    killed_sender("d1", "-TERM");
}

#[test]
fn d_no_second_turn_beside_the_model_of_a_killed_nib() {
    killed_sender("d2", "-KILL");
}

#[test]
fn d_messages_sent_at_the_same_moment_start_one_turn() {
    let b = Box_::new("d3");
    b.model("good", "sleep 1");
    let mut all: Vec<Child> = (0..4).map(|i| b.start(&["-n", "w", &format!("message-{i}")])).collect();
    for c in &mut all {
        assert!(c.wait().unwrap().success());
    }
    assert_eq!(b.lines("overlap"), [""; 0], "several turns of one agent ran at once");
    let t = b.transcript("w");
    for i in 0..4 {
        assert_eq!(t.matches(&format!("message-{i}")).count(), 1, "message-{i} in {t}");
    }
}

// Found by the review of this change, and what followed from it.

impl Box_ {
    /// A command from inside the advisor (its reaper, its tool calls): its project, its launcher.
    fn inside_advisor(&self, args: &[&str]) -> (bool, String) {
        let mut c = self.nib(&self.dir.join("advisor-root"), None, args);
        c.env("NIB_ROOT", self.dir.join("advisor-root")).env("NIB_STATE_DIR", self.home().join(".nib"));
        c.env("NIB_WAKE_BIN", self.dir.join("launcher"));
        let o = c.output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }
    fn try_run(&self, model: Option<&str>, args: &[&str]) -> (bool, String) {
        let o = self.nib(&self.home(), model, args).output().unwrap();
        (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
    }
    fn config(&self, dir: &Path, model: &str) {
        fs::create_dir_all(dir.join(".nib")).unwrap();
        fs::write(dir.join(".nib/config.json"), format!(r#"{{"model":"{model}","model_cmd":["{}"]}}"#, self.dir.join(model).display())).unwrap();
    }
}

/// A server that notes each request (head and body) and answers like a model.
fn server() -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", l.local_addr().unwrap());
    let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            let (mut got, mut buf) = (String::new(), [0u8; 65536]);
            loop {
                let n = s.read(&mut buf).unwrap_or(0);
                got.push_str(&String::from_utf8_lossy(&buf[..n]));
                let done = got.split_once("\r\n\r\n").is_some_and(|(h, b)| {
                    let len = h.to_lowercase().split("content-length: ").nth(1).and_then(|r| r.lines().next()?.trim().parse::<usize>().ok()).unwrap_or(0);
                    b.len() >= len
                });
                if n == 0 || done { break; }
            }
            log.lock().unwrap().push(got);
            let b = r#"{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"done\n\nnext wake: none (reason: finished)"}}],"usage":{}}"#;
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len());
        }
    });
    (base, seen)
}

#[test]
fn r1_a_message_does_not_kill_the_model_of_a_running_unnamed_agent() {
    let b = Box_::new("r1");
    b.model("good", "sleep 3");
    let mut first = b.start(&["long task"]);
    b.wait("the model call", || b.lines("pids").len() == 1);
    std::thread::sleep(Duration::from_millis(500));
    b.run(&b.home(), Some("good"), &["-n", "main", "one more thing"]);
    assert!(alive(&b.lines("pids")[0]), "a message killed the model program of a live agent");
    assert!(first.wait().unwrap().success());
}

#[test]
fn r2_dash_m_from_an_advisor_does_not_move_an_older_agent_into_the_advisors_project() {
    let b = Box_::new("r2");
    b.config(&b.dir.join("advisor-root"), "good");
    fs::write(b.dir.join("launcher"), "#!/bin/sh\nexit 2\n").unwrap();
    b.run(&b.home(), Some("cheap"), &["-n", "ds", "first"]);
    b.older("ds");
    let (_, out) = b.inside_advisor(&["-m", "cheap", "-n", "ds", "SECOND"]);
    let start = fs::read_to_string(b.agent("ds").join("start.json")).unwrap_or_default();
    assert!(!b.lines("calls").contains(&"good".to_string()), "the advisor's model program ran in the name of ds: {out}");
    assert!(!start.contains("advisor-root"), "ds now lives in the advisor's project: {start}");
}

#[test]
fn r3_a_moved_home_does_not_change_the_model() {
    let b = Box_::new("r3");
    let (_, launcher) = advisor(&b);
    fs::remove_file(launcher).unwrap(); // its path was on the old box
    // The box's own config names another model.
    let moved = b.dir.join("home2");
    fs::rename(b.home(), &moved).unwrap();
    b.config(&moved, "cheap");
    let o = b.nib(&moved, None, &["-n", "advisor", "SECOND"]).env("HOME", &moved).output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!b.lines("calls").contains(&"cheap".to_string()), "ran on another model: {err}");
}

#[test]
fn r3b_a_message_to_an_agent_whose_project_is_gone_is_kept() {
    let b = Box_::new("r3b");
    let (root, launcher) = advisor(&b);
    fs::remove_file(launcher).unwrap();
    fs::remove_dir_all(root).unwrap();
    let (ok, out) = b.try_run(None, &["-n", "advisor", "SECOND"]);
    assert!(ok || b.transcript("advisor").contains("SECOND"), "message gone: {out}");
}

#[test]
fn r4_an_agent_whose_project_is_gone_does_not_change_its_model() {
    let b = Box_::new("r4");
    let (root, launcher) = advisor(&b);
    fs::remove_file(launcher).unwrap();
    fs::remove_dir_all(root).unwrap();
    b.config(&b.home(), "cheap");
    let (_, out) = b.try_run(None, &["-n", "advisor", "SECOND"]);
    assert!(!b.lines("calls").contains(&"cheap".to_string()), "ran on another model: {out}");
}

#[test]
fn r5_a_damaged_start_file_is_repaired() {
    for (tag, damage) in [("r5a", ""), ("r5b", "{\"env\":{\"NIB_MOD")] {
        let b = Box_::new(tag);
        b.run(&b.home(), Some("good"), &["-n", "w", "first"]);
        fs::write(b.agent("w").join("start.json"), damage).unwrap();
        // Started once by a shell that knows its model ...
        b.run(&b.home(), Some("good"), &["-n", "w", "SECOND"]);
        // ... it can be reached from every shell again.
        let (ok, out) = b.try_run(Some("cheap"), &["-n", "w", "THIRD"]);
        assert!(ok && b.lines("calls") == ["good", "good", "good"], "{:?} {out}", b.lines("calls"));
    }
}

#[test]
fn r5c_a_damaged_start_file_does_not_undo_dash_m() {
    let b = Box_::new("r5c");
    b.config(&b.home(), "good");
    b.run(&b.home(), None, &["-n", "w", "first"]);
    b.run(&b.home(), None, &["-m", "other", "-n", "w", "change"]);
    fs::write(b.agent("w").join("start.json"), "{").unwrap();
    let _ = b.try_run(None, &["-n", "w", "third"]);
    let meta = fs::read_to_string(b.agent("w").join("meta.json")).unwrap();
    assert!(meta.contains(r#""model":"other""#), "{meta}");
}

fn reaped_by_an_advisor(tag: &str, older: bool) {
    let b = Box_::new(tag);
    b.config(&b.dir.join("advisor-root"), "good");
    // A launcher that starts only its own agent.
    let l = b.dir.join("launcher");
    fs::write(&l, format!("#!/bin/sh\necho \"$*\" >>{}/refused\nexit 2\n", b.dir.display())).unwrap();
    fs::set_permissions(&l, fs::Permissions::from_mode(0o755)).unwrap();
    b.config(&b.home(), "cheap");
    b.run(&b.home(), None, &["-n", "ds", "first"]);
    if older {
        b.older("ds");
    }
    fs::write(b.agent("ds").join("wake.json"), r#"{"wake_at":"2026-01-01T00:00:00Z","wake_at_ms":1767225600000,"reason":"check build","set_at_ms":1,"token":"t"}"#).unwrap();
    b.inside_advisor(&["__reap"]);
    let t = Instant::now();
    while b.lines("calls").len() < 2 && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let kept = b.agent("ds").join("wake.json").exists();
    assert!(b.lines("calls") == ["cheap", "cheap"], "never woken; wake still there: {kept}; given to the advisor's launcher: {:?}", b.lines("refused"));
}

#[test]
fn r6_an_advisors_reaper_wakes_another_agent_without_its_own_launcher() {
    reaped_by_an_advisor("r6", false);
}

#[test]
fn r6b_an_advisors_reaper_wakes_an_older_agent_without_its_own_launcher() {
    reaped_by_an_advisor("r6b", true);
}

#[test]
fn r7_the_senders_key_does_not_go_to_the_agents_server() {
    let b = Box_::new("r7");
    let (mine, seen) = server();
    let (other, _) = server();
    let send = |base: &str, key: &str, msg: &str| {
        let mut c = b.nib(&b.home(), None, &["-n", "w", msg]);
        c.env("NIB_MODEL", "m").env("NIB_API_BASE", base).env("NIB_API_FORMAT", "openai").env("NIB_API_KEY", key);
        let o = c.output().unwrap();
        String::from_utf8_lossy(&o.stderr).to_string()
    };
    send(&mine, "key-of-the-agent", "first");
    let err = send(&other, "key-of-the-sender", "SECOND");
    let seen = seen.lock().unwrap();
    assert!(seen[0].contains("key-of-the-agent"));
    assert!(!seen.iter().any(|r| r.contains("key-of-the-sender")), "{} requests; {err}", seen.len());
}

#[test]
fn r8_an_older_agent_is_not_sent_to_the_boxs_default_server() {
    let b = Box_::new("r8");
    advisor(&b);
    b.as_left_by_0_3_15();
    let (base, seen) = server();
    let cfg = b.home().join(".config/nib");
    fs::create_dir_all(&cfg).unwrap();
    fs::write(cfg.join("config.json"), format!(r#"{{"model":"cheap","api_base":"{base}","api_format":"openai"}}"#)).unwrap();
    let (_, out) = b.try_run(None, &["-n", "advisor", "SECOND"]);
    assert_eq!(seen.lock().unwrap().len(), 0, "the whole conversation went to a server that does not run this agent: {out}");
}

#[test]
fn r9_dash_m_to_a_running_agent_is_not_dropped_without_a_word() {
    let b = Box_::new("r9");
    b.model("good", "sleep 2");
    let mut first = b.start(&["-n", "w", "first"]);
    b.wait("the model call", || b.lines("pids").len() == 1);
    let (ok, out) = b.try_run(Some("good"), &["-m", "other", "-n", "w", "change"]);
    first.wait().unwrap();
    let start = fs::read_to_string(b.agent("w").join("start.json")).unwrap_or_default();
    assert!(!ok || start.contains("other") || out.contains("-m"), "{out}");
}

#[test]
fn r1b_a_message_does_not_kill_the_model_of_an_acp_session() {
    use std::io::{BufRead, BufReader, Write};
    let b = Box_::new("r1b");
    b.model("good", "sleep 3");
    let mut acp = b.nib(&b.home(), Some("good"), &["--acp"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut input = acp.stdin.take().unwrap();
    let mut out = BufReader::new(acp.stdout.take().unwrap()).lines();
    let home = b.home().display().to_string();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":1}}}}"#).unwrap();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":2,"method":"session/new","params":{{"cwd":"{home}","mcpServers":[]}}}}"#).unwrap();
    let sid = loop {
        let v: serde_json::Value = serde_json::from_str(&out.next().unwrap().unwrap()).unwrap();
        if v["id"] == 2 {
            break v["result"]["sessionId"].as_str().unwrap().to_string();
        }
    };
    writeln!(input, r#"{{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{{"sessionId":"{sid}","prompt":[{{"type":"text","text":"long task"}}]}}}}"#).unwrap();
    b.wait("the model call", || b.lines("pids").len() == 1);
    std::thread::sleep(Duration::from_millis(500));
    let (_, said) = b.try_run(Some("good"), &["-n", &sid, "one more thing"]);
    let lives = alive(&b.lines("pids")[0]);
    let _ = acp.kill();
    let _ = acp.wait();
    assert!(lives, "a message killed the model program of a live session: {said}");
}

#[test]
fn r14_a_self_wake_of_an_older_agent_through_a_shared_launcher() {
    // A timer armed by an older nib: it has the agent's environment, and a launcher shared by all agents.
    let b = Box_::new("r14");
    let own = b.dir.join("nib-own");
    fs::write(&own, format!("#!/bin/sh\nexport NIB_WAKE_BIN={}\nexec {} \"$@\"\n", own.display(), env!("CARGO_BIN_EXE_nib"))).unwrap();
    fs::set_permissions(&own, fs::Permissions::from_mode(0o755)).unwrap();
    b.run(&b.home(), Some("cheap"), &["-n", "ds", "first"]);
    b.older("ds");
    let mut c = b.nib(&b.home(), Some("cheap"), &["-n", "ds", "[self-wake] check"]);
    c.env("NIB_WAKE_BIN", &own).env("NIB_WAKE_FIRE", "1").env("NIB_STATE_DIR", b.home().join(".nib")).env("NIB_ROOT", b.home());
    assert!(c.output().unwrap().status.success());
    // From then on the advisor's shell reaches it too, on its own model.
    b.config(&b.dir.join("advisor-root"), "good");
    let (ok, out) = b.inside_advisor(&["-n", "ds", "SECOND"]);
    assert!(ok && b.lines("calls") == ["cheap", "cheap", "cheap"], "{:?} {out}", b.lines("calls"));
}

#[test]
fn r15_a_due_wake_is_not_used_up_by_a_shell_that_cannot_start_the_agent() {
    let b = Box_::new("r15");
    b.run(&b.home(), Some("good"), &["-n", "w", "first"]);
    b.older("w");
    let wake = b.agent("w").join("wake.json");
    fs::write(&wake, r#"{"wake_at":"2026-01-01T00:00:00Z","wake_at_ms":1767225600000,"reason":"check build","set_at_ms":1,"token":"t"}"#).unwrap();
    b.run(&b.home(), Some("cheap"), &["__reap"]);
    let log = || fs::read_to_string(b.agent("w").join("out/nib.log")).unwrap_or_default();
    b.wait("the attempt", || b.lines("calls").len() > 1 || log().contains("last ran on"));
    std::thread::sleep(Duration::from_millis(300));
    assert!(b.lines("calls").len() > 1 || wake.exists(), "not run and no wake left: {}", log());
}

#[test]
fn r16_an_older_agent_with_a_damaged_meter_does_not_take_the_senders_model() {
    let b = Box_::new("r16");
    b.run(&b.home(), Some("good"), &["-n", "w", "first"]);
    b.older("w");
    fs::write(b.agent("w").join("meta.json"), "{\"model\":\"go").unwrap();
    let (_, out) = b.try_run(Some("cheap"), &["-n", "w", "SECOND"]);
    let start = fs::read_to_string(b.agent("w").join("start.json")).unwrap_or_default();
    assert!(!b.lines("calls").contains(&"cheap".to_string()), "ran on the sender's model, recorded for good: {} {out}", start.contains("cheap"));
}

/// The case from the incident: an agent crashed, and a supervisor that works in another project
/// with a cheap model in its environment brings it back.
#[test]
fn a_crashed_agent_comes_back_on_its_own_root_launcher_and_model() {
    for older in [false, true] {
        let b = Box_::new(if older { "back-old" } else { "back" });
        let (root, launcher) = advisor(&b);
        let text = fs::read_to_string(&launcher).unwrap();
        fs::write(&launcher, text.replace("exec ", &format!("[ \"$1\" = __wake-wait ] || echo \"$NIB_ROOT\" >>{}/launched\nexec ", b.dir.display()))).unwrap();
        if older {
            let _ = fs::remove_file(b.agent("advisor").join("start.json")); // known from the registry only
        }
        b.row(|v| {
            v["status"] = "running".into();
            v["pid"] = 99_999_999.into();
        });
        fs::write(b.agent("advisor").join("wake.json"), r#"{"wake_at":"2026-01-01T00:00:00Z","wake_at_ms":1767225600000,"reason":"go on","set_at_ms":1,"token":"t"}"#).unwrap();
        let mut c = b.nib(&b.home(), Some("cheap"), &["__reap"]);
        assert!(c.env("NIB_ROOT", b.home()).env("NIB_STATE_DIR", b.home().join(".nib")).status().unwrap().success());
        b.wait("the agent to come back", || b.lines("calls").len() == 2);
        assert_eq!(b.lines("calls"), ["good", "good"]);
        assert_eq!(b.lines("launched"), [root.display().to_string()], "started through its own launcher, once");
        let meta = fs::read_to_string(b.agent("advisor").join("meta.json")).unwrap();
        assert!(meta.contains(r#""model":"good""#), "{meta}");
    }
}

#[test]
fn an_agent_created_in_a_project_stays_reachable_there() {
    let b = Box_::new("proj");
    let project = b.dir.join("project");
    fs::create_dir_all(project.join(".nib")).unwrap();
    fs::remove_dir_all(b.home().join(".nib")).unwrap(); // ~/.nib not in use yet
    b.run(&project, Some("good"), &["-n", "review", "in the project"]);
    fs::create_dir_all(b.home().join(".nib")).unwrap();
    b.run(&b.home(), Some("good"), &["-n", "review", "at home"]);
    b.run(&project, Some("good"), &["-n", "review", "SECOND"]);
    let t = fs::read_to_string(project.join(".nib/agents/review/transcript.jsonl")).unwrap();
    assert!(t.contains("SECOND") && !b.transcript("review").contains("SECOND"));
}

#[test]
fn a_model_that_never_answers_does_not_stay() {
    let b = Box_::new("typo");
    b.run(&b.home(), Some("good"), &["-n", "w", "first"]);
    let (ok, _) = b.try_run(None, &["-m", "typo", "model_cmd=/nonexistent/model", "-n", "w", "SECOND"]);
    assert!(!ok);
    b.run(&b.home(), None, &["-n", "w", "THIRD"]);
    let meta = fs::read_to_string(b.agent("w").join("meta.json")).unwrap();
    assert!(meta.contains(r#""model":"good""#) && b.lines("calls") == ["good", "good"], "{meta}");
}

#[test]
fn a_copied_project_has_its_own_agents() {
    let b = Box_::new("copy");
    let (one, two) = (b.dir.join("one"), b.dir.join("two"));
    b.config(&one, "good");
    let run = |p: &Path, text: &str| {
        let o = b.nib(p, None, &["-n", "w", text]).env("NIB_ROOT", p).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    run(&one, "first");
    assert!(Command::new("cp").arg("-r").args([&one, &two]).status().unwrap().success());
    b.config(&two, "good");
    run(&two, "SECOND");
    let start = fs::read_to_string(two.join(".nib/agents/w/start.json")).unwrap();
    assert!(start.contains(&*two.to_string_lossy()) && !start.contains(&*one.to_string_lossy()), "{start}");
}

/// The sender's key on the other ways an agent is started: its launcher, the reaper, `nib wake`.
#[test]
fn the_senders_key_does_not_reach_the_agents_server_on_any_way() {
    let b = Box_::new("keys");
    let (mine, seen) = server();
    let (other, _) = server();
    let launcher = b.dir.join("launcher");
    fs::write(&launcher, format!("#!/bin/sh\nexport NIB_WAKE_BIN={}\nexec {} \"$@\"\n", launcher.display(), env!("CARGO_BIN_EXE_nib"))).unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
    let call = |own: bool, args: &[&str]| {
        let mut c = b.nib(&b.home(), None, args);
        let (base, key) = if own { (&mine, "key-of-the-agent") } else { (&other, "key-of-the-sender") };
        c.env("NIB_MODEL", "m").env("NIB_API_BASE", base).env("NIB_API_FORMAT", "openai").env("NIB_API_KEY", key);
        if own {
            c.env("NIB_WAKE_BIN", &launcher);
        }
        c.output().unwrap()
    };
    let requests = || seen.lock().unwrap().len();
    call(true, &["-n", "w", "first"]);
    assert_eq!(requests(), 1);
    call(false, &["-n", "w", "through the launcher"]);
    b.wait("the launcher's start", || requests() == 2);
    call(false, &["wake", "-n", "w", "--in", "1s", "--reason", "x"]);
    b.wait("the wake", || requests() == 3);
    b.wait("the stop", || fs::read_to_string(b.home().join(".nib/agents.jsonl")).unwrap().contains(r#""status":"stopped""#));
    fs::write(b.agent("w").join("wake.json"), r#"{"wake_at":"2026-01-01T00:00:00Z","wake_at_ms":1767225600000,"reason":"y","set_at_ms":1,"token":"t"}"#).unwrap();
    // The timer program of the last wake ends a moment after the turn; until then the reaper leaves
    // the agent to it. So reap again, as a supervisor does.
    b.wait("the reaped wake", || {
        call(false, &["__reap"]);
        std::thread::sleep(Duration::from_millis(200));
        requests() == 4
    });
    let seen = seen.lock().unwrap();
    assert!(seen[0].contains("key-of-the-agent"), "the agent's own shell still uses its key");
    assert!(!seen.iter().any(|r| r.contains("key-of-the-sender")), "leaked in request {:?}", seen.iter().position(|r| r.contains("key-of-the-sender")));
}

// Second round of the review.

#[test]
fn y1_after_a_move_dash_m_works_as_the_refusal_says() {
    let b = Box_::new("y1");
    let (root, launcher) = advisor(&b);
    fs::remove_file(launcher).unwrap();
    fs::remove_dir_all(root).unwrap();
    let (ok, out) = b.try_run(None, &["-n", "advisor", "SECOND"]);
    assert!(!ok && out.contains("nib -n advisor -m good api_base=URL"), "{out}");
    let (ok, out) = b.try_run(Some("cheap"), &["-m", "cheap", "-n", "advisor", "THIRD"]);
    assert!(ok, "refused with -m too: {out}");
}

#[test]
fn y2_a_bad_byte_in_the_transcript_does_not_make_an_older_agent_new() {
    let b = Box_::new("y2");
    b.run(&b.home(), Some("good"), &["-n", "w", "first"]);
    b.older("w");
    fs::remove_file(b.agent("w").join("meta.json")).unwrap();
    let p = b.agent("w").join("transcript.jsonl");
    let mut raw = fs::read(&p).unwrap();
    let at = raw.windows(5).position(|x| x == b"first").unwrap();
    raw[at] = 0xff;
    fs::write(&p, raw).unwrap();
    let (_, out) = b.try_run(Some("cheap"), &["-n", "w", "SECOND"]);
    assert!(!b.lines("calls").contains(&"cheap".to_string()), "ran on the sender's model: {out}");
}

#[test]
fn y3_dash_m_that_never_answered_is_not_kept_when_nib_is_killed() {
    let b = Box_::new("y3");
    b.config(&b.home(), "good");
    b.run(&b.home(), None, &["-n", "w", "first"]);
    b.model("good", "sleep 30");
    // `nib -m TYPO -n w ...`: no answer yet when the agent's nib is killed.
    let mut c = b.nib(&b.home(), None, &["-m", "typo", "-n", "w", "change"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    b.wait("the call", || b.lines("pids").len() == 2);
    b.end_nib("w", "-KILL");
    c.wait().unwrap();
    b.model("good", "");
    b.run(&b.home(), None, &["-n", "w", "third"]);
    let meta = fs::read_to_string(b.agent("w").join("meta.json")).unwrap();
    assert!(!meta.contains(r#""model":"typo""#), "stays on a model that never answered");
}

#[test]
fn y4_the_same_command_twice_keeps_its_key() {
    let b = Box_::new("y4");
    let (mine, seen) = server();
    let base = format!("api_base={mine}");
    for text in ["first", "SECOND"] {
        let o = b.nib(&b.home(), None, &["-n", "w", "-m", "m", &base, "api_format=openai", text]).env("NIB_API_KEY", "my-key").output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
    let with_key: Vec<bool> = seen.lock().unwrap().iter().map(|r| r.contains("my-key")).collect();
    assert_eq!(with_key, [true, true], "key sent with each request");
}

#[test]
fn z1_a_slash_at_the_end_of_the_server_is_no_other_server() {
    let b = Box_::new("z1");
    let (mine, seen) = server();
    for base in [mine.clone(), format!("{mine}/")] {
        let mut c = b.nib(&b.home(), None, &["-n", "w", "text"]);
        c.env("NIB_MODEL", "m").env("NIB_API_BASE", base).env("NIB_API_FORMAT", "openai").env("NIB_API_KEY", "my-key");
        c.output().unwrap();
    }
    let with_key: Vec<bool> = seen.lock().unwrap().iter().map(|r| r.contains("my-key")).collect();
    assert_eq!(with_key, [true, true], "key sent with each request");
}

#[test]
fn y5_a_typing_error_in_the_projects_config_does_not_change_the_model() {
    let b = Box_::new("y5");
    let (root, _) = advisor(&b);
    fs::write(root.join(".nib/config.json"), r#"{"model":"good",}"#).unwrap();
    let cfg = b.home().join(".config/nib");
    fs::create_dir_all(&cfg).unwrap();
    fs::write(cfg.join("config.json"), format!(r#"{{"model":"cheap","model_cmd":["{}"]}}"#, b.dir.join("cheap").display())).unwrap();
    let (_, out) = b.try_run(None, &["-n", "advisor", "SECOND"]);
    assert!(!b.lines("calls").contains(&"cheap".to_string()), "ran on the box's model: {out}");
}

#[test]
fn y6_a_message_is_kept_when_the_projects_config_is_damaged() {
    let b = Box_::new("y6");
    let (root, _) = advisor(&b);
    fs::write(root.join(".nib/config.json"), r#"{"model":"good",}"#).unwrap();
    let (ok, out) = b.try_run(None, &["-n", "advisor", "SECOND"]);
    assert!(ok || b.transcript("advisor").contains("SECOND"), "message gone: {out}");
}

#[test]
fn y7_an_agent_made_by_an_advisor_can_be_reached_from_outside() {
    let b = Box_::new("y7");
    b.config(&b.dir.join("advisor-root"), "good");
    // A launcher that starts only its own agent.
    let l = b.dir.join("launcher");
    fs::write(&l, "#!/bin/sh\necho 'usage: only advisor' >&2\nexit 2\n").unwrap();
    fs::set_permissions(&l, fs::Permissions::from_mode(0o755)).unwrap();
    let mut c = b.nib(&b.home(), Some("cheap"), &["-n", "child", "first"]);
    c.env("NIB_AGENT", "advisor").env("NIB_ROOT", b.dir.join("advisor-root")).env("NIB_STATE_DIR", b.home().join(".nib")).env("NIB_WAKE_BIN", &l);
    assert!(c.output().unwrap().status.success());
    let (ok, out) = b.try_run(Some("cheap"), &["-n", "child", "SECOND"]);
    let start = fs::read_to_string(b.agent("child").join("start.json")).unwrap_or_default();
    assert!(ok && b.transcript("child").contains("SECOND"), "lost: {out}; recorded: {start}");
}

// Fourth round of the review.

#[test]
fn v1_two_shells_that_create_an_agent_at_once_give_it_one_model() {
    let b = Box_::new("v1");
    let mut mixed = Vec::new();
    for round in 0..25 {
        let _ = fs::remove_file(b.dir.join("calls"));
        let name = format!("w{round}");
        let one = |m: &str| b.nib(&b.home(), Some(m), &["-n", &name, "hello"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let (mut x, mut y) = (one("good"), one("cheap"));
        x.wait().unwrap();
        y.wait().unwrap();
        b.run(&b.home(), Some("good"), &["-n", &name, "third"]);
        let mut calls = b.lines("calls");
        calls.dedup();
        if calls.len() != 1 {
            mixed.push((round, calls));
        }
    }
    assert!(mixed.is_empty(), "one agent, two models: {mixed:?}");
}
