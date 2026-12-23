#![cfg(unix)]
//! Two messages at the same moment to a stopped agent: one process, both messages read.

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

#[test]
fn messages_at_the_same_moment_start_one_process() {
    let root = std::env::temp_dir().join(format!("nib-oneproc-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".nib")).unwrap();
    let model = root.join("model");
    // Counts the model calls that run at the same time.
    std::fs::write(
        &model,
        format!(
            r#"#!/bin/sh
cd {}; mkdir -p busy; cat > "request.$$"; touch "busy/$$"; ls busy | wc -l >> peak; sleep 0.4; rm "busy/$$"
printf '%s' '{{"choices":[{{"finish_reason":"stop","message":{{"role":"assistant","content":"ok\n\nnext wake: none (reason: finished)"}}}}],"usage":{{}}}}'
"#,
            root.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&model, std::fs::Permissions::from_mode(0o755)).unwrap();
    for round in 0..5 {
        let send = |i: usize| {
            let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
            c.args(["-n", "t", &format!("MSG-{round}-{i}")]).current_dir(&root);
            for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_WAKE_FIRE"] {
                c.env_remove(k);
            }
            c.env("HOME", &root).env("NIB_ROOT", &root).env("NIB_WAKE_BIN", "/bin/true");
            c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", &model);
            c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
        };
        let all: Vec<_> = (0..4).map(send).collect();
        for mut c in all {
            assert!(c.wait().unwrap().success());
        }
    }
    let peak = std::fs::read_to_string(root.join("peak")).unwrap();
    let most = peak.lines().filter_map(|l| l.trim().parse::<u32>().ok()).max();
    assert_eq!(most, Some(1), "processes of one agent at the same time");
    let transcript = std::fs::read_to_string(root.join(".nib/agents/t/transcript.jsonl")).unwrap();
    for round in 0..5 {
        for i in 0..4 {
            assert!(transcript.contains(&format!("MSG-{round}-{i}")), "MSG-{round}-{i} kept");
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}
