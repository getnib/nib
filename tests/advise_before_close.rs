#![cfg(unix)]
//! The before_close reminder of an advisor plan must not cost the answer, and must not loop.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::process::{Command, Output};

/// One test at a time: a script being written while another test forks is "Text file busy".
static SERIAL: Mutex<()> = Mutex::new(());

/// An agent `t` with a before_close condition and a model that gives `replies` in turn (the last
/// one again and again). Returns the run and the number of model calls.
fn run(tag: &str, state_is_a_folder: bool, args: &[&str], replies: &[&str]) -> (Output, usize) {
    let root: PathBuf = std::env::temp_dir().join(format!("nib-close-it-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join(".nib/agents/t");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("advise.json"),
        r#"{"plan":"p","conditions":[{"id":"before_close","text":"before closing"}]}"#,
    )
    .unwrap();
    if state_is_a_folder {
        std::fs::create_dir_all(dir.join("advise_state.json")).unwrap(); // cannot be written
    }
    for (i, r) in replies.iter().enumerate() {
        std::fs::write(
            root.join(format!("r{}", i + 1)),
            format!(r#"{{"choices":[{{"finish_reason":"stop","message":{{"role":"assistant","content":"{r}"}}}}],"usage":{{}}}}"#),
        )
        .unwrap();
    }
    let model = root.join("model");
    std::fs::write(
        &model,
        format!("#!/bin/sh\ncat >/dev/null; cd {}; echo x >> calls; n=$(($(wc -l < calls))); [ -f r$n ] || n={}; cat r$n\n", root.display(), replies.len()),
    )
    .unwrap();
    std::fs::set_permissions(&model, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
    c.args(["-n", "t"]).args(args).arg("what is the answer?").current_dir(&root);
    for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_WAKE_FIRE"] {
        c.env_remove(k);
    }
    c.env("HOME", &root).env("NIB_ROOT", &root).env("NIB_WAKE_BIN", "/bin/true");
    c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", &model);
    let out = c.output().unwrap();
    let calls = std::fs::read_to_string(root.join("calls")).unwrap_or_default().lines().count();
    let _ = std::fs::remove_dir_all(&root);
    (out, calls)
}

#[test]
fn one_shot_answer_is_printed_after_the_reminder() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (out, calls) = run("print", false, &["-p"], &["The answer is 42.", "Noted, nothing to add."]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(calls, 2, "the reminder is given once");
    assert!(text.contains("The answer is 42."), "stdout: {text}");
}

#[test]
fn the_last_allowed_turn_still_delivers_its_answer() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (out, _) = run("maxturns", false, &["max_turns=1"], &["The answer is 42.\\n\\nnext wake: none (reason: finished)"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("42"), "{:?} {text}", out.status);
}

#[test]
fn a_state_file_that_cannot_be_written_does_not_loop() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (out, calls) = run("nowrite", true, &["max_turns=12"], &["The answer is 42.\\n\\nnext wake: none (reason: finished)"]);
    assert!(calls <= 2, "{calls} paid model calls");
    assert!(out.status.success());
}
