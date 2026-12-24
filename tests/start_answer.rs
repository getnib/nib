#![cfg(target_os = "linux")]
//! `nib wake -n NAME --start` says where the next start of an agent leads, and touches nothing.
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Home(PathBuf);
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Home {
    fn new(tag: &str) -> Self {
        let d = std::env::temp_dir().join(format!("nib-startanswer-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join(".nib/agents")).unwrap();
        Home(d.canonicalize().unwrap())
    }
    /// An agent as nib 0.3.15 leaves it: no start.json, no server.json.
    fn old_agent(&self, name: &str, model: &str, basis: &str) {
        let a = self.0.join(".nib/agents").join(name);
        fs::create_dir_all(&a).unwrap();
        fs::write(a.join("meta.json"), format!("{{\"model\":\"{model}\"}}")).unwrap();
        fs::write(a.join("transcript.jsonl"), "{\"role\":\"user\",\"content\":\"PRIVATE\"}\n{\"role\":\"assistant\",\"content\":\"ok\"}\n").unwrap();
        fs::write(a.join("events.jsonl"), format!("{{\"kind\":\"assistant\",\"model\":\"{model}\",\"cost_basis\":\"{basis}\",\"t\":1}}\n")).unwrap();
        // A wake that has long been due and a turn of a dead process: any other call of nib would act on them.
        fs::write(a.join("wake.json"), "{\"wake_at\":\"2026-01-01T00:00:00Z\",\"wake_at_ms\":1767225600000,\"reason\":\"x\",\"token\":\"t\"}").unwrap();
        let row = format!("{{\"name\":\"{name}\",\"status\":\"running\",\"pid\":999999}}\n");
        let reg = self.0.join(".nib/agents.jsonl");
        fs::write(&reg, fs::read_to_string(&reg).unwrap_or_default() + &row).unwrap();
    }
    fn ask(&self, name: &str, env: &[(&str, &str)], more: &[&str]) -> Value {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        c.env_clear().env("HOME", &self.0).env("NIB_ROOT", &self.0).env("PATH", "/usr/bin:/bin").env("NIB_OWNERS_FILE", "/nonexistent");
        c.envs(env.iter().copied()).current_dir(&self.0).stdin(Stdio::null());
        let o = c.args(["wake", "-n", name, "--start"]).args(more).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(d: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            for e in fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push((p.clone(), fs::read(&p).unwrap()));
                }
            }
        }
        let mut out = vec![];
        walk(&self.0, &mut out);
        out.sort();
        out
    }
}

const SAIL: &str = "https://api.sailresearch.com/v1";

#[test]
fn it_names_model_and_server_and_changes_nothing() {
    let h = Home::new("looks");
    h.old_agent("sail", "deepseek-ai/DeepSeek-V4.1-Flash-1214", "sail_flex");
    h.old_agent("local", "m1", "api_list");
    let before = h.files();

    let a = h.ask("sail", &[("SAIL_API_KEY", "SECRET-KEY")], &[]);
    assert_eq!((a["starts"].as_bool(), a["model"].as_str()), (Some(true), Some("deepseek-ai/DeepSeek-V4.1-Flash-1214")), "{a}");
    assert_eq!((a["server"].as_str(), a["server_on_record"].as_str(), a["key_env"].as_str()), (Some(SAIL), Some(SAIL), Some("SAIL_API_KEY")), "{a}");
    assert_eq!(a["key_is_set"], true);
    assert!(!a.to_string().contains("SECRET-KEY"));

    // Nobody names the server of the other one: not started, and it says where it would have gone.
    let a = h.ask("local", &[("OPENAI_API_KEY", "k"), ("NIB_MODEL", "m1")], &[]);
    assert_eq!((a["starts"].as_bool(), a["server"].as_str()), (Some(false), Some("https://api.openai.com/v1")), "{a}");
    // The old version would have gone there.
    let a = h.ask("local", &[("OPENAI_API_KEY", "k"), ("NIB_MODEL", "m1")], &["--shell"]);
    assert_eq!((a["starts"].as_bool(), a["server"].as_str()), (Some(true), Some("https://api.openai.com/v1")), "{a}");
    // The shell names it; a password in the address stays out.
    let env = [("NIB_API_BASE", "http://me:SECRET@local-a:8101/v1"), ("NIB_MODEL", "m1")];
    let a = h.ask("local", &env, &[]);
    assert_eq!((a["starts"].as_bool(), a["server"].as_str()), (Some(true), Some("http://local-a:8101/v1")), "{a}");
    // A program answers instead of a server.
    let a = h.ask("local", &[("NIB_MODEL_CMD", "[\"/bin/model\", \"x\"]"), ("NIB_MODEL", "m1")], &[]);
    assert_eq!((a["starts"].as_bool(), a["server"].is_null(), a["model_cmd"].as_str()), (Some(true), true, Some("/bin/model")), "{a}");

    let after = h.files();
    let differ: Vec<_> = before.iter().filter(|f| !after.contains(f)).chain(after.iter().filter(|f| !before.contains(f))).map(|f| (&f.0, String::from_utf8_lossy(&f.1).chars().take(200).collect::<String>())).collect();
    assert!(differ.is_empty(), "written, changed or removed: {differ:?}");
}
