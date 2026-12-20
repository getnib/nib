use std::fs;
use std::process::Command;

fn tmpdir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("nib-foreign-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("bin")).unwrap();
    d
}

fn nib_cmd(root: &std::path::Path) -> Command {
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
        "NIB_EXTERNAL_WAKE_SCHEDULER",
        "NIB_ALLOW_CROSS_BOX",
        "NIB_OWNERS_FILE",
        "SAILBOX_ID",
        "NIB_BOX_ID",
    ] {
        cmd.env_remove(key);
    }
    cmd.current_dir(root)
        .env("HOME", root)
        .env("NIB_ROOT", root)
        .env("NIB_STATE_DIR", root.join(".nib"))
        .env("NIB_REQUIRE_WAKE_DECISION", "0")
        .env("PATH", root.join("bin"));
    cmd
}

#[test]
fn refuses_to_create_agent_owned_by_another_box() {
    let root = tmpdir("foreign");
    let owners = root.join("owners.json");
    fs::write(&owners, r#"{"staff-ceo": "sb_ade54221-0000-4000-8000-000000000000"}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", &owners)
        .args(["-n", "staff-ceo", "hello"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("owned by box sb_ade54221-0000-4000-8000-000000000000"), "stderr: {err}");
    assert!(err.contains("NIB_ALLOW_CROSS_BOX=1"), "stderr: {err}");
    assert!(!root.join(".nib").join("agents").join("staff-ceo").exists(), "no stray local agent dir may be created");
}

#[test]
fn refuses_to_wake_copied_dir_owned_by_another_box() {
    let root = tmpdir("copied");
    let stray = root.join(".nib").join("agents").join("staff-ceo");
    fs::create_dir_all(stray.join("inbox")).unwrap();
    let owners = root.join("owners.json");
    fs::write(&owners, r#"{"staff-ceo": "sb_ade54221"}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", &owners)
        .args(["-n", "staff-ceo", "hello"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("owned by box sb_ade54221"), "stderr: {err}");
    assert!(!stray.join("inbox").read_dir().unwrap().any(|e| e.is_ok()), "no message may be delivered locally");
}

#[test]
fn short_and_full_owner_ids_match_same_box() {
    let root = tmpdir("same");
    let owners = root.join("owners.json");
    // Owner written short, this box full: guard must treat them as the same box and not die with
    // the foreign-owner error (it proceeds far enough to fail on missing model config instead).
    fs::write(&owners, r#"{"nib-ceo": "sb_e66752e6"}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", &owners)
        .args(["-n", "nib-ceo", "hello"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("owned by box"), "own-box agent must not be blocked: {err}");
}

#[test]
fn refuses_to_arm_wake_for_agent_owned_by_another_box() {
    let root = tmpdir("wake");
    let owners = root.join("owners.json");
    fs::write(&owners, r#"{"staff-ceo": "sb_ade54221-0000-4000-8000-000000000000"}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", &owners)
        .args(["wake", "-n", "staff-ceo", "--in", "15m", "--reason", "x"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("owned by box sb_ade54221-0000-4000-8000-000000000000"), "stderr: {err}");
    assert!(!root.join(".nib").join("agents").join("staff-ceo").join("wake.json").exists());
}

#[test]
fn refuses_to_wake_copied_dir_with_foreign_meta_stamp_even_without_owners_map() {
    let root = tmpdir("metastamp");
    let stray = root.join(".nib").join("agents").join("staff-ceo");
    fs::create_dir_all(stray.join("inbox")).unwrap();
    fs::write(stray.join("meta.json"), r#"{"box": "sb_ade54221-0000-4000-8000-000000000000"}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", root.join("absent-owners.json"))
        .args(["-n", "staff-ceo", "hello"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("meta.json records box sb_ade54221-0000-4000-8000-000000000000"), "stderr: {err}");
    assert!(err.contains("NIB_ALLOW_CROSS_BOX=1"), "stderr: {err}");
    assert!(!stray.join("inbox").read_dir().unwrap().any(|e| e.is_ok()), "no message may be delivered locally");
}

#[test]
fn same_box_meta_stamp_is_not_refused() {
    let root = tmpdir("metasame");
    let dir = root.join(".nib").join("agents").join("nib-ceo");
    fs::create_dir_all(dir.join("inbox")).unwrap();
    fs::write(dir.join("meta.json"), r#"{"box": "sb_e66752e6"}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", root.join("absent-owners.json"))
        .args(["-n", "nib-ceo", "hello"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("meta.json records box"), "own-box stamp must not be blocked: {err}");
    assert!(!err.contains("owned by box"), "absent owners map must not block: {err}");
}

#[test]
fn wrapped_owners_map_and_non_gs_owners_gs_env_behave() {
    let root = tmpdir("wrapped");
    let owners = root.join("owners.json");
    fs::write(&owners, r#"{"owners": {"staff-ceo": {"box": "sb_ade54221"}}}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", &owners)
        .args(["-n", "staff-ceo", "hello"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "stderr: {err}");
    assert!(err.contains("owned by box sb_ade54221"), "stderr: {err}");

    // Missing file + a non-gs NIB_OWNERS_GS: never fetched, guard stays off (unchanged behaviour).
    let root2 = tmpdir("nogs");
    let out2 = nib_cmd(&root2)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", root2.join("absent.json"))
        .env("NIB_OWNERS_GS", "http://127.0.0.1:9/owners.json")
        .args(["-n", "staff-ceo", "hello"])
        .output()
        .unwrap();
    let err2 = String::from_utf8_lossy(&out2.stderr);
    assert!(!err2.contains("owned by box"), "no map => unchanged: {err2}");
}

#[test]
fn allow_cross_box_override_skips_the_guard() {
    let root = tmpdir("override");
    let owners = root.join("owners.json");
    fs::write(&owners, r#"{"staff-ceo": "sb_ade54221-0000-4000-8000-000000000000"}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", &owners)
        .env("NIB_ALLOW_CROSS_BOX", "1")
        .args(["-n", "staff-ceo", "hello"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("owned by box"), "override skips guard: {err}");
}
