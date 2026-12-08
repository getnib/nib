// nib: a minimal agent loop. One tool (bash), a transcript the model can edit,
// a meter line after every turn. State lives in ./.nib/.
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{env, fs, io::Write, process, thread};

const PROMPT: &str = "You are an agent running in nib, a minimal loop: it sends this conversation to you, runs the tool calls you make, and appends the results. Nothing else is decided for you. Reach the goal as fast and as cheaply as you can.

Tool: bash(command, timeout_s?, background?). background=true returns at once with a pid and a log file.

Your context is the file {transcript}. nib rewrites it after every turn. You may edit it to drop or shorten anything; if it changed, your version is what gets sent next.

After each turn nib appends one line: turn, context size, tokens, cost, elapsed time. Other agents and the user can send you messages; they arrive as user messages. `nib --help` lists the commands for starting and messaging other agents. Everything nib stores is under {nibdir}.

When the goal is reached, reply without calling a tool. That reply ends the run, so say what was produced and where.";

const HELP: &str = "nib - a minimal agent loop

  nib <goal>                       run an agent named 'main' in the foreground
  nib run [-n NAME] [-d] <goal|@file> [key=value ...]
                                   -d detaches; key=value overrides settings
  nib ls                           agents: status, turn, cost, minutes
  nib msg <NAME|all> <text>        deliver a message to an agent's inbox
  nib tail <NAME> [N]              last N events of an agent (default 10)
  nib stop <NAME>                  stop an agent
  nib init                         create .nib/ with default settings

Settings: .nib/config.json (then ~/.config/nib/config.json, then NIB_MODEL,
NIB_API_BASE). Instructions: AGENTS.md next to .nib/ is prepended to the goal.
State: .nib/agents/NAME/{transcript.json,events.jsonl,meta.json,inbox/,out/}
Scaffold: run/msg/ls/tail/stop are editable scripts in .nib/bin/ (nib init
writes them); edit them to change how agents start, message and stop. The
agent loop is the kernel, reached as nib _run and called via $NIB_BIN.";

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

fn die(msg: &str) -> ! {
    eprintln!("nib: {msg}");
    process::exit(1)
}

fn write_atomic(path: &Path, data: &str) {
    let tmp = path.with_extension(format!("tmp{}", process::id()));
    if fs::write(&tmp, data).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

fn find_root() -> PathBuf {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if let Ok(r) = env::var("NIB_ROOT") {
        return PathBuf::from(r);
    }
    let mut d = cwd.as_path();
    loop {
        if d.join(".nib").is_dir() {
            return d.to_path_buf();
        }
        match d.parent() {
            Some(p) => d = p,
            None => return cwd,
        }
    }
}

fn defaults() -> Value {
    json!({
        "model": env::var("NIB_MODEL").unwrap_or_default(),
        "api_base": env::var("NIB_API_BASE").unwrap_or_else(|_| "https://api.openai.com/v1".into()),
        "api_key_env": "NIB_API_KEY",
        "context_window": 128000,
        "max_output_tokens": 4096,
        "max_turns": 200,
        "max_cost_usd": 0.0,
        "max_minutes": 0.0,
        "timeout_s": 120,
        "max_timeout_s": 3600,
        "output_max_chars": 20000,
        "price_in_per_m": 0.0,
        "price_out_per_m": 0.0,
        "request_timeout_s": 600
    })
}

fn merge(base: &mut Value, over: &Value) {
    if let (Some(b), Some(o)) = (base.as_object_mut(), over.as_object()) {
        for (k, v) in o {
            b.insert(k.clone(), v.clone());
        }
    }
}

fn load_config(root: &Path, overrides: &[(String, String)]) -> Value {
    let mut c = defaults();
    let mut files = vec![];
    if let Ok(h) = env::var("HOME") {
        files.push(PathBuf::from(h).join(".config/nib/config.json"));
    }
    files.push(root.join(".nib/config.json"));
    for f in files {
        if let Ok(s) = fs::read_to_string(&f) {
            match serde_json::from_str::<Value>(&s) {
                Ok(v) => merge(&mut c, &v),
                Err(e) => eprintln!("nib: ignoring {}: {e}", f.display()),
            }
        }
    }
    for (k, v) in overrides {
        let val = serde_json::from_str::<Value>(v).unwrap_or_else(|_| Value::String(v.clone()));
        c[k.as_str()] = val;
    }
    c
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let half = max / 2;
    let mut a = half;
    while !s.is_char_boundary(a) {
        a -= 1;
    }
    let mut b = s.len() - half;
    while !s.is_char_boundary(b) {
        b += 1;
    }
    format!("{}\n[... {} bytes cut by nib ...]\n{}", &s[..a], b - a, &s[b..])
}

/// Pull a bash command out of a tool call the model wrote as text.
fn text_call(content: &str) -> Option<String> {
    let i = content.find("<parameter=command")? + "<parameter=command".len();
    let rest = &content[i..];
    let rest = rest.strip_prefix('>').unwrap_or(rest);
    let end = rest.find("</parameter>").or_else(|| rest.find("</function>")).unwrap_or(rest.len());
    let cmd = rest[..end].trim();
    if cmd.is_empty() { None } else { Some(cmd.to_string()) }
}

struct Agent {
    dir: PathBuf,
    cfg: Value,
    msgs: Vec<Value>,
    last_written: String,
    turn: u64,
    tok_in: u64,
    tok_out: u64,
    empties: u64,
    ctx: u64,
    cost: f64,
    start: Instant,
    bg: u64,
    quiet: bool,
}

impl Agent {
    fn event(&self, kind: &str, mut data: Value) {
        data["t"] = json!(now_ms() as u64);
        data["kind"] = json!(kind);
        data["turn"] = json!(self.turn);
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(self.dir.join("events.jsonl")) {
            let _ = writeln!(f, "{data}");
        }
    }

    fn save(&mut self, status: &str) {
        let s = serde_json::to_string_pretty(&self.msgs).unwrap_or_default();
        write_atomic(&self.dir.join("transcript.json"), &s);
        self.last_written = s;
        let meta = json!({
            "status": status, "turn": self.turn, "tok_in": self.tok_in, "tok_out": self.tok_out,
            "ctx": self.ctx, "cost_usd": self.cost, "elapsed_s": self.start.elapsed().as_secs(),
            "model": self.cfg["model"], "pid": process::id(), "updated_ms": now_ms() as u64
        });
        write_atomic(&self.dir.join("meta.json"), &meta.to_string());
    }

    // Adopt the transcript if something other than nib changed it.
    fn reload_if_edited(&mut self) {
        let Ok(s) = fs::read_to_string(self.dir.join("transcript.json")) else { return };
        if s == self.last_written {
            return;
        }
        match serde_json::from_str::<Vec<Value>>(&s) {
            Ok(v) if !v.is_empty() => {
                self.event("transcript_edited", json!({"before": self.msgs.len(), "after": v.len()}));
                self.msgs = v;
            }
            _ => {
                self.event("transcript_edit_rejected", json!({}));
                self.msgs.push(json!({"role": "user", "content": "[nib] Your edit of the transcript was not a valid JSON list of messages and was ignored."}));
            }
        }
    }

    // Only the owning loop appends to its transcript; senders drop files here.
    fn drain_inbox(&mut self) {
        let inbox = self.dir.join("inbox");
        let Ok(rd) = fs::read_dir(&inbox) else { return };
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "msg").unwrap_or(false))
            .collect();
        files.sort();
        let done = inbox.join("delivered");
        for f in files {
            let Ok(text) = fs::read_to_string(&f) else { continue };
            let _ = fs::create_dir_all(&done);
            if fs::rename(&f, done.join(f.file_name().unwrap())).is_err() {
                continue;
            }
            self.event("message", json!({"text": text}));
            self.msgs.push(json!({"role": "user", "content": text}));
        }
    }

    fn meter(&self) -> String {
        let k = |n: u64| if n >= 1000 { format!("{:.1}k", n as f64 / 1000.0) } else { n.to_string() };
        format!(
            "[turn {} | ctx {}/{} | tok {} in {} out | ${:.4} | {}s]",
            self.turn,
            k(self.ctx),
            k(self.cfg["context_window"].as_u64().unwrap_or(0)),
            k(self.tok_in),
            k(self.tok_out),
            self.cost,
            self.start.elapsed().as_secs()
        )
    }

    fn bash(&mut self, args: &Value) -> String {
        let Some(cmd) = args["command"].as_str() else {
            return "error: bash needs a string 'command'".into();
        };
        let max_t = self.cfg["max_timeout_s"].as_u64().unwrap_or(3600);
        let t = args["timeout_s"].as_u64().or(self.cfg["timeout_s"].as_u64()).unwrap_or(120).min(max_t).max(1);
        let background = args["background"].as_bool().unwrap_or(false);
        self.bg += 1;
        let out_path = self.dir.join("out").join(format!("{}-{}.log", self.turn, self.bg));
        let Ok(out) = fs::File::create(&out_path) else {
            return "error: cannot create output file".into();
        };
        let Ok(err) = out.try_clone() else {
            return "error: cannot create output file".into();
        };
        // "shell" setting: argv prefix that receives the command, e.g. a docker exec wrapper.
        let sh: Vec<String> = self.cfg["shell"].as_array().map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        let sh = if sh.is_empty() { vec!["bash".to_string(), "-c".to_string()] } else { sh };
        let mut c = Command::new(&sh[0]);
        c.args(&sh[1..]).arg(cmd).stdin(Stdio::null()).stdout(out).stderr(err).process_group(0);
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(e) => return format!("error: cannot start bash: {e}"),
        };
        let pid = child.id() as i32;
        if background {
            thread::spawn(move || {
                let _ = child.wait();
            });
            return format!("started in background: pid {pid}, output in {}", out_path.display());
        }
        let deadline = Instant::now() + Duration::from_secs(t);
        let mut nap = 2u64;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) => {}
                Err(_) => break None,
            }
            if Instant::now() >= deadline {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                let _ = child.wait();
                break None;
            }
            thread::sleep(Duration::from_millis(nap));
            nap = (nap * 2).min(50);
        };
        let raw = fs::read(&out_path).unwrap_or_default();
        let text = String::from_utf8_lossy(&raw);
        let max = self.cfg["output_max_chars"].as_u64().unwrap_or(20000) as usize;
        let mut res = truncate(&text, max);
        if raw.len() > max {
            res.push_str(&format!("\n[full output: {}]", out_path.display()));
        } else {
            let _ = fs::remove_file(&out_path);
        }
        match status {
            Some(st) if st.success() => {}
            Some(st) => res.push_str(&format!("\n[exit {}]", st.code().unwrap_or(-1))),
            None => res.push_str(&format!("\n[killed after {t}s timeout; use a larger timeout_s (max {max_t}) or background=true]")),
        }
        res
    }

    fn call_model(&mut self) -> Result<Value, String> {
        let body = json!({
            "model": self.cfg["model"],
            "messages": self.msgs,
            "max_tokens": self.cfg["max_output_tokens"],
            "tools": [{"type": "function", "function": {
                "name": "bash",
                "description": "Run a bash command. Returns stdout and stderr.",
                "parameters": {"type": "object", "properties": {
                    "command": {"type": "string"},
                    "timeout_s": {"type": "integer", "description": "seconds before the command is killed"},
                    "background": {"type": "boolean", "description": "return at once; output goes to a log file"}
                }, "required": ["command"]}
            }}]
        });
        let url = format!("{}/chat/completions", self.cfg["api_base"].as_str().unwrap_or("").trim_end_matches('/'));
        let key = env::var(self.cfg["api_key_env"].as_str().unwrap_or("NIB_API_KEY")).unwrap_or_default();
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(self.cfg["request_timeout_s"].as_u64().unwrap_or(600)))
            .build();
        let mut last = String::new();
        // A rate limit (429) clears on the provider's clock, not ours: wait far longer
        // for it (30s doubling to 5 min, 10 tries) than for a transient error.
        let mut limited = false;
        let mut attempt = 0u64;
        loop {
            if attempt >= if limited { 10 } else { 4 } {
                break;
            }
            if attempt > 0 {
                let s = if limited { (30 * 2u64.pow(attempt.min(4) as u32 - 1)).min(300) } else { 2u64.pow(attempt as u32) };
                thread::sleep(Duration::from_secs(s));
            }
            let mut req = agent.post(&url);
            if !key.is_empty() {
                req = req.set("Authorization", &format!("Bearer {key}"));
            }
            match req.send_json(&body) {
                Ok(r) => match r.into_json::<Value>() {
                    Ok(v) => return Ok(v),
                    Err(e) => last = format!("bad response body: {e}"),
                },
                Err(ureq::Error::Status(code, r)) => {
                    let t = r.into_string().unwrap_or_default();
                    last = format!("HTTP {code}: {}", truncate(&t, 600));
                    limited = code == 429;
                    if code < 500 && code != 429 && code != 408 {
                        break;
                    }
                }
                Err(e) => last = format!("{e}"),
            }
            self.event("model_error", json!({"attempt": attempt, "error": last}));
            attempt += 1;
        }
        Err(last)
    }

    fn run(&mut self) -> i32 {
        let max_turns = self.cfg["max_turns"].as_u64().unwrap_or(200);
        let max_cost = self.cfg["max_cost_usd"].as_f64().unwrap_or(0.0);
        let max_min = self.cfg["max_minutes"].as_f64().unwrap_or(0.0);
        let pin = self.cfg["price_in_per_m"].as_f64().unwrap_or(0.0) / 1e6;
        let pout = self.cfg["price_out_per_m"].as_f64().unwrap_or(0.0) / 1e6;
        self.save("running");
        loop {
            self.reload_if_edited();
            self.drain_inbox();
            let over = if self.turn >= max_turns {
                Some("max_turns")
            } else if max_cost > 0.0 && self.cost >= max_cost {
                Some("max_cost_usd")
            } else if max_min > 0.0 && self.start.elapsed().as_secs_f64() / 60.0 >= max_min {
                Some("max_minutes")
            } else {
                None
            };
            if let Some(why) = over {
                self.event("stop", json!({"reason": why}));
                self.save("limit");
                eprintln!("nib: stopped at {why} {}", self.meter());
                return 2;
            }
            self.turn += 1;
            let resp = match self.call_model() {
                Ok(v) => v,
                Err(e) => {
                    self.event("stop", json!({"reason": "model_error", "error": e}));
                    self.save("error");
                    eprintln!("nib: model call failed: {e}");
                    return 1;
                }
            };
            let u = &resp["usage"];
            let (pi, po) = (u["prompt_tokens"].as_u64().unwrap_or(0), u["completion_tokens"].as_u64().unwrap_or(0));
            self.tok_in += pi;
            self.tok_out += po;
            self.ctx = pi + po;
            self.cost += pi as f64 * pin + po as f64 * pout;
            let finish = resp["choices"][0]["finish_reason"].as_str().unwrap_or("").to_string();
            let m = &resp["choices"][0]["message"];
            let content = m["content"].as_str().unwrap_or("").to_string();
            let mut calls = m["tool_calls"].as_array().cloned().unwrap_or_default();
            // Some small models write the tool call as text. Recover the command, or say nothing ran.
            let textual = calls.is_empty() && (content.contains("<function=") || content.contains("tool_call>"));
            if textual {
                if let Some(cmd) = text_call(&content) {
                    let args = json!({"command": cmd}).to_string();
                    calls.push(json!({"id": format!("text-{}", self.turn), "type": "function",
                        "function": {"name": "bash", "arguments": args}}));
                }
            }
            let mut am = json!({"role": "assistant", "content": content});
            if !calls.is_empty() {
                am["tool_calls"] = json!(calls);
            }
            self.msgs.push(am);
            self.event("assistant", json!({"content": content, "calls": calls.len(), "in": pi, "out": po}));
            if calls.is_empty() && textual {
                self.msgs.push(json!({"role": "user", "content":
                    "Your last reply wrote a tool call as text, so nothing ran. Call the bash tool, or reply in plain text if the goal is reached."}));
                continue;
            }
            // A reply cut off at the output-token limit is NOT a finished answer: the model ran
            // out of budget mid-thought (common for reasoning models whose hidden reasoning fills
            // the whole budget, leaving no content or tool call). Keep going instead of ending.
            if calls.is_empty() && finish == "length" {
                self.event("truncated", json!({"finish_reason": finish}));
                self.msgs.push(json!({"role": "user", "content":
                    "Your previous reply was cut off at the output token limit before you finished. Be concise: make the next bash tool call now, or reply in plain text only if the goal is reached."}));
                continue;
            }
            // An empty reply (no text, no tool call) is a provider hiccup, not an answer.
            if calls.is_empty() && content.trim().is_empty() && self.empties < 6 {
                self.empties += 1;
                self.event("empty_reply", json!({"n": self.empties}));
                self.msgs.pop();
                thread::sleep(Duration::from_secs(10 * self.empties));
                continue;
            }
            self.empties = 0;
            if calls.is_empty() {
                self.event("stop", json!({"reason": "done"}));
                self.save("done");
                println!("{content}");
                eprintln!("nib: done {}", self.meter());
                return 0;
            }
            let n = calls.len();
            for (i, call) in calls.iter().enumerate() {
                let f = &call["function"];
                let args = match &f["arguments"] {
                    Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
                    v => v.clone(),
                };
                let t0 = Instant::now();
                let mut out = if f["name"].as_str() != Some("bash") {
                    format!("error: unknown tool {}; the only tool is bash", f["name"])
                } else if args.is_null() {
                    "error: arguments were not valid JSON".to_string()
                } else {
                    if !self.quiet {
                        eprintln!("$ {}", truncate(args["command"].as_str().unwrap_or(""), 300));
                    }
                    self.bash(&args)
                };
                self.event("tool", json!({"command": args["command"], "ms": t0.elapsed().as_millis() as u64, "bytes": out.len()}));
                if i + 1 == n {
                    out.push('\n');
                    out.push_str(&self.meter());
                }
                self.msgs.push(json!({"role": "tool", "tool_call_id": call["id"], "content": out}));
            }
            if !self.quiet {
                eprintln!("{}", self.meter());
            }
            self.save("running");
        }
    }
}

fn agents_dir(root: &Path) -> PathBuf {
    root.join(".nib/agents")
}

fn alive(pid: i64) -> bool {
    pid > 0 && unsafe { libc::kill(pid as i32, 0) } == 0
}

fn read_meta(dir: &Path) -> Value {
    fs::read_to_string(dir.join("meta.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

fn agent_names(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(agents_dir(root))
        .map(|rd| rd.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

// The scaffold: the multi-agent layer lives as editable scripts in .nib/bin/,
// so an agent can read and rewrite how it starts, messages and stops peers.
// The irreducible agent loop stays in the binary, reached as `nib _run` etc.;
// scripts call it through $NIB_BIN. A script is only a default: edit freely.
const SCAFFOLD: &[(&str, &str)] = &[
    (
        "run",
        "#!/bin/sh\n# nib scaffold: start an agent; -d detaches, -n NAME names it.\n# The agent loop is the kernel: \"$NIB_BIN\" _run. Edit this to change how\n# peers are spawned (resources, wrappers, bookkeeping) without touching it.\nexec \"$NIB_BIN\" _run \"$@\"\n",
    ),
    (
        "msg",
        "#!/bin/sh\n# nib scaffold: deliver a message to an agent's inbox by atomic rename.\n# usage: msg <NAME|all> <text...>   Edit to change routing or framing.\nset -e\nto=$1; shift\nfrom=${NIB_AGENT:-user}\ntext=\"[message from $from] $*\"\ndeliver() {\n  d=\"$NIB_ROOT/.nib/agents/$1/inbox\"\n  [ -d \"$d\" ] || { echo \"nib: no agent $1\" >&2; return; }\n  stem=\"$(date +%s%N)-$$\"\n  printf '%s' \"$text\" > \"$d/$stem.tmp\" && mv \"$d/$stem.tmp\" \"$d/$stem.msg\" && echo \"sent to $1\"\n}\nif [ \"$to\" = all ]; then\n  for a in \"$NIB_ROOT\"/.nib/agents/*/; do\n    n=$(basename \"$a\"); [ \"$n\" = \"$from\" ] || deliver \"$n\"\n  done\nelse\n  deliver \"$to\"\nfi\n",
    ),
    (
        "tail",
        "#!/bin/sh\n# nib scaffold: last N events of an agent (default 10). Edit freely.\nn=${2:-10}\ntail -n \"$n\" \"$NIB_ROOT/.nib/agents/$1/events.jsonl\"\n",
    ),
    (
        "ls",
        "#!/bin/sh\n# nib scaffold: list agents. Delegates formatting to the kernel; edit to\n# change columns or add your own status rollup.\nexec \"$NIB_BIN\" _ls \"$@\"\n",
    ),
    (
        "stop",
        "#!/bin/sh\n# nib scaffold: stop an agent. Kernel handles pid + status; edit to add\n# draining or a graceful handoff before the kill.\nexec \"$NIB_BIN\" _stop \"$@\"\n",
    ),
];

fn write_scaffold(root: &Path) {
    let bin = root.join(".nib/bin");
    if fs::create_dir_all(&bin).is_err() {
        return;
    }
    for (name, body) in SCAFFOLD {
        let p = bin.join(name);
        if p.exists() {
            continue; // never clobber an agent's edits
        }
        if fs::write(&p, body).is_ok() {
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
        }
    }
}

/// If .nib/bin/<cmd> is an executable file, run it instead of the built-in and
/// return its exit code. $NIB_BIN points at the real binary so the script can
/// call the kernel (_run, _ls, ...). None means fall back to the built-in.
fn bin_dispatch(root: &Path, cmd: &str, args: &[String]) -> Option<i32> {
    let script = root.join(".nib/bin").join(cmd);
    let meta = fs::metadata(&script).ok()?;
    if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
        return None;
    }
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("nib"));
    let mut c = Command::new(&script);
    c.args(args).env("NIB_BIN", &exe).env("NIB_ROOT", root);
    if let Some(bindir) = exe.parent() {
        c.env("PATH", format!("{}:{}", bindir.display(), env::var("PATH").unwrap_or_default()));
    }
    Some(c.status().ok()?.code().unwrap_or(1))
}

fn cmd_init(root: &Path) {
    let d = root.join(".nib");
    fs::create_dir_all(d.join("agents")).unwrap_or_else(|e| die(&format!("cannot create .nib: {e}")));
    let c = d.join("config.json");
    if !c.exists() {
        let _ = fs::write(&c, serde_json::to_string_pretty(&defaults()).unwrap());
    }
    write_scaffold(root);
    println!("{}", d.display());
}

fn cmd_run(root: &Path, args: &[String]) -> i32 {
    let (mut name, mut detach, mut goal, mut over) = ("main".to_string(), false, None::<String>, vec![]);
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-n" && i + 1 < args.len() {
            name = args[i + 1].clone();
            i += 1;
        } else if a == "-d" {
            detach = true;
        } else if goal.is_none() {
            goal = Some(a.clone());
        } else if let Some((k, v)) = a.split_once('=') {
            over.push((k.to_string(), v.to_string()));
        } else {
            die(&format!("unexpected argument: {a}"));
        }
        i += 1;
    }
    let goal = goal.unwrap_or_else(|| die("run needs a goal"));
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        die("bad agent name");
    }
    let dir = agents_dir(root).join(&name);
    if alive(read_meta(&dir)["pid"].as_i64().unwrap_or(0)) && read_meta(&dir)["status"] == "running" {
        die(&format!("agent {name} is already running; use nib msg {name} <text>"));
    }
    fs::create_dir_all(dir.join("inbox")).and_then(|_| fs::create_dir_all(dir.join("out"))).unwrap_or_else(|e| die(&format!("cannot create agent dir: {e}")));
    if detach {
        let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("nib"));
        let log = fs::File::create(dir.join("run.log")).unwrap_or_else(|e| die(&format!("{e}")));
        let mut c = Command::new(exe);
        c.arg("_run").arg("-n").arg(&name).arg(&goal);
        for (k, v) in &over {
            c.arg(format!("{k}={v}"));
        }
        c.env("NIB_ROOT", root).env("NIB_QUIET", "1").stdin(Stdio::null()).stderr(log.try_clone().unwrap()).stdout(log);
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let ch = c.spawn().unwrap_or_else(|e| die(&format!("cannot start: {e}")));
        println!("{name} started, pid {}, folder {}", ch.id(), dir.display());
        return 0;
    }
    let cfg = load_config(root, &over);
    if cfg["model"].as_str().unwrap_or("").is_empty() {
        die("no model set: put \"model\" in .nib/config.json or set NIB_MODEL");
    }
    let goal_text = match goal.strip_prefix('@') {
        Some(p) => fs::read_to_string(p).unwrap_or_else(|e| die(&format!("cannot read {p}: {e}"))),
        None => goal,
    };
    let tpath = dir.join("transcript.json");
    let mut msgs: Vec<Value> = fs::read_to_string(&tpath).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    if msgs.is_empty() {
        let custom = fs::read_to_string(root.join(".nib/prompt.md")).ok();
        let sys = custom.as_deref().unwrap_or(PROMPT).replace("{transcript}", &tpath.to_string_lossy()).replace("{nibdir}", &root.join(".nib").to_string_lossy());
        let mut first = String::new();
        if let Ok(a) = fs::read_to_string(root.join("AGENTS.md")) {
            first.push_str(a.trim());
            first.push_str("\n\n");
        }
        // With a custom shell the commands run somewhere else, so the host path would mislead.
        if cfg["shell"].as_array().map_or(true, |a| a.is_empty()) {
            first.push_str(&format!("You are agent \"{name}\". Working directory: {}\n\nGoal: {}", root.display(), goal_text.trim()));
        } else {
            first.push_str(&format!("You are agent \"{name}\".\n\nGoal: {}", goal_text.trim()));
        }
        msgs.push(json!({"role": "system", "content": sys}));
        msgs.push(json!({"role": "user", "content": first}));
    } else {
        msgs.push(json!({"role": "user", "content": goal_text}));
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(bin) = exe.parent() {
            env::set_var("PATH", format!("{}:{}", bin.display(), env::var("PATH").unwrap_or_default()));
        }
    }
    env::set_var("NIB_ROOT", root);
    env::set_var("NIB_AGENT", &name);
    let _ = env::set_current_dir(root);
    let mut a = Agent {
        dir,
        cfg,
        msgs,
        last_written: String::new(),
        turn: 0,
        tok_in: 0,
        tok_out: 0,
        empties: 0,
        ctx: 0,
        cost: 0.0,
        start: Instant::now(),
        bg: 0,
        quiet: env::var("NIB_QUIET").is_ok(),
    };
    a.event("start", json!({"model": a.cfg["model"], "goal": truncate(&goal_text, 2000)}));
    a.run()
}

fn cmd_ls(root: &Path) {
    println!("{:<16} {:<8} {:>5} {:>9} {:>7}", "NAME", "STATUS", "TURN", "COST", "MIN");
    for n in agent_names(root) {
        let m = read_meta(&agents_dir(root).join(&n));
        let mut st = m["status"].as_str().unwrap_or("new").to_string();
        if st == "running" && !alive(m["pid"].as_i64().unwrap_or(0)) {
            st = "dead".into();
        }
        println!(
            "{:<16} {:<8} {:>5} {:>9} {:>7.1}",
            n,
            st,
            m["turn"].as_u64().unwrap_or(0),
            format!("${:.4}", m["cost_usd"].as_f64().unwrap_or(0.0)),
            m["elapsed_s"].as_f64().unwrap_or(0.0) / 60.0
        );
    }
}

fn cmd_msg(root: &Path, args: &[String]) {
    if args.len() < 2 {
        die("usage: nib msg <NAME|all> <text>");
    }
    let from = env::var("NIB_AGENT").unwrap_or_else(|_| "user".into());
    let text = format!("[message from {from}] {}", args[1..].join(" "));
    let targets: Vec<String> = if args[0] == "all" {
        agent_names(root).into_iter().filter(|n| *n != from).collect()
    } else {
        vec![args[0].clone()]
    };
    for t in targets {
        let inbox = agents_dir(root).join(&t).join("inbox");
        if !inbox.is_dir() {
            eprintln!("nib: no agent {t}");
            continue;
        }
        let stem = format!("{:020}-{}", now_ms(), process::id());
        let tmp = inbox.join(format!("{stem}.tmp"));
        if fs::write(&tmp, &text).and_then(|_| fs::rename(&tmp, inbox.join(format!("{stem}.msg")))).is_ok() {
            println!("sent to {t}");
        }
    }
}

fn cmd_tail(root: &Path, args: &[String]) {
    let name = args.first().unwrap_or_else(|| die("usage: nib tail <NAME> [N]"));
    let n: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(10);
    let s = fs::read_to_string(agents_dir(root).join(name).join("events.jsonl")).unwrap_or_else(|_| die("no such agent"));
    let lines: Vec<&str> = s.lines().collect();
    for l in &lines[lines.len().saturating_sub(n)..] {
        println!("{}", truncate(l, 400));
    }
}

fn cmd_stop(root: &Path, args: &[String]) {
    let name = args.first().unwrap_or_else(|| die("usage: nib stop <NAME>"));
    let dir = agents_dir(root).join(name);
    let mut m = read_meta(&dir);
    let pid = m["pid"].as_i64().unwrap_or(0);
    if alive(pid) && m["status"] == "running" {
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        m["status"] = json!("stopped");
        write_atomic(&dir.join("meta.json"), &m.to_string());
        println!("stopped {name}");
    } else {
        println!("{name} is not running");
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let root = find_root();
    let code = match args.first().map(|s| s.as_str()) {
        None | Some("-h") | Some("--help") | Some("help") => {
            println!("{HELP}");
            0
        }
        Some("-V") | Some("--version") => {
            println!("nib {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("init") => {
            cmd_init(&root);
            0
        }
        // Reserved kernel commands: always built-in, never dispatched to
        // .nib/bin/, so scaffold scripts can call back without recursing.
        Some("_run") => cmd_run(&root, &args[1..]),
        Some("_ls") => {
            cmd_ls(&root);
            0
        }
        Some("_msg") => {
            cmd_msg(&root, &args[1..]);
            0
        }
        Some("_tail") => {
            cmd_tail(&root, &args[1..]);
            0
        }
        Some("_stop") => {
            cmd_stop(&root, &args[1..]);
            0
        }
        // Scaffold commands: run .nib/bin/<cmd> if present, else the built-in.
        Some(c @ ("run" | "ls" | "msg" | "tail" | "stop")) => {
            if let Some(code) = bin_dispatch(&root, c, &args[1..]) {
                code
            } else {
                match c {
                    "run" => cmd_run(&root, &args[1..]),
                    "ls" => {
                        cmd_ls(&root);
                        0
                    }
                    "msg" => {
                        cmd_msg(&root, &args[1..]);
                        0
                    }
                    "tail" => {
                        cmd_tail(&root, &args[1..]);
                        0
                    }
                    _ => {
                        cmd_stop(&root, &args[1..]);
                        0
                    }
                }
            }
        }
        // Bare goal: `nib "<goal>"` -> the run scaffold, then built-in run.
        Some(_) => bin_dispatch(&root, "run", &args).unwrap_or_else(|| cmd_run(&root, &args)),
    };
    process::exit(code);
}
