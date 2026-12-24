//! The stop rule is for agents that run unattended: without the setting, a second task says nothing of it.
#![cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

fn second_request(tag: &str, set: &str) -> String {
    let root = std::env::temp_dir().join(format!("nib-stop-rule-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".nib")).unwrap();
    // First reply: one command. After its result, and for the second task: a plain answer.
    let model = root.join("model");
    fs::write(&model, format!("#!/bin/sh\ncat >{0}/request\nif [ -e {0}/ran ]; then\necho '{{\"choices\":[{{\"finish_reason\":\"stop\",\"message\":{{\"role\":\"assistant\",\"content\":\"done\"}}}}],\"usage\":{{}}}}'\nelse touch {0}/ran\necho '{{\"choices\":[{{\"finish_reason\":\"tool_calls\",\"message\":{{\"role\":\"assistant\",\"content\":null,\"tool_calls\":[{{\"id\":\"c1\",\"type\":\"function\",\"function\":{{\"name\":\"bash\",\"arguments\":\"{{\\\"command\\\":\\\"true\\\"}}\"}}}}]}}}}],\"usage\":{{}}}}'\nfi\n", root.display())).unwrap();
    fs::set_permissions(&model, fs::Permissions::from_mode(0o755)).unwrap();
    for task in ["first task", "second task"] {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("NIB_") || k == "SAILBOX_ID") {
            c.env_remove(k);
        }
        c.args([task]).current_dir(&root).env("HOME", &root).env("NIB_ROOT", &root).env("NIB_OWNERS_FILE", "/nonexistent");
        c.env("NIB_MODEL", "m").env("NIB_MODEL_CMD", &model).env("NIB_REQUIRE_WAKE_DECISION", set);
        assert!(c.output().unwrap().status.success());
    }
    let sent = fs::read_to_string(root.join("request")).unwrap();
    let _ = fs::remove_dir_all(&root);
    assert!(sent.contains("second task"), "{sent}");
    sent
}

#[test]
fn the_next_task_carries_no_wake_note_unless_the_rule_is_on() {
    assert!(!second_request("off", "0").contains("[wake]"));
    assert!(second_request("on", "1").contains("[wake] last stop had neither"));
}
