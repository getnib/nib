#![cfg(unix)]

use std::process::{Command, Stdio};

#[cfg(unix)]
#[test]
fn help_and_version_do_not_panic_on_closed_stdout() {
    for flag in ["--help", "--version"] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_nib"))
            .arg(flag)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Close the read end before the child writes: the child's stdout write fails with EPIPE.
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{flag} exited {:?}: {stderr}", out.status);
        assert!(!stderr.contains("panicked"), "{flag} panicked: {stderr}");
    }
}

#[cfg(unix)]
#[test]
fn goal_help_output_does_not_panic_on_closed_stdout() {
    for args in [&["goal", "--help"][..], &["wake", "--help"][..]] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_nib"))
            .args(args)
            .env("NIB_ROOT", std::env::temp_dir())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("panicked"), "{args:?} panicked: {stderr}");
    }
}
