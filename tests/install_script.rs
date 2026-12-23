//! install.sh must leave a working nib in place when the downloaded one cannot run here.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

fn script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Run install.sh over an installed `nib 0.3.13` with a fake release whose nib is `new_nib`.
fn upgrade(tag: &str, new_nib: &str) -> (Output, String, usize) {
    let root = std::env::temp_dir().join(format!("nib-install-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (rel, bin, dest) = (root.join("rel"), root.join("bin"), root.join("dest"));
    script(&dest.join("nib"), "#!/bin/sh\necho nib 0.3.13\n");
    script(&rel.join("nib"), new_nib);
    let made = Command::new("sh")
        .arg("-c")
        .arg("f=nib-x86_64-unknown-linux-gnu.tar.gz; tar czf $f nib && sha256sum $f > SHA256SUMS.txt")
        .current_dir(&rel)
        .status()
        .unwrap();
    assert!(made.success());
    // curl -fsSL URL -o FILE
    script(
        &bin.join("curl"),
        &format!("#!/bin/sh\ncp \"{}/${{2##*/}}\" \"$4\"\n", rel.display()),
    );
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let out = Command::new("sh")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/install.sh"))
        .env("PATH", path)
        .env("NIB_INSTALL_DIR", &dest)
        .env_remove("NIB_VERSION")
        .output()
        .unwrap();
    let now = Command::new(dest.join("nib")).output().unwrap();
    let left = fs::read_dir(&dest).unwrap().count();
    let _ = fs::remove_dir_all(&root);
    (out, String::from_utf8_lossy(&now.stdout).trim().to_string(), left)
}

#[test]
fn a_binary_that_cannot_run_does_not_replace_the_old_one() {
    let (out, now, left) = upgrade("bad", "#!/bin/sh\necho \"GLIBC_2.39 not found\" >&2\nexit 1\n");
    assert!(!out.status.success());
    assert_eq!((now.as_str(), left), ("nib 0.3.13", 1));
}

#[test]
fn a_binary_that_runs_replaces_the_old_one() {
    let (out, now, left) = upgrade("good", "#!/bin/sh\necho nib 9.9.9\n");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!((now.as_str(), left), ("nib 9.9.9", 1));
}
