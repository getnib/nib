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
    /// `nib ARGS` from `cwd`, with the sender's own `NIB_MODEL` / `NIB_MODEL_CMD` when `model` is set.
    fn nib(&self, cwd: &Path, model: Option<&str>, args: &[&str]) -> Command {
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
        let _ = fs::remove_file(self.agent("advisor").join("start.json"));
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
    Command::new("kill").args([signal, &first.id().to_string()]).status().unwrap();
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
