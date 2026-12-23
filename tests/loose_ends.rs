//! Four small faults that nobody owned after 0.3.22.
use std::fs;
#[cfg(any(unix, windows))]
use std::process::{Command, Output};
#[cfg(unix)]
use std::{
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};

const REPO: &str = env!("CARGO_MANIFEST_DIR");

#[cfg(unix)]
struct Home(PathBuf);

#[cfg(unix)]
impl Drop for Home {
    fn drop(&mut self) {
        let _ = self.nib("finished", &["wake", "-n", "a", "--clear"]);
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
impl Home {
    fn new(tag: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("nib-loose-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".nib")).unwrap();
        for (name, line) in [("finished", "none (reason: finished)"), ("build", "in 40m (reason: build)")] {
            fs::write(
                root.join(name),
                format!(r#"{{"choices":[{{"finish_reason":"stop","message":{{"role":"assistant","content":"ok\n\nnext wake: {line}"}}}}],"usage":{{}}}}"#),
            )
            .unwrap();
        }
        let model = root.join("model");
        fs::write(&model, format!("#!/bin/sh\ncat >{0}/request\necho x >>{0}/calls\nsleep ${{SLOW:-0}}\ncat {0}/$SAYS\n", root.display())).unwrap();
        fs::set_permissions(&model, fs::Permissions::from_mode(0o755)).unwrap();
        Home(root)
    }
    /// `nib ARGS`; the model answers with the file `says`.
    fn command(&self, says: &str, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        for (k, _) in std::env::vars() {
            if k.starts_with("NIB_") || k == "SAILBOX_ID" {
                c.env_remove(k);
            }
        }
        c.args(args).current_dir(&self.0).env("HOME", &self.0).env("SAYS", says).stdin(Stdio::null());
        c.env("NIB_ROOT", &self.0).env("NIB_STATE_DIR", self.0.join(".nib")).env("NIB_OWNERS_FILE", "/nonexistent");
        c.env("NIB_MODEL", "m").env("NIB_MODEL_CMD", self.0.join("model"));
        c
    }
    fn nib(&self, says: &str, args: &[&str]) -> Output {
        self.command(says, args).output().unwrap()
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(".nib/agents/a").join(name)
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.file(name)).unwrap_or_default()
    }
    fn calls(&self) -> usize {
        fs::read_to_string(self.0.join("calls")).unwrap_or_default().lines().count()
    }
    fn wait(&self, what: &str, seconds: u64, ok: impl Fn() -> bool) {
        let t = Instant::now();
        while !ok() {
            assert!(t.elapsed() < Duration::from_secs(seconds), "timed out waiting for {what}; events: {}", self.read("events.jsonl"));
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

// 1. An empty transcript.jsonl counted as a new agent, although the last good copy had messages.

#[cfg(unix)]
#[test]
fn an_emptied_transcript_is_not_a_new_agent() {
    let h = Home::new("empty");
    assert!(h.nib("finished", &["-n", "a", "TASK: keep the books"]).status.success());
    assert!(h.nib("finished", &["-n", "a", "second"]).status.success());
    // What `cat new > transcript.jsonl` leaves on a full disk.
    fs::write(h.file("transcript.jsonl"), "").unwrap();
    let o = h.nib("finished", &["-n", "a", "third"]);
    let request = fs::read_to_string(h.0.join("request")).unwrap();
    assert!(request.contains("TASK: keep the books") && request.contains("third"), "the agent lost its memory");
    assert!(String::from_utf8_lossy(&o.stderr).contains("was damaged"), "and nib says what it did");
    // Without a last good copy, and with both files gone, there is nothing to bring back.
    for keep_empty in [true, false] {
        let _ = fs::remove_file(h.file("transcript.last_good.jsonl"));
        fs::write(h.file("transcript.jsonl"), "").unwrap();
        if !keep_empty {
            fs::remove_file(h.file("transcript.jsonl")).unwrap();
        }
        assert!(h.nib("finished", &["-n", "a", "fresh start"]).status.success());
        assert!(!fs::read_to_string(h.0.join("request")).unwrap().contains("TASK: keep"));
    }
}

// 2. install.ps1 replaced the old nib before it knew whether the new one runs here.

#[test]
fn install_ps1_tries_the_new_binary_before_it_replaces_the_old_one() {
    let text = fs::read_to_string(format!("{REPO}/install.ps1")).unwrap();
    let tried = text.find("--version").expect("runs the new binary");
    let replaced = text.find(" $dest -Force").expect("puts it in place");
    assert!(tried < replaced, "the old nib is gone before the new one was tried");
}

/// The same with a real run. Only on CI: the script adds its folder to the user's PATH.
#[cfg(windows)]
#[test]
fn install_ps1_keeps_the_old_nib_when_the_new_one_cannot_run() {
    if std::env::var_os("CI").is_none() {
        return;
    }
    let root = std::env::temp_dir().join(format!("nib-ps1-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (rel, dest) = (root.join("rel"), root.join("dest"));
    fs::create_dir_all(&rel).unwrap();
    fs::create_dir_all(&dest).unwrap();
    let old = fs::read(env!("CARGO_BIN_EXE_nib")).unwrap();
    let install = |new: &[u8]| -> Output {
        fs::write(dest.join("nib.exe"), &old).unwrap();
        fs::write(rel.join("nib.exe"), new).unwrap();
        // A function goes before a cmdlet of the same name: the release comes from the folder.
        let run = format!(
            "$r='{}'; $z='nib-x86_64-pc-windows-msvc.zip'; Compress-Archive -Force -Path \"$r\\nib.exe\" -DestinationPath \"$r\\$z\"; \
             ((Get-FileHash \"$r\\$z\" -Algorithm SHA256).Hash + '  ' + $z) | Set-Content \"$r\\SHA256SUMS.txt\"; \
             function Invoke-WebRequest {{ param($Uri, $OutFile, [switch]$UseBasicParsing) Copy-Item (Join-Path '{}' ($Uri -split '/')[-1]) $OutFile }}; \
             & '{REPO}\\install.ps1'",
            rel.display(),
            rel.display()
        );
        Command::new("powershell")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &run])
            .env("NIB_INSTALL_DIR", &dest)
            .env("PROCESSOR_ARCHITECTURE", "AMD64")
            .env_remove("NIB_VERSION")
            // Set by a newer PowerShell around this test, it hides the older one's own cmdlets.
            .env_remove("PSModulePath")
            .output()
            .unwrap()
    };
    let bad = install(b"not a program");
    let said = String::from_utf8_lossy(&bad.stderr).replace(['\r', '\n'], "");
    assert!(!bad.status.success() && said.contains("does not run on this system"), "{said}");
    assert!(fs::read(dest.join("nib.exe")).unwrap() == old, "the old nib was replaced");
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 1, "nothing left behind");
    let good = install(&old);
    assert!(good.status.success(), "{}", String::from_utf8_lossy(&good.stderr));
    let _ = fs::remove_dir_all(&root);
}

// 3. `kill <pid>`, the documented way to stop an agent, did not last: the reaper resumed it.

#[cfg(unix)]
#[test]
fn an_agent_stopped_as_documented_stays_stopped() {
    let help = Command::new(env!("CARGO_BIN_EXE_nib")).arg("--help").output().unwrap();
    let help = String::from_utf8_lossy(&help.stdout).to_string();
    let how = help.split("Stop an agent with: ").nth(1).unwrap().split(". ").next().unwrap().to_string();
    assert!(how.contains("<pid>"), "{how}");
    let h = Home::new("stop");
    let mut run = h.command("finished", &["-n", "a", "long work"]).env("SLOW", "30").stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    h.wait("the model call", 20, || h.calls() == 1);
    // The pid from the registry, as documented: `run` only waits for the agent.
    let rows = fs::read_to_string(h.0.join(".nib/agents.jsonl")).unwrap();
    let row: serde_json::Value = serde_json::from_str(rows.lines().next().unwrap()).unwrap();
    let pid = row["pid"].as_u64().filter(|p| *p > 1).unwrap();
    assert!(Command::new("sh").args(["-c", &how.replace("<pid>", &pid.to_string())]).status().unwrap().success());
    let t = Instant::now();
    while run.try_wait().unwrap().is_none() {
        assert!(t.elapsed() < Duration::from_secs(10), "still running after `{how}`");
        std::thread::sleep(Duration::from_millis(50));
    }
    // Any later nib command runs the reaper.
    h.nib("finished", &["__reap"]);
    assert!(!h.file("wake.json").exists(), "the reaper brings it back: {}", h.read("wake.json"));
    assert!(fs::read_to_string(h.0.join(".nib/agents.jsonl")).unwrap().contains(r#""status":"stopped""#));
    for doc in ["docs/CLI.md", "docs/CONCEPTS.md", "docs/context-and-swarms.md", "docs/TROUBLESHOOTING.md"] {
        assert!(fs::read_to_string(format!("{REPO}/{doc}")).unwrap().contains(&how), "{doc} names another way than --help ({how})");
    }
}

// 4. An agent whose next wake could not be stored (full disk) rested for good.

#[cfg(unix)]
#[test]
fn a_wake_that_could_not_be_stored_is_stored_later() {
    let h = Home::new("late");
    assert!(h.nib("finished", &["-n", "a", "first"]).status.success());
    // A folder in the place of the lock file: like a full disk, no wake can be set until it is gone.
    let _ = fs::remove_file(h.file("wake.lock"));
    fs::create_dir(h.file("wake.lock")).unwrap();
    let o = h.nib("build", &["-n", "a", "second"]);
    assert!(String::from_utf8_lossy(&o.stderr).contains("cannot lock"), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!h.file("wake.json").exists());
    fs::remove_dir(h.file("wake.lock")).unwrap();
    h.wait("the wake", 40, || h.read("wake.json").contains("build"));
}

#[cfg(unix)]
#[test]
fn a_wake_stored_later_does_not_replace_a_newer_decision() {
    let h = Home::new("newer");
    assert!(h.nib("finished", &["-n", "a", "first"]).status.success());
    let _ = fs::remove_file(h.file("wake.lock"));
    fs::create_dir(h.file("wake.lock")).unwrap();
    h.nib("build", &["-n", "a", "second"]);
    fs::remove_dir(h.file("wake.lock")).unwrap();
    // Before the next try the agent runs again and says it is finished.
    assert!(h.nib("finished", &["-n", "a", "third"]).status.success());
    std::thread::sleep(Duration::from_secs(25));
    assert!(!h.file("wake.json").exists(), "an old wake came back: {}", h.read("wake.json"));
}
