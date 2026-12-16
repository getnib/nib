use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn new_with_goal_keeps_parent() {
    check_goal_parent(false);
}

#[test]
fn load_then_set_goal_keeps_parent() {
    check_goal_parent(true);
}

fn check_goal_parent(load: bool) {
    let root = std::env::temp_dir().join(format!("nib-goal-{}-{load}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let state = root.join(".nib");
    fs::create_dir(&state).unwrap();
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
        "NIB_REASONING_EFFORT",
        "NIB_TAIL_EFFORT",
        "NIB_TAIL_EFFORT_TURN",
        "NIB_REQUIRE_WAKE_DECISION",
        "NIB_AGENT",
        "NIB_PARENT",
        "NIB_WAKE_FIRE",
        "NIB_EXTERNAL_WAKE_SCHEDULER",
        "NIB_QUIET",
        "NIB_WORKSPACE_CWD",
        "NIB_WAKE_BIN",
    ] {
        cmd.env_remove(key);
    }
    let mut child = cmd
        .arg("--acp")
        .current_dir(&root)
        .env("HOME", &root)
        .env("NIB_ROOT", &root)
        .env("NIB_STATE_DIR", &state)
        .env("NIB_AGENT", "boss")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut send = |id: u32, method: &str, params: Value| {
        let request = json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params});
        writeln!(input, "{request}").unwrap();
    };
    send(1, "initialize", json!({"protocolVersion":1}));
    if load {
        // A restored session can receive its first goal before its first prompt.
        send(
            2,
            "session/load",
            json!({"cwd":root,"sessionId":"worker","mcpServers":[]}),
        );
        send(
            3,
            "session/set_goal",
            json!({"sessionId":"worker","goal":"Check counts"}),
        );
    } else {
        send(
            2,
            "session/new",
            json!({"cwd":root,"goal":"Check counts","mcpServers":[]}),
        );
    }
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let replies: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let result = |id: u32| {
        let reply = replies.iter().find(|v| v["id"] == id).unwrap();
        assert!(reply.get("result").is_some(), "{reply}");
        &reply["result"]
    };
    let sid = if load {
        result(2);
        result(3);
        "worker"
    } else {
        result(2)["sessionId"].as_str().unwrap()
    };
    let registry = fs::read_to_string(state.join("agents.jsonl")).unwrap();
    let entry = registry
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|v| v["name"] == sid)
        .unwrap();
    let dir = state.join("agents").join(sid);
    let meta: Value = serde_json::from_slice(&fs::read(dir.join("meta.json")).unwrap()).unwrap();
    let goal = fs::read_to_string(dir.join("goal.md")).unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(goal.contains("Check counts"));
    assert_eq!(entry["parent"], "boss");
    assert_eq!(meta["parent"], "boss");
}
