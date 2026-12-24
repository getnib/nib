#![cfg(unix)]
//! A conversation goes only to a server somebody has named for its agent. Two servers on this machine
//! write down what they get; nothing else can be reached, so a request elsewhere shows as an error.
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Server {
    url: String,
    got: Arc<Mutex<Vec<String>>>,
    answer: Arc<Mutex<Option<String>>>,
}

impl Server {
    /// Answers "ok"; a last message `RUN<<command>>` becomes a tool call once.
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (got, answer) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(None::<String>)));
        let (g, a) = (got.clone(), answer.clone());
        std::thread::spawn(move || {
            for mut c in listener.incoming().flatten() {
                let (mut raw, mut buf) = (Vec::new(), [0u8; 65536]);
                let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                loop {
                    let n = c.read(&mut buf).unwrap_or(0);
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let done = text.split_once("\r\n\r\n").is_some_and(|(h, b)| {
                        let len = h.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()));
                        b.len() >= len.unwrap_or(0)
                    });
                    if done || n == 0 {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&raw).to_string();
                let body: Value = text.split_once("\r\n\r\n").and_then(|(_, b)| serde_json::from_str(b).ok()).unwrap_or(Value::Null);
                g.lock().unwrap().push(text);
                let last = body["messages"].as_array().and_then(|m| m.last()).cloned().unwrap_or(Value::Null);
                let run = last["content"].as_str().filter(|_| last["role"] == "user").and_then(|t| t.split_once("RUN<<")?.1.split_once(">>").map(|(r, _)| r.to_string()));
                let msg = match run {
                    Some(r) => json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": json!({"command": r}).to_string()}}]}),
                    None => json!({"role": "assistant", "content": "ok\n\nnext wake: none (reason: done)"}),
                };
                let ok = json!({"choices": [{"finish_reason": "stop", "message": msg}], "usage": {"prompt_tokens": 9, "completion_tokens": 9}}).to_string();
                let head = a.lock().unwrap().clone().unwrap_or_else(|| "200 OK".into());
                let _ = write!(c, "HTTP/1.1 {head}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{ok}", ok.len());
            }
        });
        Server { url, got, answer }
    }
    /// How many requests held `text` since the last look.
    fn took(&self, text: &str) -> usize {
        std::mem::take(&mut *self.got.lock().unwrap()).iter().filter(|r| r.contains(text)).count()
    }
}

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Home {
    fn new(tag: &str) -> Self {
        let d = std::env::temp_dir().join(format!("nib-server-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join(".nib")).unwrap();
        Home(d.canonicalize().unwrap())
    }
    fn nib(&self, env: &[(&str, &str)], args: &[&str]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
        c.env_clear().env("PATH", std::env::var("PATH").unwrap()).env("HOME", &self.0).env("NIB_ROOT", &self.0);
        c.env("NIB_OWNERS_FILE", "/nonexistent").env("NIB_AGENT_HOMES_FILE", "/nonexistent");
        // Whatever is not on this machine ends here.
        for k in ["https_proxy", "HTTPS_PROXY", "ALL_PROXY"] {
            c.env(k, "http://127.0.0.1:1");
        }
        c.envs(env.iter().copied()).args(args);
        c.current_dir(&self.0).stdin(Stdio::null()).output().unwrap()
    }
    fn agent(&self, file: &str) -> PathBuf {
        self.0.join(".nib/agents/w").join(file)
    }
    fn config(&self, text: &str) {
        fs::write(self.0.join(".nib/config.json"), text).unwrap();
    }
    /// As a nib up to 0.3.22 leaves an agent: nothing says how it was started.
    fn as_left_by_an_older_nib(&self) {
        for f in ["start.json", "server.json"] {
            let _ = fs::remove_file(self.agent(f));
        }
    }
}

fn said(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn an_old_agent_goes_where_the_shell_says_and_nowhere_else() {
    let (a, h) = (Server::new(), Home::new("old"));
    let shell = [("NIB_API_BASE", a.url.as_str())];
    h.nib(&shell, &["-n", "w", "-m", "m1", "PRIVATE one"]);
    assert_eq!(a.took("PRIVATE one"), 1);
    h.as_left_by_an_older_nib();
    // The way of the README: the server is exported, the model given each time.
    let o = h.nib(&shell, &["-n", "w", "-m", "m1", "PRIVATE two"]);
    assert_eq!((o.status.code(), a.took("PRIVATE two")), (Some(0), 1), "{}", said(&o));

    h.as_left_by_an_older_nib();
    for args in [vec!["-n", "w", "-m", "m1", "PRIVATE three"], vec!["-n", "w", "-m", "gpt-5", "PRIVATE three"]] {
        let o = h.nib(&[("OPENAI_API_KEY", "k")], &args);
        assert_eq!((o.status.code(), a.took("PRIVATE")), (Some(1), 0));
        let e = said(&o);
        assert!(e.contains("would go to https://api.openai.com/v1 (because OPENAI_API_KEY is set)") && e.contains("The message is kept"), "{e}");
        assert!(!h.agent("server.json").exists());
    }
    // Named once, also without the model, it is known from then on, and the kept messages are there.
    let o = h.nib(&[], &["-n", "w", &format!("api_base={}", a.url), "go on"]);
    assert_eq!((o.status.code(), a.took("PRIVATE three")), (Some(0), 1), "{}", said(&o));
    let o = h.nib(&[("OPENAI_API_KEY", "k"), ("NIB_MODEL", "other")], &["-n", "w", "PRIVATE four"]);
    assert_eq!((o.status.code(), a.took("PRIVATE four")), (Some(0), 1), "{}", said(&o));
}

#[test]
fn the_shell_of_another_agent_names_no_server_for_an_old_one_and_a_wake_stays_set() {
    let (a, b, h) = (Server::new(), Server::new(), Home::new("other"));
    h.nib(&[("NIB_API_BASE", &a.url), ("NIB_MODEL", "m1")], &["-n", "w", "PRIVATE one"]);
    h.as_left_by_an_older_nib();
    let o = h.nib(&[("NIB_API_BASE", &b.url), ("NIB_MODEL", "m1"), ("NIB_AGENT", "boss")], &["-n", "w", "PRIVATE two"]);
    assert_eq!((o.status.code(), b.took("PRIVATE")), (Some(1), 0), "{}", said(&o));
    let o = h.nib(&[("NIB_MODEL", "m1"), ("NIB_WAKE_FIRE", "1")], &["-n", "w", "[self-wake] look"]);
    assert!(said(&o).contains("Its wake stays set"), "{}", said(&o));
    assert!(h.agent("wake.json").exists());
    // Refused at its last try: set anew, not counted as used up.
    let wake = |tries: u64| {
        let mut w: Value = serde_json::from_str(&fs::read_to_string(h.agent("wake.json")).unwrap()).unwrap();
        w["tries"] = json!(tries);
        fs::write(h.agent("wake.json"), w.to_string()).unwrap();
        w
    };
    let before = wake(4);
    h.nib(&[("NIB_MODEL", "m1"), ("NIB_WAKE_FIRE", "1"), ("NIB_WAKE_TOKEN", before["token"].as_str().unwrap())], &["-n", "w", "[self-wake] look"]);
    let after: Value = serde_json::from_str(&fs::read_to_string(h.agent("wake.json")).unwrap()).unwrap();
    assert!(after["tries"].as_u64().unwrap_or(0) == 0 && after["token"] != before["token"], "{after}");
    assert_eq!(after["reason"], "look");
}

#[test]
fn a_foreign_shell_names_nothing_for_the_unnamed_agent() {
    let (a, b, h) = (Server::new(), Server::new(), Home::new("foreign"));
    h.nib(&[("NIB_API_BASE", &a.url), ("NIB_MODEL", "m1")], &["PRIVATE one"]);
    a.took("");
    let b_shell = [("NIB_API_BASE", b.url.as_str()), ("NIB_MODEL", "m1"), ("NIB_API_KEY", "key-of-b")];
    for more in [vec![("NIB_AGENT", "boss")], vec![("NIB_WAKE_FIRE", "1"), ("NIB_WAKE_TOKEN", "t")]] {
        let o = h.nib(&[&b_shell[..], &more].concat(), &["-n", "main", "PRIVATE next"]);
        assert!(!a.got.lock().unwrap().join("").contains("key-of-b"));
        assert_eq!((a.took("PRIVATE next"), b.took("")), (1, 0), "{more:?}: {}", said(&o));
    }
    // Its own shell moves it, and nib says so.
    let o = h.nib(&b_shell, &["PRIVATE moved"]);
    assert_eq!((a.took(""), b.took("PRIVATE moved")), (0, 1));
    assert!(said(&o).contains("moves with its conversation from") && said(&o).contains("because NIB_API_BASE names it"), "{}", said(&o));
}

#[test]
fn only_the_file_an_agent_got_its_server_from_moves_it() {
    let (a, b, h) = (Server::new(), Server::new(), Home::new("files"));
    let home_config = |url: &str| {
        fs::create_dir_all(h.0.join(".config/nib")).unwrap();
        fs::write(h.0.join(".config/nib/config.json"), json!({"api_base": url}).to_string()).unwrap();
    };
    h.config(&json!({"api_base": a.url}).to_string());
    h.nib(&[], &["-n", "w", "-m", "m1", "PRIVATE one"]);
    a.took("");
    home_config(&b.url);
    fs::remove_file(h.0.join(".nib/config.json")).unwrap();
    let o = h.nib(&[], &["-n", "w", "PRIVATE two"]);
    assert_eq!((a.took("PRIVATE two"), b.took("")), (1, 0), "{}", said(&o));
    h.config(&json!({"api_base": b.url}).to_string());
    let o = h.nib(&[], &["-n", "w", "PRIVATE three"]);
    assert_eq!((a.took(""), b.took("PRIVATE three")), (0, 1), "{}", said(&o));
    assert!(said(&o).contains(".nib/config.json names it"), "{}", said(&o));
    let events = fs::read_to_string(h.agent("events.jsonl")).unwrap();
    assert_eq!(events.matches("\"kind\":\"server_moved\"").count(), 1);
    // An empty address, as in `api_base=$UNSET`, names nobody and stays nowhere.
    for _ in 0..2 {
        let o = h.nib(&[], &["-n", "w", "api_base=", "PRIVATE four"]);
        assert_eq!(b.took("PRIVATE four"), 1, "{}", said(&o));
    }
}

#[test]
fn whoever_changed_the_provider_reads_how_the_agent_follows() {
    let (a, h) = (Server::new(), Home::new("follow"));
    h.nib(&[("NIB_API_BASE", &a.url)], &["-n", "w", "-m", "m1", "one"]);
    // As if its first answer had come from Anthropic.
    fs::remove_file(h.agent("start.json")).unwrap();
    let rec = json!({"server": "https://api.anthropic.com/v1", "api_base": "https://api.anthropic.com/v1", "api_format": "anthropic", "api_key_env": "ANTHROPIC_API_KEY"});
    fs::write(h.agent("server.json"), rec.to_string()).unwrap();
    let o = h.nib(&[("OPENAI_API_KEY", "k"), ("NIB_MODEL", "m1")], &["-n", "w", "next"]);
    let e = said(&o);
    assert!(o.status.code() == Some(1) && e.contains("needs ANTHROPIC_API_KEY") && e.contains("nib -n w -m MODEL api_base=https://api.openai.com/v1"), "{e}");
}

#[test]
fn a_refused_message_is_kept_once() {
    let (a, h) = (Server::new(), Home::new("once"));
    h.nib(&[("NIB_API_BASE", &a.url)], &["-n", "w", "-m", "m1", "PRIVATE one"]);
    h.as_left_by_an_older_nib();
    for _ in 0..3 {
        h.nib(&[], &["-n", "w", "PRIVATE again"]);
    }
    assert_eq!(fs::read_to_string(h.agent("transcript.jsonl")).unwrap().matches("PRIVATE again").count(), 1);
}

#[test]
fn an_agent_stays_on_its_server_whatever_happens_to_the_config() {
    for (tag, name) in [("named", vec!["-n", "w"]), ("unnamed", vec![])] {
        let (a, h) = (Server::new(), Home::new(tag));
        let run = |env: &[(&str, &str)], more: &[&str]| h.nib(env, &[&name[..], more].concat());
        h.config(&json!({"api_base": a.url}).to_string());
        run(&[], &["-m", "m1", "PRIVATE one"]);
        assert_eq!(a.took("PRIVATE one"), 1);
        for config in [None, Some("{}")] {
            match config {
                Some(c) => h.config(c),
                None => fs::remove_file(h.0.join(".nib/config.json")).unwrap(),
            }
            // Models that only one provider has: a clear line instead of a request.
            for (key, model) in [("SAIL_API_KEY", "sail/zai-org/GLM-5"), ("OPENCODE_API_KEY", "opencode-go/x")] {
                let o = run(&[(key, "the-key")], &["-m", model, "PRIVATE other"]);
                assert_eq!((o.status.code(), a.took("")), (Some(1), 0), "{tag} {config:?} {model}");
                assert!(said(&o).contains(&format!("model {model} runs at https://")) && said(&o).contains("The message is kept"), "{}", said(&o));
            }
            for (key, model) in [("OPENAI_API_KEY", "m1"), ("ANTHROPIC_API_KEY", "claude-sonnet-5-5"), ("NIB_API_KEY", "m1")] {
                let o = run(&[(key, "the-key")], &["-m", model, "PRIVATE next"]);
                let got = a.got.lock().unwrap().join("");
                assert!(!got.contains("the-key"), "{tag} {config:?} {model}: a key for somebody else");
                assert_eq!(a.took("PRIVATE next"), 1, "{tag} {config:?} {model}: {}", said(&o));
            }
        }
        // A file that cannot be used stops the agent, whatever else is known; the message is kept.
        for config in ["", "[]", "{\"api_base\": 1,}"] {
            h.config(config);
            let o = run(&[("OPENAI_API_KEY", "the-key"), ("NIB_MODEL", "m1")], &["-m", "m1", "PRIVATE damaged"]);
            assert_eq!((o.status.code(), a.took("")), (Some(1), 0), "{tag} {config:?}");
            assert!(said(&o).contains("config.json does not parse (") && said(&o).contains("The message is kept"), "{}", said(&o));
        }
        fs::remove_file(h.0.join(".nib/config.json")).unwrap();
        // So does a missing model.
        let o = run(&[], &["PRIVATE no model"]);
        if tag == "unnamed" {
            assert!(o.status.code() == Some(1) && said(&o).contains("no model set") && said(&o).contains("The message is kept"), "{}", said(&o));
        }
        a.took("");
        // Another server in the config is named by somebody.
        let b = Server::new();
        h.config(&json!({"api_base": b.url}).to_string());
        run(&[], &["-m", "m1", "PRIVATE moved"]);
        let got = b.got.lock().unwrap().join("");
        assert!(got.contains("PRIVATE damaged") && got.contains("PRIVATE other"), "{tag}: kept and read");
        assert_eq!((a.took("PRIVATE"), b.took("PRIVATE moved")), (0, 1), "{tag}");
        h.config("{}");
        run(&[], &["-m", "m1", "PRIVATE stays"]);
        assert_eq!((a.took("PRIVATE"), b.took("PRIVATE stays")), (0, 1), "{tag}");
    }
}

#[test]
fn the_key_of_one_server_does_not_go_to_another() {
    let (a, b) = (Server::new(), Server::new());
    for (tag, name) in [("keyn", vec!["-n", "w"]), ("keyu", vec![])] {
        let h = Home::new(tag);
        let shell = [("NIB_API_BASE", a.url.as_str()), ("NIB_API_KEY", "key-of-a")];
        let to_b = format!("api_base={}", b.url);
        h.nib(&shell, &[&name[..], &["-m", "m1", &to_b, "PRIVATE"]].concat());
        assert!(!b.got.lock().unwrap().join("").contains("key-of-a"), "{tag}");
        assert_eq!((a.took(""), b.took("PRIVATE")), (0, 1), "{tag}");
        // Without a server beside it, the key is for the one on the command line.
        h.nib(&[("NIB_API_KEY", "key-of-b")], &["-p", "-m", "m1", &to_b, "PRIVATE"]);
        assert!(b.got.lock().unwrap().join("").contains("key-of-b"), "{tag}");
        b.took("");
    }
}

#[test]
fn a_redirect_is_not_followed() {
    let (a, b, h) = (Server::new(), Server::new(), Home::new("redirect"));
    for code in [301, 302, 303, 307, 308] {
        *a.answer.lock().unwrap() = Some(format!("{code} Moved\r\nlocation: {}/x", b.url));
        let o = h.nib(&[("NIB_API_BASE", &a.url), ("NIB_API_KEY", "k")], &["-p", "-m", "m1", "PRIVATE"]);
        assert_eq!((a.took("PRIVATE"), b.took("")), (1, 0), "{code}");
        assert!(said(&o).contains("redirects to"), "{code}: {}", said(&o));
    }
}

#[test]
fn a_child_agent_works_with_the_server_of_the_command_line() {
    let (a, h) = (Server::new(), Home::new("child"));
    let nib = env!("CARGO_BIN_EXE_nib");
    let o = h.nib(&[], &["-n", "w", "-m", "m1", &format!("api_base={}", a.url), &format!("RUN<<{nib} -p -m m1 'PRIVATE child'>>")]);
    assert!(a.took("\"content\":\"PRIVATE child\"") >= 1, "{}", said(&o));
}

#[test]
fn a_server_in_providers_txt_gets_its_own_models_also_without_its_key() {
    let (a, h) = (Server::new(), Home::new("providers"));
    fs::create_dir_all(h.0.join(".agents")).unwrap();
    fs::write(h.0.join(".agents/providers.txt"), format!("mylab {} MYLAB_KEY openai\n", a.url)).unwrap();
    for (i, env) in [vec![("MYLAB_KEY", "k")], vec![("MYLAB_KEY", "k"), ("NIB_API_KEY", "other-key")], vec![("OPENAI_API_KEY", "other-key")], vec![]].iter().enumerate() {
        let o = h.nib(env, &["-n", &format!("w{i}"), "-m", "mylab/qwen", "PRIVATE"]);
        assert!(!a.got.lock().unwrap().join("").contains("other-key"), "{env:?}");
        assert_eq!(a.took("PRIVATE"), 1, "{env:?}: {}", said(&o));
    }
    // A server in a config file, written for new work, does not move an agent that never had one from there.
    let b = Server::new();
    h.config(&json!({"api_base": b.url}).to_string());
    for _ in 0..2 {
        let o = h.nib(&[("MYLAB_KEY", "k")], &["-n", "w0", "PRIVATE again"]);
        assert_eq!((a.took("PRIVATE again"), b.took("")), (1, 0), "{}", said(&o));
        assert!(said(&o).contains("stays on its server"), "{}", said(&o));
    }
    h.nib(&[], &["-n", "new", "-m", "m1", "PRIVATE new"]);
    assert_eq!((a.took(""), b.took("PRIVATE new")), (0, 1));
}
