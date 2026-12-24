//! After a run in the home folder, an agent started in a project below it works in the home folder.
//! nib says so once, and only when it is true for that agent.
#![cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn note(home: &Path, cwd: &str, args: &[&str], root: Option<&Path>) -> usize {
    let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("NIB_") || k == "SAILBOX_ID" || k == "AGENTS_ROOT") {
        c.env_remove(k);
    }
    c.args(args).current_dir(home.join(cwd)).env("HOME", home).env("NIB_OWNERS_FILE", "/nonexistent");
    c.env("NIB_MODEL", "m").env("NIB_MODEL_CMD", home.join("model"));
    if let Some(r) = root {
        c.env("NIB_ROOT", r);
    }
    let out = c.output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    println!("in {cwd}: nib {args:?} said: {said}");
    said.matches("so commands run in").count()
}

#[test]
fn the_note_is_said_once_and_only_when_it_is_true() {
    let home = std::env::temp_dir().join(format!("nib-home-note-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    // `.nib` as after a first run in the home folder; without it a `/tmp/.nib` above would be found.
    for d in [".nib", "shop", "other", "proj/.nib"] {
        fs::create_dir_all(home.join(d)).unwrap();
    }
    let home = home.canonicalize().unwrap();
    let model = home.join("model");
    fs::write(&model, "#!/bin/sh\ncat >/dev/null\necho '{\"choices\":[{\"finish_reason\":\"stop\",\"message\":{\"role\":\"assistant\",\"content\":\"ok\"}}],\"usage\":{}}'\n").unwrap();
    fs::set_permissions(&model, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(note(&home, ".", &["first"], None), 0, "in the home folder itself");
    assert_eq!(note(&home, "shop", &["task"], None), 1, "the unnamed agent");
    assert_eq!(note(&home, "shop", &["-n", "new", "task"], None), 1, "a new named agent works in the home folder too");
    assert_eq!(note(&home, "shop", &["-n", "new", "again"], None), 1, "and so it stays");
    assert_eq!(note(&home, "shop", &["task"], Some(&home)), 0, "NIB_ROOT was chosen on purpose");
    // This one is kept in ~/.nib, but its project is ~/proj, from wherever it is called.
    assert_eq!(note(&home, "proj", &["-n", "own", "task"], None), 0, "an agent with a project of its own");
    assert_eq!(note(&home, "other", &["-n", "own", "again"], None), 0, "called from another folder");
    let _ = fs::remove_dir_all(&home);
}
