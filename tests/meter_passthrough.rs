#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("nib-meter-it-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn fake_helper(dir: &std::path::Path, args_file: &std::path::Path) -> std::path::PathBuf {
    let helper = dir.join("nib-meter");
    std::fs::write(
        &helper,
        format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\nexit 2\n", args_file.display()),
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    helper
}

#[test]
fn help_lists_nib_meter() {
    let out = Command::new(env!("CARGO_BIN_EXE_nib")).arg("--help").output().unwrap();
    assert!(out.status.success(), "--help exited {:?}", out.status);
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("nib meter [--json] [--strict]"), "help missing nib meter usage:\n{help}");
    assert!(help.contains("delegates to nib-meter on PATH"), "help missing nib-meter delegation note");
}

#[test]
fn meter_dispatch_forwards_args_and_exit_code() {
    let dir = temp_dir("dispatch");
    let args_file = dir.join("args.txt");
    fake_helper(&dir, &args_file);
    let path = format!("{}:/usr/bin:/bin", dir.display());
    let out = Command::new(env!("CARGO_BIN_EXE_nib"))
        .args(["meter", "--json", "--strict", "show"])
        .env("PATH", &path)
        .env("NIB_ROOT", &dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "exit code must pass through; stderr: {}", String::from_utf8_lossy(&out.stderr));
    let got = std::fs::read_to_string(&args_file).unwrap_or_default();
    assert_eq!(got, "--json\n--strict\nshow\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn meter_missing_helper_is_nonzero_with_clear_message() {
    let dir = temp_dir("missing");
    let out = Command::new(env!("CARGO_BIN_EXE_nib"))
        .arg("meter")
        .env("PATH", &dir)
        .env("NIB_ROOT", &dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(127));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("nib-meter not runnable"), "stderr missing clear message: {err}");
    assert!(err.contains("install the nib-meter shim"), "stderr missing install hint: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}
