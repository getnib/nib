#![cfg(target_os = "linux")]
//! nib is updated while an agent waits for its wake and the waiting program is a nib up to 0.3.22.
//! That program removes the wake and then starts nib by the name Linux gives a replaced file,
//! "/path/nib (deleted)". It is old code, so only the new nib and install.sh can help it.
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

/// One test at a time: a program being written while another test forks is "Text file busy".
static SERIAL: Mutex<()> = Mutex::new(());

struct Home {
    dir: PathBuf,
    _one: MutexGuard<'static, ()>,
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Home {
    /// Agent `w` rests after one turn. bin/nib is the old program: a shell, because an old nib does
    /// the same as `old_timer` below.
    fn new(tag: &str) -> Self {
        let one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("nib-oldwake-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".nib")).unwrap();
        fs::create_dir_all(dir.join("bin")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let h = Home { dir, _one: one };
        let model = h.dir.join("model");
        fs::write(
            &model,
            "#!/bin/sh\ncat >/dev/null\nprintf '%s' '{\"choices\":[{\"finish_reason\":\"stop\",\"message\":{\"role\":\"assistant\",\"content\":\"ok\\n\\nnext wake: none (reason: finished)\"}}],\"usage\":{}}'\n",
        )
        .unwrap();
        fs::set_permissions(&model, fs::Permissions::from_mode(0o755)).unwrap();
        h.put("/bin/sh");
        h.run(env!("CARGO_BIN_EXE_nib"), &["-n", "w", "first"]);
        assert_eq!(h.starts("w"), 1);
        h
    }
    /// As install.sh, cargo and package managers do it: the new file beside the old one, then renamed.
    fn put(&self, program: &str) {
        let new = self.dir.join("bin/.new");
        fs::copy(program, &new).unwrap();
        fs::rename(new, self.dir.join("bin/nib")).unwrap();
    }
    fn env(&self, c: &mut Command) {
        for (k, _) in std::env::vars() {
            if k.starts_with("NIB_") || k == "AGENTS_ROOT" || k == "SAILBOX_ID" {
                c.env_remove(k);
            }
        }
        c.current_dir(&self.dir).env("HOME", &self.dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        c.env("NIB_ROOT", &self.dir).env("NIB_STATE_DIR", self.dir.join(".nib")).env("NIB_OWNERS_FILE", "/nonexistent");
        c.env("NIB_MODEL", "m").env("NIB_MODEL_CMD", self.dir.join("model"));
    }
    fn run(&self, nib: &str, args: &[&str]) {
        let mut c = Command::new(nib);
        self.env(&mut c);
        assert!(c.args(args).status().unwrap().success(), "nib {args:?}");
    }
    fn new_nib(&self, args: &[&str]) {
        self.run(self.dir.join("bin/nib").to_str().unwrap(), args);
    }
    /// The old program waits for the file `due`, then does what 0.3.15 to 0.3.22 do at that moment.
    fn old_timer(&self) -> Child {
        let mut c = Command::new(self.dir.join("bin/nib"));
        self.env(&mut c);
        c.arg("-c").arg(
            "while [ ! -e due ]; do sleep 0.05; done\n\
             echo \"{\\\"t\\\":$(date +%s%3N),\\\"kind\\\":\\\"wake_fire\\\",\\\"reason\\\":\\\"go on\\\",\\\"token\\\":\\\"x\\\"}\" >>.nib/agents/w/events.jsonl\n\
             \"$(readlink /proc/$$/exe)\" -n w '[self-wake] go on' >>.nib/agents/w/out/nib.log 2>/dev/null",
        );
        c.spawn().unwrap()
    }
    fn due(&self, mut timer: Child) {
        fs::write(self.dir.join("due"), "").unwrap();
        timer.wait().unwrap();
    }
    fn starts(&self, name: &str) -> usize {
        let f = self.dir.join(".nib/agents").join(name).join("events.jsonl");
        let text = fs::read_to_string(f).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|e| e["kind"] == "start").count()
    }
    fn link(&self) -> bool {
        self.dir.join("bin/nib (deleted)").symlink_metadata().is_ok()
    }
    /// The wake of `w` was used up `ago` seconds ago.
    fn fired(&self, ago: u64, extra: Value) {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64;
        let mut e = json!({"t": now - ago * 1000, "kind": "wake_fire", "reason": "go on", "token": "x"});
        e.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let f = self.dir.join(".nib/agents/w/events.jsonl");
        let text = fs::read_to_string(&f).unwrap();
        fs::write(f, format!("{text}{e}\n")).unwrap();
        let _ = fs::remove_file(self.dir.join(".nib/agents/w/out/nib.log"));
    }
    /// Starts of `w` a while after a message to another agent.
    fn after_another_call(&self) -> usize {
        self.new_nib(&["-n", "other", "hello"]);
        std::thread::sleep(Duration::from_secs(3));
        self.starts("w")
    }
}

#[test]
fn any_call_of_the_new_nib_saves_the_wakes_that_still_wait() {
    for call in [&["--version"][..], &["-n", "other", "hello"], &["__reap"]] {
        let h = Home::new("call");
        let timer = h.old_timer();
        h.put(env!("CARGO_BIN_EXE_nib"));
        h.new_nib(call);
        h.due(timer);
        assert_eq!(h.starts("w"), 2, "after nib {call:?}");
        h.new_nib(&["--version"]);
        assert!(!h.link(), "the link stays although nobody needs it");
    }
}

#[test]
fn install_sh_saves_them_by_itself() {
    let h = Home::new("install");
    let timer = h.old_timer();
    let (rel, fake) = (h.dir.join("rel"), h.dir.join("fake"));
    fs::create_dir_all(&rel).unwrap();
    fs::create_dir_all(&fake).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_nib"), rel.join("nib")).unwrap();
    let pack = "f=nib-$(uname -m)-unknown-linux-gnu.tar.gz; tar czf $f nib && sha256sum $f > SHA256SUMS.txt";
    assert!(Command::new("sh").arg("-c").arg(pack).current_dir(&rel).status().unwrap().success());
    let curl = fake.join("curl"); // curl -fsSL URL -o FILE
    fs::write(&curl, format!("#!/bin/sh\ncp \"{}/${{2##*/}}\" \"$4\"\n", rel.display())).unwrap();
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
    let mut c = Command::new("sh");
    h.env(&mut c);
    c.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/install.sh"));
    c.env("PATH", format!("{}:{}", fake.display(), std::env::var("PATH").unwrap()));
    assert!(c.env("NIB_INSTALL_DIR", h.dir.join("bin")).status().unwrap().success());
    h.due(timer);
    assert_eq!(h.starts("w"), 2);
}

/// `mv` and no call of nib before the wake was due. One test, because the 30 seconds that a start may
/// be on its way have to pass.
#[test]
fn a_wake_used_up_before_the_first_call_is_made_good_once_and_no_other() {
    let h = Home::new("late");
    h.put(env!("CARGO_BIN_EXE_nib"));
    std::thread::sleep(Duration::from_secs(32));
    h.fired(3600, json!({})); // before the update: not ours to repeat
    assert_eq!(h.after_another_call(), 1, "fired before the update");
    h.fired(5, json!({})); // its start may be on its way
    assert_eq!(h.after_another_call(), 1, "fired just now");
    h.fired(31, json!({"try": 4})); // the last try of a new nib
    assert_eq!(h.after_another_call(), 1, "given up by a new nib");
    h.fired(31, json!({}));
    fs::write(h.dir.join(".nib/agents/w/out/nib.log"), "message kept, delivered later\n").unwrap();
    assert_eq!(h.after_another_call(), 1, "taken by a launcher");
    // A launcher that waits for a free seat and says nothing: the old timer lives until it ends.
    h.fired(31, json!({}));
    let mut c = Command::new("/bin/sh");
    c.args(["-c", "sleep 60; :", "nib", "__wake-wait", "--dir"]).arg(h.dir.join(".nib")).args(["-n", "w"]);
    let mut timer = c.spawn().unwrap();
    let starts = h.after_another_call();
    let _ = timer.kill();
    let _ = timer.wait();
    assert_eq!(starts, 1, "a silent launcher is still at work");

    h.fired(31, json!({}));
    let mut calls: Vec<Child> = (0..5)
        .map(|_| {
            let mut c = Command::new(h.dir.join("bin/nib"));
            h.env(&mut c);
            c.arg("__reap").spawn().unwrap()
        })
        .collect();
    calls.iter_mut().for_each(|c| drop(c.wait()));
    let t = Instant::now();
    while h.starts("w") < 2 && t.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(h.after_another_call(), 2, "used up after the update");
}
