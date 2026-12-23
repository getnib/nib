//! Integration test (real binary, scripted model): a write that stops halfway, as on a full
//! disk, must not end the run. nib used to leave half a line in transcript.jsonl, read it back
//! as a broken edit and stop with "transcript.jsonl does not parse".
//! A file size limit (`ulimit -f`) cuts the write in the same place without needing a full disk.
//! Linux only: on the macOS runner the limit was never reached.
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::fs;
use std::process::Command;

#[test]
fn half_written_transcript_line_does_not_stop_the_run() {
    let root = std::env::temp_dir().join(format!("nib-full-disk-it-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".nib")).unwrap();
    let script = root.join("adapter.py");
    fs::write(
        &script,
        r#"import json, sys
msgs = json.load(sys.stdin)["messages"]
n = sum(1 for m in msgs if m.get("role") == "tool")
if n < 14:
    cmd = "head -c 3000 /dev/zero | tr '\\0' x; echo step %d" % n
    msg = {"role": "assistant", "content": "", "tool_calls": [{"id": "c%d" % n, "type": "function", "function": {"name": "bash", "arguments": json.dumps({"command": cmd})}}]}
    fr = "tool_calls"
else:
    msg = {"role": "assistant", "content": "all 14 steps ran"}
    fr = "stop"
print(json.dumps({"choices": [{"finish_reason": fr, "message": msg}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}))
"#,
    )
    .unwrap();
    let cfg = serde_json::json!({"model_cmd": ["python3", script.to_string_lossy()], "auto_rearm": false});
    fs::write(root.join(".nib/config.json"), cfg.to_string()).unwrap();

    let mut cmd = Command::new("sh");
    // A write past the limit is cut short; the signal that would end nib is ignored.
    cmd.args(["-c", "trap '' XFSZ; ulimit -f 40; exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_nib"))
        .args(["-n", "t", "-p", "run the steps"])
        .current_dir(&root);
    for key in ["AGENTS_ROOT", "NIB_API_BASE", "NIB_API_FORMAT", "NIB_API_KEY", "NIB_MODEL", "NIB_AGENT"] {
        cmd.env_remove(key);
    }
    let out = cmd
        .env("NIB_ROOT", &root)
        .env("NIB_STATE_DIR", root.join(".nib"))
        .env("HOME", &root)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let dir = root.join(".nib/agents/t");
    let transcript = fs::read_to_string(dir.join("transcript.jsonl")).unwrap();
    assert!(!text.contains("does not parse"), "{text}");
    assert!(out.status.success(), "{text}");
    assert!(text.contains("all 14 steps ran"), "{text}");
    // The limit was really reached, and the file holds whole messages only.
    assert!(!transcript.contains("step 13"), "the size limit was never reached");
    assert!(transcript.ends_with('\n'));
    for line in transcript.lines() {
        serde_json::from_str::<Value>(line).expect("a whole message per line");
    }
    let _ = fs::remove_dir_all(&root);
}
