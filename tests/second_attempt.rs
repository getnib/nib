#![cfg(target_os = "linux")]
//! `second_attempt`: a scripted model does the task twice from the same start state, a third session settles.
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// The model says which session it is by the text of the task and runs the command given for that session.
const MODEL: &str = r#"import json, os, sys
msgs = json.load(sys.stdin)["messages"]
here = os.path.dirname(os.path.abspath(sys.argv[0]))
task = next(m["content"] for m in msgs if m["role"] == "user")
name = "settle" if task.startswith("Two independent solutions") else ("second" if os.path.exists(here + "/first.done") else "first")
if name == "first" and any(m["role"] == "tool" for m in msgs):
    open(here + "/first.done", "w").close()
elif name == "second" and not any(m["role"] == "tool" for m in msgs):
    open(here + "/second.seen", "w").write(json.dumps(msgs))
elif name == "settle":
    open(here + "/settle.seen", "w").write(task)
cmd = json.load(open(here + "/commands.json")).get(name)
if cmd is None:
    sys.exit(3)
if any(m["role"] == "tool" for m in msgs) or cmd == "":
    msg, end = {"role": "assistant", "content": name + " is finished"}, "stop"
else:
    msg = {"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": json.dumps({"command": cmd})}}]}
    end = "tool_calls"
print(json.dumps({"choices": [{"finish_reason": end, "message": msg}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}))
"#;

struct Box_(PathBuf);
impl Drop for Box_ {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Box_ {
    /// A project with files of several kinds, and the model beside it.
    fn new(name: &str, commands: Value) -> Self {
        let d = std::env::temp_dir().join(format!("nib-second-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("p/.nib")).unwrap();
        let b = Box_(d.canonicalize().unwrap());
        let p = b.p();
        fs::create_dir_all(p.join("src/deep")).unwrap();
        fs::write(p.join("src/deep/a.txt"), "start\n").unwrap();
        fs::write(p.join("gone.txt"), "still here\n").unwrap();
        fs::write(p.join("run.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(p.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(p.join("locked"), "read only\n").unwrap();
        fs::set_permissions(p.join("locked"), fs::Permissions::from_mode(0o444)).unwrap();
        symlink("src/deep/a.txt", p.join("link")).unwrap();
        fs::write(b.0.join("model.py"), MODEL).unwrap();
        fs::write(b.0.join("commands.json"), commands.to_string()).unwrap();
        b
    }
    fn p(&self) -> PathBuf {
        self.0.join("p")
    }
    fn nib(&self, settings: Value, args: &[&str]) -> Output {
        let mut cfg = json!({"model": "m", "model_cmd": ["python3", self.0.join("model.py")], "retry_max": 0});
        for (k, v) in settings.as_object().unwrap() {
            cfg[k] = v.clone();
        }
        fs::write(self.p().join(".nib/config.json"), cfg.to_string()).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        for (k, _) in std::env::vars() {
            if k.starts_with("NIB_") || k == "AGENTS_ROOT" || k == "SAILBOX_ID" {
                c.env_remove(k);
            }
        }
        c.env("HOME", &self.0).env("NIB_ROOT", self.p()).env("NIB_STATE_DIR", self.p().join(".nib"));
        c.env("NIB_OWNERS_FILE", "/nonexistent").env("NIB_AGENT_HOMES_FILE", "/nonexistent");
        c.current_dir(self.p()).stdin(Stdio::null()).args(args).output().unwrap()
    }
    fn on(&self) -> Output {
        self.nib(json!({"second_attempt": true}), &["-n", "job", "-p", "do the job"])
    }
    fn text(&self, f: &str) -> String {
        fs::read_to_string(self.p().join(f)).unwrap_or_else(|_| "(none)".into())
    }
    fn event(&self) -> Value {
        let all = self.text(".nib/agents/job/events.jsonl");
        all.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|e| e["kind"] == "second_attempt")
            .unwrap_or(Value::Null)
    }
    fn ran(&self, session: &str) -> bool {
        self.p().join(".nib/agents").join(session).join("transcript.jsonl").is_file()
    }
}

/// Everything in the project but nib's state: name, permissions, content or link target.
fn picture(dir: &Path) -> Vec<String> {
    let (mut all, mut open) = (vec![], vec![dir.to_path_buf()]);
    while let Some(d) = open.pop() {
        for e in fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
            if e.ends_with(".nib") {
                continue;
            }
            let m = fs::symlink_metadata(&e).unwrap();
            let what = if m.is_symlink() {
                format!("-> {}", fs::read_link(&e).unwrap().display())
            } else if m.is_dir() {
                open.push(e.clone());
                "folder".into()
            } else {
                fs::read_to_string(&e).unwrap()
            };
            all.push(format!("{} {:o} {what}", e.strip_prefix(dir).unwrap().display(), m.permissions().mode()));
        }
    }
    all.sort();
    all
}

const FIRST: &str = "echo one > src/deep/a.txt; rm gone.txt link; chmod -x run.sh; rm -f locked; echo new > locked; mkdir made; echo x > made/only-first";
const SECOND: &str = "ls -lR . > ../second.ls; cat src/deep/a.txt > ../second.a; echo two > src/deep/a.txt; echo y > only-second";

#[test]
fn both_results_come_from_the_same_start_and_the_third_session_delivers() {
    let settle = "ls > ../settle.ls; cat src/deep/a.txt > ../settle.a; cat .nib/agents/job/two/A/src/deep/a.txt .nib/agents/job/two/B/src/deep/a.txt > src/deep/a.txt";
    let b = Box_::new("all", json!({"first": FIRST, "second": SECOND, "settle": settle}));
    let before = picture(&b.p());
    let out = b.on();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    // The second session found the start state and only the task: nothing of the first.
    assert_eq!(fs::read_to_string(b.0.join("second.a")).unwrap(), "start\n");
    let ls = fs::read_to_string(b.0.join("second.ls")).unwrap();
    assert!(ls.contains("gone.txt") && ls.contains("link -> src/deep/a.txt") && !ls.contains("made"), "{ls}");
    assert!(ls.contains("-rwxr-xr-x") && ls.contains("-r--r--r--"), "{ls}");
    let seen = fs::read_to_string(b.0.join("second.seen")).unwrap();
    assert!(seen.contains("do the job") && !seen.contains("only-first"));
    // The third one found the start state too, and both results with the task.
    assert_eq!(fs::read_to_string(b.0.join("settle.a")).unwrap(), "start\n");
    assert!(!fs::read_to_string(b.0.join("settle.ls")).unwrap().contains("only-"));
    let asked = fs::read_to_string(b.0.join("settle.seen")).unwrap();
    assert!(asked.contains("two/A and B in ") && asked.contains("two/B. Neither") && asked.ends_with("The task:\ndo the job"), "{asked}");
    // Delivered is what the third one made; everything it left alone is as it was at the start.
    assert_eq!(b.text("src/deep/a.txt"), "one\ntwo\n");
    let changed: Vec<_> = picture(&b.p()).into_iter().filter(|l| !before.contains(l)).collect();
    assert_eq!(changed.len(), 1, "{changed:?}");
    let e = b.event();
    assert_eq!((e["state"].as_str(), e["cost_usd"].as_array().map(Vec::len)), (Some("settled"), Some(3)), "{e}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("settle is finished"));
}

#[test]
fn the_first_result_is_kept_when_a_later_session_fails() {
    for (name, commands) in [
        ("second-fails", json!({"first": FIRST})),
        ("settle-fails", json!({"first": FIRST, "second": SECOND})),
    ] {
        let b = Box_::new(name, commands.clone());
        let out = b.on();
        let kept = picture(&b.p());
        assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(b.event()["state"], "first kept", "{name}: {}", b.event());
        // Exactly what a plain run leaves.
        let plain = Box_::new(&format!("{name}-plain"), commands);
        assert!(plain.nib(json!({}), &["-n", "job", "-p", "do the job"]).status.success());
        assert_eq!(kept, picture(&plain.p()), "{name}");
        assert_eq!(b.text("src/deep/a.txt"), "one\n");
    }
}

#[test]
fn equal_results_need_no_third_session() {
    let b = Box_::new("same", json!({"first": "echo one > r", "second": "echo one > r"}));
    assert!(b.on().status.success());
    assert_eq!((b.event()["state"].as_str(), b.ran("job-second"), b.ran("job-settle")), (Some("same"), true, false));
    assert_eq!(b.text("r"), "one\n");
}

#[test]
fn stays_a_plain_run_when_a_second_one_makes_no_sense() {
    let skipped = |name: &str, first: &str, settings: Value, args: &[&str], why: &str| {
        let b = Box_::new(name, json!({"first": first, "second": "echo two > r"}));
        let out = b.nib(settings, args);
        assert!(!b.ran("job-second"), "{name} started a second session");
        assert!(b.event()["why"].as_str().unwrap_or("").contains(why), "{name}: {}", b.event());
        (b, out)
    };
    let on = json!({"second_attempt": true});
    let once = ["-n", "job", "-p", "do the job"];
    let (b, _) = skipped("off", "echo one > r", json!({}), &once, "");
    assert_eq!((b.event(), b.text("r").as_str()), (Value::Null, "one\n"));
    // An agent that can be woken again is no one-shot run.
    let (b, _) = skipped("named", "echo one > r", on.clone(), &["-n", "job", "do the job"], "");
    assert_eq!(b.event(), Value::Null);
    skipped("question", "", on.clone(), &once, "changed no file");
    let late = json!({"second_attempt": true, "max_minutes": 0.2});
    skipped("late", "echo one > r; sleep 6", late, &once, "too little time");
    let (b, _) = skipped("server", "echo one > r; setsid sleep 20 >/dev/null 2>&1 & sleep 0.5", on.clone(), &once, "left a program running");
    assert_eq!(b.text("r"), "one\n");
    skipped("pipe", "echo one > r; mkfifo f", on.clone(), &once, "no file, folder or link");
    // The second question of a conversation needs what was said before.
    let b = Box_::new("again", json!({"first": "echo one > r", "second": "echo two > r"}));
    assert!(b.nib(json!({}), &once).status.success());
    assert!(b.nib(on, &["-n", "job", "-p", "and now this"]).status.success());
    assert!(!b.ran("job-second"));
    assert!(b.event()["why"].as_str().unwrap().contains("already has a conversation"));
}
