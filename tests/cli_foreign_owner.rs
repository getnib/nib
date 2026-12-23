//! Cross-box guard (2026-12-22): `nib -n NAME` never creates or wakes a stray local copy of an
//! agent whose home box is another box. It DELIVERS the message to that box through the ops relay
//! (one request file in .nib/ops/outbox), says so, and has no override env: the old
//! NIB_ALLOW_CROSS_BOX=1 escape hatch was how the duplicate agents were made.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("nib-foreign-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(d.join("bin")).unwrap();
    d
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
        "NIB_EXTERNAL_WAKE_SCHEDULER",
        "NIB_ALLOW_CROSS_BOX",
        "NIB_OWNERS_FILE",
        "NIB_OWNERS_GS",
        "NIB_CROSS_BOX_WAIT_S",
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
        .env("NIB_CROSS_BOX_WAIT_S", "0")
        // Not the users of the box this test runs on.
        .env("NIB_AGENT_HOMES_FILE", root.join("no-agent-homes.json"))
        .env("PATH", root.join("bin"));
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

fn outbox_text(root: &Path) -> String {
    outbox_files(root)
        .iter()
        .map(|p| fs::read_to_string(p).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn delivers_to_owner_box_via_relay_instead_of_creating_a_local_copy() {
    let root = tmpdir("foreign");
    let owners = root.join("owners.json");
    fs::write(&owners, r#"{"staff-ceo": "sb_ade54221-0000-4000-8000-000000000000"}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", &owners)
        .env("NIB_AGENT", "chief-of-staff")
        .args(["-n", "staff-ceo", "hello"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout: {stdout} stderr: {stderr}");
    // queued one ops-relay request for the owner box, never a local copy
    let files = outbox_files(&root);
    assert_eq!(files.len(), 1, "one relay request expected, got {:?}", files);
    let req = outbox_text(&root);
    assert!(req.contains("\"op\":\"ping\""), "req: {req}");
    assert!(req.contains("\"box\":\"sb_ade54221-0000-4000-8000-000000000000\""), "req: {req}");
    assert!(req.contains("\"agent\":\"staff-ceo\""), "req: {req}");
    assert!(req.contains("\"message\":\"hello\""), "req: {req}");
    assert!(req.contains("sb_ade54221-0000-4000-8000-000000000000"), "req: {req}");
    assert!(req.contains("\"parent\":\"chief-of-staff\""), "req: {req}");
    assert!(!root.join(".nib").join("agents").join("staff-ceo").exists(), "no stray local agent dir may be created");
    assert!(stdout.contains("lives on box sb_ade54221-0000-4000-8000-000000000000"), "stdout: {stdout}");
    assert!(stdout.contains("ops relay"), "stdout: {stdout}");
    assert!(!stdout.contains("NIB_ALLOW_CROSS_BOX"), "no override in the message: {stdout}");
    assert!(!stderr.contains("NIB_ALLOW_CROSS_BOX"), "no override in the message: {stderr}");
}

#[test]
fn delivers_instead_of_waking_a_copied_dir_owned_by_another_box() {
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
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stdout: {stdout} stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains("lives on box sb_ade54221"), "stdout: {stdout}");
    assert_eq!(outbox_files(&root).len(), 1, "message must be routed to the owner box");
    assert!(!stray.join("inbox").read_dir().unwrap().any(|e| e.is_ok()), "no message may be delivered locally");
}

#[test]
fn short_and_full_owner_ids_match_same_box() {
    let root = tmpdir("same");
    let owners = root.join("owners.json");
    // Owner written short, this box full: guard must treat them as the same box (it proceeds far
    // enough to fail on missing model config instead of routing the message away).
    fs::write(&owners, r#"{"nib-ceo": "sb_e66752e6"}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", &owners)
        .args(["-n", "nib-ceo", "hello"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("lives on box"), "own-box agent must not be blocked: {err}");
    assert!(outbox_files(&root).is_empty(), "own-box agent must not be routed to the relay");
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
    assert!(err.contains("lives on box sb_ade54221-0000-4000-8000-000000000000"), "stderr: {err}");
    assert!(!err.contains("NIB_ALLOW_CROSS_BOX"), "no override in the message: {err}");
    assert!(!root.join(".nib").join("agents").join("staff-ceo").join("wake.json").exists());
}

#[test]
fn delivers_instead_of_waking_a_foreign_meta_stamp_dir_even_without_owners_map() {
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
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stdout: {stdout} stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains("lives on box sb_ade54221-0000-4000-8000-000000000000"), "stdout: {stdout}");
    assert!(stdout.contains("ops relay"), "stdout: {stdout}");
    assert_eq!(outbox_files(&root).len(), 1, "message must be routed to the meta-stamp owner box");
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
    assert!(!err.contains("lives on box"), "absent owners map must not block: {err}");
    assert!(outbox_files(&root).is_empty());
}

#[test]
fn wrapped_owners_map_is_understood_and_non_gs_owners_gs_env_is_ignored() {
    let root = tmpdir("wrapped");
    let owners = root.join("owners.json");
    fs::write(&owners, r#"{"owners": {"staff-ceo": {"box": "sb_ade54221"}}}"#).unwrap();
    let out = nib_cmd(&root)
        .env("SAILBOX_ID", "sb_e66752e6-1111-4111-8111-111111111111")
        .env("NIB_OWNERS_FILE", &owners)
        .args(["-n", "staff-ceo", "hello"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "stdout: {stdout} stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert!(stdout.contains("lives on box sb_ade54221"), "stdout: {stdout}");
    assert_eq!(outbox_files(&root).len(), 1);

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
    assert!(!err2.contains("lives on box"), "no map => unchanged: {err2}");
    assert!(outbox_files(&root2).is_empty());
}

#[test]
fn allow_cross_box_env_no_longer_bypasses_the_guard() {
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
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stdout: {stdout} stderr: {stderr}");
    assert!(stdout.contains("lives on box sb_ade54221"), "override must not skip the guard: {stdout} {stderr}");
    assert_eq!(outbox_files(&root).len(), 1, "message routed to the owner box");
    assert!(!root.join(".nib").join("agents").join("staff-ceo").exists(), "no stray local copy");
}
