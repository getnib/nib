//! Effort-homes name guard (2026-12-23): on a box with one Linux user (effort) per home
//! `/etc/nib/agent-homes.json` maps every agent name to its user. A run for a
//! name that belongs to ANOTHER user must never create that agent in this user's state dir:
//! `nib -n NAME <msg>` hands the message to the real home through the ops relay (one request,
//! box = this box's own id), and `nib wake` / `nib goal` writes are
//! refused. Own names, unknown names and a missing or broken map behave as before.
#![cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BOX: &str = "sb_e66752e6-1111-4111-8111-111111111111";

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nib-homes-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("bin")).unwrap();
    d
}

fn python() -> String {
    for c in ["python3", "python"] {
        if let Ok(o) = Command::new("sh")
            .args(["-c", &format!("command -v {c}")])
            .output()
        {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if o.status.success() && !s.is_empty() {
                return s;
            }
        }
    }
    "python3".to_string()
}

fn current_user() -> String {
    let out = Command::new("id").arg("-un").output().expect("id -un");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A fake model adapter (model_cmd): records one line in `calls` per request, answers stop.
fn install_fake_model(root: &Path) -> PathBuf {
    let calls = root.join("model-calls.txt");
    let script = root.join("adapter.py");
    fs::write(
        &script,
        format!(
            r#"import json, sys
req = json.load(sys.stdin)
open({calls:?}, "a").write("call\n")
print(json.dumps({{"choices": [{{"finish_reason": "stop", "message": {{"role": "assistant", "content": "done"}}}}], "usage": {{"prompt_tokens": 10, "completion_tokens": 2, "prompt_tokens_details": {{"cached_tokens": 0}}}}}}))
"#,
            calls = calls.to_string_lossy()
        ),
    )
    .unwrap();
    let cfg = serde_json::json!({
        "model": "fake-model",
        "model_cmd": [python(), script.to_string_lossy()],
        "context_window": 100000
    });
    fs::create_dir_all(root.join(".nib")).unwrap();
    fs::write(root.join(".nib/config.json"), cfg.to_string()).unwrap();
    calls
}

fn write_homes(root: &Path, body: &str) -> PathBuf {
    let p = root.join("agent-homes.json");
    fs::write(&p, body).unwrap();
    p
}

fn nib_cmd(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nib"));
    for key in [
        "NIB_STATE_DIR",
        "NIB_ROOT",
        "AGENTS_ROOT",
        "NIB_API_BASE",
        "NIB_API_FORMAT",
        "NIB_API_KEY",
        "NIB_MODEL",
        "NIB_MODEL_CMD",
        "NIB_AGENT",
        "NIB_PARENT",
        "NIB_WAKE_FIRE",
        "NIB_WAKE_BIN",
        "NIB_RESTARTED",
        "NIB_EXTERNAL_WAKE_SCHEDULER",
        "NIB_ALLOW_CROSS_BOX",
        "NIB_OWNERS_FILE",
        "NIB_OWNERS_GS",
        "NIB_CROSS_BOX_WAIT_S",
        "NIB_AGENT_HOMES_FILE",
        "NIB_BOX_ID",
        "SAILBOX_ID",
    ] {
        cmd.env_remove(key);
    }
    cmd.current_dir(root)
        .env("HOME", root)
        .env("NIB_ROOT", root)
        .env("NIB_STATE_DIR", root.join(".nib"))
        .env("NIB_REQUIRE_WAKE_DECISION", "0")
        .env("NIB_CROSS_BOX_WAIT_S", "0")
        .env("NIB_OWNERS_FILE", root.join("absent-owners.json"))
        .env("PATH", root.join("bin"))
        .env("SAILBOX_ID", BOX);
    cmd
}

fn outbox_files(root: &Path) -> Vec<PathBuf> {
    let d = root.join(".nib").join("ops").join("outbox");
    let mut v: Vec<PathBuf> = fs::read_dir(d)
        .map(|it| it.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn registry_text(root: &Path) -> String {
    fs::read_to_string(root.join(".nib").join("agents.jsonl")).unwrap_or_default()
}

#[test]
fn other_users_name_is_delivered_once_and_nothing_is_created_here() {
    let root = tmpdir("deliver");
    let _calls = install_fake_model(&root);
    let homes = write_homes(&root, r#"{"their-agent":"other-user"}"#);
    let out = nib_cmd(&root)
        .env("NIB_AGENT_HOMES_FILE", &homes)
        .args(["-n", "their-agent", "hello"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("lives with user other-user on this box"), "stdout: {stdout}");
    assert!(stdout.contains("ops relay"), "stdout: {stdout}");
    // exactly one relay request: op ping, box = THIS box's own id, by_box same
    let files = outbox_files(&root);
    assert_eq!(files.len(), 1, "one outbox request expected, got {:?}", files);
    let req: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&files[0]).unwrap()).unwrap();
    assert_eq!(req["op"], "ping");
    assert_eq!(req["box"], BOX);
    assert_eq!(req["by_box"], BOX);
    assert_eq!(req["agent"], "their-agent");
    assert_eq!(req["message"], "hello");
    // no local agent dir, no registry row, no model turn
    assert!(!root.join(".nib").join("agents").join("their-agent").exists(), "no local copy may be created");
    assert!(!registry_text(&root).contains("their-agent"), "no registry row for a delivered name");
    assert!(!root.join("model-calls.txt").exists(), "the message must not run a model turn here");
}

#[test]
fn other_users_name_with_an_existing_local_folder_is_still_delivered_not_run() {
    let root = tmpdir("existing");
    let _calls = install_fake_model(&root);
    let homes = write_homes(&root, r#"{"their-agent":"other-user"}"#);
    // An old stray local copy: the message must NOT
    // be written into it and no turn may run here.
    let dir = root.join(".nib").join("agents").join("their-agent");
    fs::create_dir_all(dir.join("inbox")).unwrap();
    fs::create_dir_all(dir.join("out")).unwrap();
    fs::write(
        dir.join("transcript.jsonl"),
        "{\"role\":\"user\",\"content\":\"old line\"}\n",
    )
    .unwrap();
    let out = nib_cmd(&root)
        .env("NIB_AGENT_HOMES_FILE", &homes)
        .args(["-n", "their-agent", "NEW MESSAGE"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("lives with user other-user on this box"), "stdout: {stdout}");
    assert_eq!(outbox_files(&root).len(), 1, "the message goes to the real home via the relay");
    let transcript = fs::read_to_string(dir.join("transcript.jsonl")).unwrap();
    assert_eq!(transcript, "{\"role\":\"user\",\"content\":\"old line\"}\n", "local transcript must be untouched");
    assert!(!transcript.contains("NEW MESSAGE"));
    assert!(!root.join("model-calls.txt").exists(), "no turn may run for another user's name");
}

#[test]
fn own_name_runs() {
    let root = tmpdir("own");
    let calls = install_fake_model(&root);
    let me = current_user();
    let homes = write_homes(&root, &format!(r#"{{"own-agent":"{me}"}}"#));
    let out = nib_cmd(&root)
        .env("NIB_AGENT_HOMES_FILE", &homes)
        .args(["-n", "own-agent", "hello own"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(!stderr.contains("lives with user"), "stderr: {stderr}");
    let transcript = fs::read_to_string(root.join(".nib/agents/own-agent/transcript.jsonl")).unwrap();
    assert!(transcript.contains("hello own"), "transcript: {transcript}");
    assert!(calls.exists(), "the model adapter must have run");
    assert!(outbox_files(&root).is_empty());
}

#[test]
fn name_not_in_the_map_runs() {
    let root = tmpdir("unknown");
    let calls = install_fake_model(&root);
    let homes = write_homes(&root, r#"{"their-agent":"other-user"}"#);
    let out = nib_cmd(&root)
        .env("NIB_AGENT_HOMES_FILE", &homes)
        .args(["-n", "fresh-agent", "hello fresh"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(!stderr.contains("lives with user"), "stderr: {stderr}");
    assert!(calls.exists(), "the model adapter must have run");
    assert!(root.join(".nib/agents/fresh-agent/transcript.jsonl").exists());
}

#[test]
fn missing_or_broken_map_runs() {
    let me = current_user();
    for (tag, body) in [("missing", None), ("broken", Some("not json {"))] {
        let root = tmpdir(tag);
        let calls = install_fake_model(&root);
        let mut cmd = nib_cmd(&root);
        if let Some(b) = body {
            cmd.env("NIB_AGENT_HOMES_FILE", write_homes(&root, b));
        } else {
            cmd.env("NIB_AGENT_HOMES_FILE", root.join("no-such-homes.json"));
        }
        // sanity: the same map with a foreign owner would refuse
        let out = cmd.args(["-n", "some-agent", "hello"]).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{tag}: stderr: {stderr}");
        assert!(!stderr.contains("lives with user"), "{tag}: stderr: {stderr}");
        assert!(calls.exists(), "{tag}: the model adapter must have run");
        assert!(root.join(".nib/agents/some-agent/transcript.jsonl").exists(), "{tag}: agent ran");
    }
    // and a valid map naming the same agent under another user does refuse (control)
    let root = tmpdir("control");
    let _calls = install_fake_model(&root);
    let homes = write_homes(&root, &format!(r#"{{"some-agent":"not-{me}"}}"#));
    let out = nib_cmd(&root)
        .env("NIB_AGENT_HOMES_FILE", &homes)
        .args(["-n", "some-agent", "hello"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(&format!("lives with user not-{me} on this box")), "stdout: {stdout}");
    assert!(!root.join(".nib/agents/some-agent").exists());
}

#[test]
fn wake_and_goal_writes_are_refused_and_create_nothing() {
    let root = tmpdir("wakegoal");
    let homes = write_homes(&root, r#"{"their-agent":"other-user"}"#);
    // wake on a foreign name
    let out = nib_cmd(&root)
        .env("NIB_AGENT_HOMES_FILE", &homes)
        .args(["wake", "-n", "their-agent", "--in", "15m", "--reason", "x"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "wake must be refused: stderr {err}");
    assert!(err.contains("lives with user other-user on this box"), "stderr: {err}");
    assert!(!root.join(".nib").join("agents").join("their-agent").exists(), "wake must create no dir");
    assert!(!root.join(".nib/agents/their-agent/wake.json").exists());
    assert!(!registry_text(&root).contains("their-agent"));
    // goal write on a foreign name
    let out = nib_cmd(&root)
        .env("NIB_AGENT_HOMES_FILE", &homes)
        .args(["goal", "-n", "their-agent", "do things"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "goal write must be refused: stderr {err}");
    assert!(err.contains("lives with user other-user on this box"), "stderr: {err}");
    assert!(!root.join(".nib").join("agents").join("their-agent").exists(), "goal must create no dir");
    assert!(!root.join(".nib/agents/their-agent/goal.md").exists());
    assert!(!registry_text(&root).contains("their-agent"));
    // no exception for an existing local folder: wake and goal writes are refused too
    let dir = root.join(".nib/agents/their-agent");
    fs::create_dir_all(&dir).unwrap();
    let out = nib_cmd(&root)
        .env("NIB_AGENT_HOMES_FILE", &homes)
        .args(["wake", "-n", "their-agent", "--in", "15m", "--reason", "x"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "wake on an existing stray dir must be refused: {err}");
    assert!(err.contains("lives with user other-user on this box"), "stderr: {err}");
    assert!(!dir.join("wake.json").exists(), "no wake state may be written");
    let out = nib_cmd(&root)
        .env("NIB_AGENT_HOMES_FILE", &homes)
        .args(["goal", "-n", "their-agent", "do things"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "goal write on an existing stray dir must be refused: {err}");
    assert!(!dir.join("goal.md").exists(), "no goal may be written");
}
