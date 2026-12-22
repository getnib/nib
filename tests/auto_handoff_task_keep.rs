//! Integration test (real binary, no screen): auto_handoff_if_over_cap with an
//! oversized first user message keeps a truncated task head within half the
//! keep budget, writes the full original task to handoff.md, and reports it in
//! the auto_handoff event (kept_first_user = "truncated").

use serde_json::Value;
use std::fs;
use std::process::Command;

#[test]
fn auto_handoff_truncates_big_task_writes_handoff_md_and_reports_event() {
    let root = std::env::temp_dir().join(format!("nib-handoff-it-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".nib")).unwrap();
    let script = root.join("adapter.py");
    fs::write(
        &script,
        r#"import json, sys
req = json.load(sys.stdin)
msgs = req["messages"]
tool_msgs = [m for m in msgs if m.get("role") == "tool"]
if not tool_msgs:
    out = {"choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo hi\"}"}}]}}],
           "usage": {"prompt_tokens": 4000, "completion_tokens": 5, "prompt_tokens_details": {"cached_tokens": 0}}}
else:
    first_user = next(m for m in msgs if m.get("role") == "user")
    c = first_user.get("content", "")
    assert isinstance(c, str), c
    assert "task truncated in handoff; full text in handoff.md" in c, c[:300]
    assert c.startswith("TASK-HEAD-INTEGRATION: "), c[:120]
    assert any(m.get("role") == "user" and "context auto-handoff" in (m.get("content") or "") for m in msgs), "handoff note present"
    out = {"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "done after handoff"}}],
           "usage": {"prompt_tokens": 900, "completion_tokens": 5, "prompt_tokens_details": {"cached_tokens": 0}}}
print(json.dumps(out))
"#,
    )
    .unwrap();
    let py = if Command::new("python3").arg("--version").output().is_ok() {
        "python3"
    } else {
        "python"
    };
    let cfg = serde_json::json!({
        "context_window": 4000,
        "model": "adapter-model",
        "model_cmd": [py, script.to_string_lossy()]
    });
    fs::write(root.join(".nib/config.json"), cfg.to_string()).unwrap();

    let head = "TASK-HEAD-INTEGRATION: ";
    let task = format!("{}{}", head, "x".repeat(14000));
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
        "NIB_EXTERNAL_WAKE_SCHEDULER",
        "NIB_QUIET",
        "NIB_WORKSPACE_CWD",
    ] {
        cmd.env_remove(key);
    }
    let out = cmd
        .current_dir(&root)
        .env("HOME", &root)
        .env("NIB_ROOT", &root)
        .env("NIB_STATE_DIR", root.join(".nib"))
        .env("NIB_REQUIRE_WAKE_DECISION", "0")
        .args(["-n", "bench", &task])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "nib exited {:?}: {stderr}", out.status.code());

    let dir = root.join(".nib/agents/bench");
    let events = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let ev: Value = events
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["kind"] == "auto_handoff")
        .expect("auto_handoff event recorded");
    assert_eq!(ev["kept_first_user"], "truncated", "{ev}");
    assert_eq!(ev["window"], 4000, "{ev}");

    let handoff_md = fs::read_to_string(dir.join("handoff.md")).unwrap();
    assert!(
        handoff_md.contains("## Original task (full, captured at handoff)"),
        "handoff.md has the original task heading"
    );
    assert!(handoff_md.contains(&task), "handoff.md keeps the full original task");

    let transcript = fs::read_to_string(dir.join("transcript.jsonl")).unwrap();
    let first_user: Value = transcript
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["role"] == "user")
        .unwrap();
    let c = first_user["content"].as_str().unwrap();
    assert!(c.starts_with(head), "kept task starts with the task head");
    assert!(c.contains("task truncated in handoff; full text in handoff.md"));

    let meta: Value = serde_json::from_slice(&fs::read(dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["status"], "stopped");
    let _ = fs::remove_dir_all(&root);
}
