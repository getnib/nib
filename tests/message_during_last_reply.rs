#![cfg(unix)]
//! A message that arrives while the model writes its last reply must be answered.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

#[test]
fn message_during_the_last_model_call_is_answered() {
    let root = std::env::temp_dir().join(format!("nib-lastcall-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".nib")).unwrap();
    let bin = env!("CARGO_BIN_EXE_nib");
    let model = root.join("model");
    // On its first call the model is slow: somebody sends a message before it answers.
    std::fs::write(
        &model,
        format!(
            r#"#!/bin/sh
cd {root}; echo x >> calls; n=$(($(wc -l < calls))); cat > request$n
[ $n = 1 ] && {bin} -n t 'PING: wrong account, stop' 2> ping.log
[ $n = 1 ] && g='\n<!-- GOAL_COMPLETE -->'
printf '%s' '{{"choices":[{{"finish_reason":"stop","message":{{"role":"assistant","content":"reply '$n"$g"'\n\nnext wake: none (reason: finished)"}}}}],"usage":{{}}}}'
"#,
            root = root.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&model, std::fs::Permissions::from_mode(0o755)).unwrap();
    let nib = |args: &[&str]| {
        let mut c = Command::new(bin);
        c.args(args).current_dir(&root);
        for k in ["NIB_STATE_DIR", "NIB_AGENT", "NIB_WAKE_FIRE"] {
            c.env_remove(k);
        }
        c.env("HOME", &root).env("NIB_ROOT", &root).env("NIB_WAKE_BIN", "/bin/true");
        c.env("NIB_MODEL", "mock").env("NIB_MODEL_CMD", &model);
        c.output().unwrap()
    };
    assert!(nib(&["goal", "-n", "t", "--no-ping", "answer question one"]).status.success());
    let out = nib(&["-n", "t", "question one"]);
    let read = |f: &str| std::fs::read_to_string(root.join(f)).unwrap_or_default();
    assert!(read("ping.log").contains("sent to t (running)"), "{}", read("ping.log"));
    let second = read("request2");
    assert!(second.contains("PING: wrong account, stop"), "the model never saw the message");
    assert!(second.find("reply 1") < second.find("PING: wrong"), "after the reply that did not know it");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("reply 1") && text.contains("reply 2"), "both replies are delivered: {text}");
    let transcript = read(".nib/agents/t/transcript.jsonl");
    assert_eq!(transcript.matches("PING: wrong account").count(), 1, "{transcript}");
    // The first reply closed the goal; that counts although the run went on.
    let goal = String::from_utf8_lossy(&nib(&["goal", "-n", "t", "--json"]).stdout).into_owned();
    assert!(goal.contains("\"goalStatus\":\"done\""), "{goal}");
    let _ = std::fs::remove_dir_all(&root);
}
