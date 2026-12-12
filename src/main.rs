// nib: a minimal agent loop. One tool (bash), a transcript the model can edit,
// a meter line after every turn. State lives in ./.nib/.
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::{io::AsRawHandle, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(windows)]
use std::sync::OnceLock;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    process, thread,
};

static CANCELLED: AtomicBool = AtomicBool::new(false);
static INTERACTIVE_CTRL_C: AtomicBool = AtomicBool::new(false);

fn is_global_cancelled() -> bool {
    CANCELLED.load(Ordering::SeqCst)
}

fn clear_cancelled() {
    CANCELLED.store(false, Ordering::SeqCst);
}

#[cfg(unix)]
extern "C" fn on_sigint(_: libc::c_int) {
    CANCELLED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_sigint_handler() {
    INTERACTIVE_CTRL_C.store(true, Ordering::SeqCst);
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_sigint as *const () as libc::sighandler_t;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
    }
}

#[cfg(windows)]
fn install_sigint_handler() {
    INTERACTIVE_CTRL_C.store(true, Ordering::SeqCst);
    win::install_ctrl_c();
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::ptr;

    pub type Handle = *mut c_void;
    pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    pub const DETACHED_PROCESS: u32 = 0x0000_0008;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const STILL_ACTIVE: u32 = 259;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: Handle,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> Handle;
        fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> i32;
        fn TerminateJobObject(h_job: Handle, u_exit_code: u32) -> i32;
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> Handle;
        fn GetExitCodeProcess(h_process: Handle, lp_exit_code: *mut u32) -> i32;
        fn TerminateProcess(h_process: Handle, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
        fn SetConsoleCtrlHandler(handler: Option<extern "system" fn(u32) -> i32>, add: i32) -> i32;
        fn LockFileEx(
            h_file: Handle,
            dw_flags: u32,
            dw_reserved: u32,
            n_bytes_low: u32,
            n_bytes_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
        fn UnlockFileEx(
            h_file: Handle,
            dw_reserved: u32,
            n_bytes_low: u32,
            n_bytes_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }

    extern "system" fn on_ctrl_c(ctrl_type: u32) -> i32 {
        if ctrl_type == 0 && super::INTERACTIVE_CTRL_C.load(super::Ordering::SeqCst) {
            super::CANCELLED.store(true, super::Ordering::SeqCst);
            return 1;
        }
        0
    }

    pub fn install_ctrl_c() {
        unsafe {
            SetConsoleCtrlHandler(Some(on_ctrl_c), 1);
        }
    }

    pub struct JobGuard(Handle);

    impl Drop for JobGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    pub fn assign_job(process_handle: Handle) -> Option<JobGuard> {
        let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if job.is_null() {
            return None;
        }
        if unsafe { AssignProcessToJobObject(job, process_handle) } == 0 {
            unsafe { CloseHandle(job) };
            return None;
        }
        Some(JobGuard(job))
    }

    pub fn kill_job(job: &JobGuard) {
        if !job.0.is_null() {
            unsafe { TerminateJobObject(job.0, 1) };
        }
    }

    pub fn is_alive(pid: u32) -> bool {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(h, &mut code) } != 0;
        unsafe { CloseHandle(h) };
        ok && code == STILL_ACTIVE
    }

    pub fn terminate(pid: u32) {
        let h = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        if !h.is_null() {
            unsafe { TerminateProcess(h, 1) };
            unsafe { CloseHandle(h) };
        }
    }

    pub fn lock_file(h: Handle) {
        let mut ov: Overlapped = unsafe { std::mem::zeroed() };
        unsafe { LockFileEx(h, LOCKFILE_EXCLUSIVE_LOCK, 0, u32::MAX, u32::MAX, &mut ov) };
    }

    pub fn unlock_file(h: Handle) {
        let mut ov: Overlapped = unsafe { std::mem::zeroed() };
        unsafe { UnlockFileEx(h, 0, u32::MAX, u32::MAX, &mut ov) };
    }
}

fn prepend_path(bindir: &Path) -> String {
    let sep = if cfg!(windows) { ';' } else { ':' };
    match env::var("PATH") {
        Ok(p) if !p.is_empty() => format!("{}{}{}", bindir.display(), sep, p),
        _ => bindir.display().to_string(),
    }
}

fn default_shell() -> Vec<String> {
    #[cfg(unix)]
    {
        vec!["bash".to_string(), "-c".to_string()]
    }
    #[cfg(windows)]
    {
        static HAS_BASH: OnceLock<bool> = OnceLock::new();
        let has_bash = *HAS_BASH.get_or_init(|| {
            Command::new("bash")
                .args(["-c", "exit 0"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        });
        if has_bash {
            vec!["bash".to_string(), "-c".to_string()]
        } else {
            vec!["cmd".to_string(), "/D".to_string(), "/S".to_string(), "/C".to_string()]
        }
    }
}

// `.nib/AGENTS.md`: the intro nib writes into a project for the agents it runs.
const NIB_AGENTS_MD: &str = r#"# nib

You are running in `nib`, a harness with ten primitives and nothing on top. This file is nib's intro. Put your own rules in `AGENTS.md` or in `.nib/agents/<name>/AGENTS.md`.

## Primitives

- **nib**: `nib -n <name> "task" &` starts an agent in the background from bash.
- **Ping**: `nib -n <existing-name> "msg"`. A running agent gets the message before its next model step. A stopped agent wakes and continues from its transcript.
- **Registry**: `.nib/agents.jsonl`, one JSON line per agent: name, pid, parent, task, status, start time and meter path. Status is `running`, `stopped` (finished its turn or was killed; wakes on ping) or `errored`, with a reason. `jq -c . .nib/agents.jsonl` lists the agents. A `running` line with a dead pid means the agent died; treat it as `errored`.
- **Meter**: `.nib/agents/<name>/meta.json`, rewritten after every step: tokens, cost, turn, status, minutes, and context tokens used against the model's limit. Read it before you start or stop an agent.
- **Editable transcript**: `.nib/agents/<name>/transcript.jsonl`, one chat-completions message per line. `nib` reads it again before every model step, so you, another agent or a person can edit it. One editor at a time: `flock .nib/agents/<name>/transcript.lock <command>`, and write with a temp file followed by a rename. `nib` never holds the lock during a model call, so a reply in flight is appended after your edit. To reach an agent now, ping it.
- **AGENTS.md**: rules load from the Agents Standard tiers, then this file, then `.nib/agents/<name>/AGENTS.md`. They reload every step.
- **Skills**: folders with a `SKILL.md`. Names and descriptions are in your system message; read the body when a task needs it.
- **MCP**: servers from `.mcp.json` and `mcp-settings.json`. Their tools sit next to `bash`.
- **Bash tool and model config**: `bash(command, timeout_s?, background?)` is the only built-in tool. `-m` picks the model.
- **ACP**: `nib --acp` lets an editor or an orchestrator drive the agent.

## Concepts

Concepts are files and conventions. None of them is a command.

- **Goal**: when a task states a goal, keep it prioritized in your own transcript, for example as the first user message, and restate it when you compact.
- **Inbox**: `.nib/agents/<name>/inbox/` is a plain folder that every agent can read and write. Nothing in it is injected for you, so check yours when you wake, and ping an agent when it must look now.
- **Idle is stopped**: exit when your turn is done. You cost nothing while stopped, and a ping wakes you with your transcript intact. Do not wait in a loop.
- **Stop**: kill the pid from the registry.
- **Compaction**: watch the meter. When the context nears its limit, take the lock and edit your own transcript to summarise or drop old turns, and keep the goal. If a call overflows the context, `nib` marks the agent `errored` with reason `context_overflow`; another agent or a person edits the transcript and pings it awake.
- **Fork and rewind**: copy files. `cp transcript.jsonl` keeps a point to return to, and `cp -r` of the agent folder forks it.
- **Roles**: an agent's rules live in `.nib/agents/<name>/AGENTS.md`, and team rules in the project `AGENTS.md`. Write a new agent's `AGENTS.md` before you spawn it.
- **Swarms**: start agents with `nib ... &`, read the registry and their meters, and ping them.
- **Budgets**: watch the meters of the agents you started, and stop them by pid.
- **Plugins**: a folder of skills, an `AGENTS.md` and an `mcp.json`.

`.nib/` is a free folder. `nib` owns `agents/` and `agents.jsonl`; add anything else you need.
"#;

const PROMPT: &str = "You are an agent running in nib, a minimal loop: it sends this conversation to you, runs the tool calls you make, and appends the results. Nothing else is decided for you. Reach the goal accurately, efficiently, and completely. Verify your work with real checks before finishing.

Tool: bash(command, timeout_s?, background?). Each call starts a fresh shell in the working directory; default timeout is {timeout_s}s (pass timeout_s up to {max_timeout_s} or background=true for builds, installs, or long runs). background=true returns at once with a pid and a log file.

Your context is the file {transcript}. nib rewrites it after every turn. You may edit it to drop or shorten anything; if it changed, your version is what gets sent next.

After each turn nib appends one line: turn, context size, tokens, cost, elapsed time. Other agents and the user can send you messages; they arrive as user messages. `nib --help` lists the commands for starting and messaging other agents. Everything nib stores is under {nibdir}.

When the goal is reached, reply without calling a tool. That reply ends the run, so say what was produced and where.";

const NO_TOOLS_PROMPT: &str = "You are a helpful assistant. Reply directly in clear plain text. Do not call tools.";

const GOAL_COMPLETE_MARKER: &str = "<!-- GOAL_COMPLETE -->";
const GOAL_CANCELLED_MARKER: &str = "<!-- GOAL_CANCELLED -->";

const HELP: &str = "nib - a minimal agent loop

  nib [-m MODEL] [--fresh]                              start interactive CLI session (in a terminal)
  nib -i [-n NAME] [-m MODEL] [--fresh] [goal] [k=v..]  start interactive CLI session explicitly
  nib -p [-m MODEL] [--fresh] [--no-tools] <goal|@file|-> [k=v..]
                                                        run headless in foreground (reads stdin with '-')
  nib [-m MODEL] [--fresh] [--no-tools] <goal|@file|-> [k=v..]
                                                        run an agent named 'main' in the foreground
  nib run [-n NAME] [-d] [-m MODEL] [--fresh] [--no-tools] <goal|@file> [key=value ...]
                                                        -d detaches; key=value overrides settings
  nib goal [-n NAME] [-m MODEL] [--fresh] [--max-tokens N] <status|pause|resume|clear|objective|@file|->
                                                        run or manage an autonomous multi-pass /goal loop
  nib setup [--non-interactive] [--local|--global] [MODEL]
                                                        detect signed-in CLIs & keys and pick default model
  nib models [--json]                                   list detected subscriptions, providers, and models
  nib acp                                               run Agent Client Protocol JSON-RPC stdio server
  nib edit <NAME> <show|@file|-|--cmd CMD|append ROLE TEXT|compact [KEEP]>
                                                        atomically read or update an agent's transcript
  nib say [-m MODEL] [-f FILE] [-o OUT] <prompt|->      emit a plain-text update via .nib/bin/say
  nib ls                           agents: status, turn, cost, minutes
  nib msg <NAME|all> <text>        deliver a message to an agent's inbox
  nib tail <NAME> [N]              last N events of an agent (default 10)
  nib stop <NAME>                  stop an agent
  nib init                         create .nib/ with default settings
  nib skills                       list skills the agent is told about

Interactive commands: /help /goal /skills /ls /diff /cost /model /msg /clear /exit · !<sh> · \\ multiline
Subscriptions: claude/* (Claude Code CLI), agy/* (Antigravity CLI), codex/* (Codex CLI)
API providers: ANTHROPIC_API_KEY, OPENAI_API_KEY, OPENROUTER_API_KEY,
DEEPSEEK_API_KEY, GEMINI_API_KEY, ZAI_API_KEY, or NIB_API_BASE / model_cmd.
Settings: .nib/config.json (then ~/.config/nib/config.json). Supports
reasoning_effort, prompt_cache, model_cmd. AGENTS.md next to .nib/ is
prepended to the goal.
Skills: .nib/skills/NAME/SKILL.md (then ~/.config/nib/skills/). Only each
skill's name and description line go into the first message; the agent reads
the file with its shell when the work matches. skills=off disables this.
State: .nib/agents/NAME/{transcript.json,events.jsonl,meta.json,inbox/,out/}
Scaffold: run/msg/ls/tail/stop are editable scripts in .nib/bin/ (nib init
writes them); edit them to change how agents start, message and stop. The
agent loop is the kernel, reached as nib _run and called via $NIB_BIN.";

const DEFAULT_API_BASE: &str = "https://api.openai.com/v1";
const DEFAULT_API_KEY_ENV: &str = "NIB_API_KEY";
const PROVIDER_ENVS: &[(&str, &str, &str)] = &[
    ("OPENROUTER_API_KEY", "https://openrouter.ai/api/v1", "openai"),
    ("ANTHROPIC_API_KEY", "https://api.anthropic.com/v1", "anthropic"),
    ("OPENAI_API_KEY", "https://api.openai.com/v1", "openai"),
    ("DEEPSEEK_API_KEY", "https://api.deepseek.com/v1", "openai"),
    (
        "GEMINI_API_KEY",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "openai",
    ),
    ("ZAI_API_KEY", "https://api.z.ai/api/coding/paas/v4", "openai"),
];

const BASH_TOOL_SCHEMA_JSON: &str = r#"{"type":"object","properties":{"content":{"type":"string"},"tool_calls":{"type":"array","items":{"type":"object","properties":{"name":{"type":"string","enum":["bash"]},"command":{"type":"string"},"timeout_s":{"type":"integer"},"background":{"type":"boolean"}},"required":["name","command"],"additionalProperties":false}}},"required":["content","tool_calls"],"additionalProperties":false}"#;

static AGY_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const AGY_BRIDGE_AGENT_MD: &str = "---\nname: nib-bridge\ndescription: Stateless model relay for external tool execution.\ntools:\n  - finish\nmainAgent: true\nsubagent: false\n---\nYou are a stateless model relay with zero built-in workspace, file, or shell tools. Never invoke any native workspace, file, shell, or web tools. Follow the caller's prompt and JSON output schema strictly.\n";

const AGY_PLAIN_AGENT_MD: &str = "---\nname: nib-plain\ndescription: Stateless non-agentic model relay with zero built-in tools.\ntools: []\nmainAgent: true\nsubagent: false\n---\nYou are a stateless non-agentic model relay with zero built-in tools. Respond directly to the user prompt.\n";

const AGY_DENY_SETTINGS_JSON: &str = r#"{"toolPermission":"strict","allowNonWorkspaceAccess":false,"permissions":{"deny":["command(*)","read_file(*)","write_file(*)","read_url(*)","execute_url(*)","mcp(*)"]}}"#;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SubBackend {
    Claude,
    Agy,
    Codex,
}

fn parse_subscription_model(model: &str) -> Option<(SubBackend, String)> {
    let m = model.trim();
    if m.eq_ignore_ascii_case("claude") {
        return Some((SubBackend::Claude, "claude-opus-5-5".into()));
    }
    if let Some(rest) = m.strip_prefix("claude/") {
        return Some((SubBackend::Claude, if rest.is_empty() { "claude-opus-5-5" } else { rest }.to_string()));
    }
    if m.eq_ignore_ascii_case("agy") {
        return Some((SubBackend::Agy, "gemini-4-carbon".into()));
    }
    if let Some(rest) = m.strip_prefix("agy/") {
        return Some((SubBackend::Agy, if rest.is_empty() { "gemini-4-carbon" } else { rest }.to_string()));
    }
    if m.eq_ignore_ascii_case("codex") {
        return Some((SubBackend::Codex, "gpt-6.2-astra".into()));
    }
    if let Some(rest) = m.strip_prefix("codex/") {
        return Some((SubBackend::Codex, if rest.is_empty() { "gpt-6.2-astra" } else { rest }.to_string()));
    }
    None
}

fn normalize_agy_model(model: &str, effort: &str) -> String {
    let eff = match effort.trim().to_ascii_lowercase().as_str() {
        "low" | "medium" | "high" | "xhigh" => effort.trim().to_ascii_lowercase(),
        _ => "high".to_string(),
    };
    match model.trim() {
        m @ ("gemini-4-carbon" | "gemini-4-neon" | "claude-opus-5-5" | "claude-sonnet-5-5") => format!("{m}-{eff}"),
        other => other.to_string(),
    }
}

fn provider_hint_env(model: &str) -> Option<&'static str> {
    let m = model.trim();
    if m.is_empty() || parse_subscription_model(m).is_some() {
        return None;
    }
    if m.contains('/') {
        return Some("OPENROUTER_API_KEY");
    }
    let low = m.to_ascii_lowercase();
    if low.starts_with("claude-") {
        Some("ANTHROPIC_API_KEY")
    } else if low.starts_with("gpt-") || low.starts_with("o1") || low.starts_with("o3") || low.starts_with("o4") {
        Some("OPENAI_API_KEY")
    } else if low.starts_with("gemini-") {
        Some("GEMINI_API_KEY")
    } else if low.starts_with("deepseek-") {
        Some("DEEPSEEK_API_KEY")
    } else if low.starts_with("glm-") {
        Some("ZAI_API_KEY")
    } else {
        None
    }
}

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

struct TranscriptLock(fs::File);

impl TranscriptLock {
    fn acquire(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let f = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(dir.join("transcript.lock"))?;
        #[cfg(unix)]
        unsafe {
            libc::flock(f.as_raw_fd(), libc::LOCK_EX);
        }
        #[cfg(windows)]
        win::lock_file(f.as_raw_handle());
        Ok(Self(f))
    }
}

impl Drop for TranscriptLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
        #[cfg(windows)]
        win::unlock_file(self.0.as_raw_handle());
    }
}

fn validate_transcript_msgs(v: Value) -> Result<Vec<Value>, String> {
    let arr = v.as_array().ok_or_else(|| "transcript must be a non-empty JSON array".to_string())?;
    if arr.is_empty() {
        return Err("transcript array cannot be empty".into());
    }
    for (idx, item) in arr.iter().enumerate() {
        if item["role"].as_str().is_none_or(|r| r.trim().is_empty()) {
            return Err(format!("transcript message {idx} is missing a non-empty 'role'"));
        }
    }
    Ok(arr.clone())
}

fn reconcile_transcript(base: &[Value], local: &[Value], mut disk: Vec<Value>) -> Vec<Value> {
    if local.len() > base.len() {
        disk.extend(local[base.len()..].iter().cloned());
    }
    repair_pairs(&mut disk);
    disk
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

fn env_model_cmd(raw: Option<String>) -> Value {
    let Some(cmd) = raw else {
        return Value::Null;
    };
    let t = cmd.trim();
    if t.is_empty() {
        return Value::Null;
    }
    if t.starts_with('[') {
        serde_json::from_str::<Value>(t).unwrap_or_else(|_| json!([t]))
    } else {
        json!([t])
    }
}

fn parse_model_cmd(val: &Value) -> Option<Vec<String>> {
    match val {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() { None } else { Some(vec![t.to_string()]) }
        }
        Value::Array(arr) => {
            let v: Vec<String> = arr.iter().filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from)).collect();
            if v.is_empty() { None } else { Some(v) }
        }
        _ => None,
    }
}

fn defaults_with(get_env: &dyn Fn(&str) -> Option<String>) -> Value {
    json!({
        "model": get_env("NIB_MODEL").unwrap_or_default(),
        "api_base": get_env("NIB_API_BASE").unwrap_or_else(|| DEFAULT_API_BASE.into()),
        "api_key_env": DEFAULT_API_KEY_ENV,
        "api_format": get_env("NIB_API_FORMAT").unwrap_or_default(),
        "reasoning_effort": get_env("NIB_REASONING_EFFORT").unwrap_or_default(),
        "model_cmd": env_model_cmd(get_env("NIB_MODEL_CMD")),
        "prompt_cache": true,
        "no_tools": false,
        "context_window": 200000,
        "max_output_tokens": 16384,
        "max_turns": 200,
        "goal_max_passes": 20,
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

fn defaults() -> Value {
    defaults_with(&|k| env::var(k).ok())
}

fn merge_config(base: &mut Value, over: &Value, defs: &Value) {
    if let (Some(b), Some(o)) = (base.as_object_mut(), over.as_object()) {
        let is_init_template = defs
            .as_object()
            .is_some_and(|d| o.keys().filter(|k| d.contains_key(*k)).count() >= 12);
        for (k, v) in o {
            if matches!(k.as_str(), "model" | "api_format" | "reasoning_effort")
                && v.as_str() == Some("")
                && b.get(k).and_then(|x| x.as_str()).is_some_and(|s| !s.is_empty())
            {
                continue;
            }
            if k == "model_cmd" && v.is_null() && b.get(k).is_some_and(|x| !x.is_null()) {
                continue;
            }
            if is_init_template && defs.get(k) == Some(v) && b.get(k) != Some(v) {
                continue;
            }
            b.insert(k.clone(), v.clone());
        }
    }
}

/// Auto-detect provider endpoint and wire format from standard API key env vars
/// when explicit NIB_API_BASE / NIB_API_KEY configuration is absent.
fn resolve_provider(cfg: &mut Value, has_env: &dyn Fn(&str) -> bool) {
    let base = cfg["api_base"].as_str().unwrap_or("");
    let key_env = cfg["api_key_env"].as_str().unwrap_or("");
    let model = cfg["model"].as_str().unwrap_or("").to_string();
    if parse_subscription_model(&model).is_some() {
        return;
    }
    if base == DEFAULT_API_BASE
        && key_env == DEFAULT_API_KEY_ENV
        && !has_env("NIB_API_BASE")
        && !has_env(DEFAULT_API_KEY_ENV)
    {
        let mut matched = false;
        if let Some(hint) = provider_hint_env(&model) {
            if has_env(hint) {
                if let Some((env_name, provider_base, fmt)) = PROVIDER_ENVS.iter().find(|(e, _, _)| *e == hint) {
                    cfg["api_base"] = json!(provider_base);
                    cfg["api_key_env"] = json!(env_name);
                    if cfg["api_format"].as_str().unwrap_or("").is_empty() {
                        cfg["api_format"] = json!(fmt);
                    }
                    matched = true;
                }
            }
        }
        if !matched {
            for (env_name, provider_base, fmt) in PROVIDER_ENVS {
                if has_env(env_name) {
                    cfg["api_base"] = json!(provider_base);
                    cfg["api_key_env"] = json!(env_name);
                    if cfg["api_format"].as_str().unwrap_or("").is_empty() {
                        cfg["api_format"] = json!(fmt);
                    }
                    break;
                }
            }
        }
    }
    if cfg["api_format"].as_str().unwrap_or("").is_empty() {
        let resolved_base = cfg["api_base"].as_str().unwrap_or("").to_ascii_lowercase();
        let fmt = if resolved_base.contains("api.anthropic.com") { "anthropic" } else { "openai" };
        cfg["api_format"] = json!(fmt);
    }
}

fn load_config_env(root: &Path, home: Option<&Path>, overrides: &[(String, String)], get_env: &dyn Fn(&str) -> Option<String>) -> Value {
    let defs = defaults_with(&|_| None);
    let mut c = defs.clone();
    let mut files = vec![];
    if let Some(h) = home {
        files.push(h.join(".config/nib/config.json"));
    }
    files.push(root.join(".nib/config.json"));
    for f in files {
        if let Ok(s) = fs::read_to_string(&f) {
            match serde_json::from_str::<Value>(&s) {
                Ok(v) => merge_config(&mut c, &v, &defs),
                Err(e) => eprintln!("nib: ignoring {}: {e}", f.display()),
            }
        }
    }
    for (env_k, cfg_k) in [
        ("NIB_MODEL", "model"),
        ("NIB_API_BASE", "api_base"),
        ("NIB_API_FORMAT", "api_format"),
        ("NIB_REASONING_EFFORT", "reasoning_effort"),
    ] {
        if let Some(val) = get_env(env_k).filter(|s| !s.is_empty()) {
            c[cfg_k] = json!(val);
        }
    }
    let mc = env_model_cmd(get_env("NIB_MODEL_CMD"));
    if !mc.is_null() {
        c["model_cmd"] = mc;
    }
    for (k, v) in overrides {
        let val = serde_json::from_str::<Value>(v).unwrap_or_else(|_| Value::String(v.clone()));
        c[k.as_str()] = val;
    }
    resolve_provider(&mut c, &|k| get_env(k).is_some_and(|v| !v.is_empty()));
    c
}

fn home_dir() -> Option<PathBuf> {
    env::var("HOME").or_else(|_| env::var("USERPROFILE")).ok().map(PathBuf::from)
}

fn load_config(root: &Path, overrides: &[(String, String)]) -> Value {
    let home = home_dir();
    load_config_env(root, home.as_deref(), overrides, &|k| env::var(k).ok().filter(|v| !v.is_empty()))
}

/// Shrink old tool outputs once the context passes 75% of the window. The transcript keeps the
/// goal, every command and the last `keep` messages in full; only stale outputs are cut.
fn elide_old(msgs: &mut [Value], keep: usize) -> usize {
    let end = msgs.len().saturating_sub(keep);
    let mut n = 0;
    for m in msgs.iter_mut().take(end).skip(2) {
        if m["role"].as_str() == Some("assistant") {
            if let Some(obj) = m.as_object_mut() {
                obj.remove("reasoning_content");
                obj.remove("reasoning");
                obj.remove("reasoning_details");
            }
            continue;
        }
        if m["role"].as_str() != Some("tool") {
            continue;
        }
        let c = m["content"].as_str().unwrap_or("");
        if c.len() > 600 {
            m["content"] = json!(format!("{}\n[older output cut to save context; rerun the command if you need it]", truncate(c, 300)));
            n += 1;
        }
    }
    n
}

fn budget_request_timeout(base_s: f64, max_minutes: f64, elapsed_s: f64) -> Option<Duration> {
    if max_minutes <= 0.0 {
        return Some(Duration::from_secs_f64(base_s));
    }
    let remaining = max_minutes * 60.0 - elapsed_s;
    if remaining < 1.0 {
        return None;
    }
    Some(Duration::from_secs_f64(base_s.min(remaining)))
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

fn anthropic_url(api_base: &str) -> String {
    let base = api_base.trim_end_matches('/');
    if base.ends_with("api.anthropic.com") {
        format!("{base}/v1/messages")
    } else {
        format!("{base}/messages")
    }
}

fn push_anthropic_user_block(out: &mut Vec<Value>, block: Value) {
    if let Some(last) = out.last_mut() {
        if last["role"].as_str() == Some("user") {
            if let Some(arr) = last["content"].as_array_mut() {
                arr.push(block);
                return;
            }
        }
    }
    out.push(json!({"role": "user", "content": [block]}));
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ModelStats {
    turns: u64,
    tok_in: u64,
    tok_cached: u64,
    tok_out: u64,
    cost_usd: f64,
}

fn model_price_pair(cfg: &Value, model: &str) -> (f64, f64) {
    if let Some(prices) = cfg["model_prices"].as_object() {
        let pick = |entry: &Value| -> (f64, f64) {
            let pin = entry["in"].as_f64().or_else(|| entry["price_in_per_m"].as_f64()).unwrap_or(0.0);
            let pout = entry["out"].as_f64().or_else(|| entry["price_out_per_m"].as_f64()).unwrap_or(0.0);
            (pin, pout)
        };
        if let Some(v) = prices.get(model) {
            return pick(v);
        }
        if let Some(short) = model.split('/').next_back() {
            if let Some(v) = prices.get(short) {
                return pick(v);
            }
        }
        if let Some(prefix) = model.split('/').next() {
            if let Some(v) = prices.get(prefix) {
                return pick(v);
            }
        }
    }
    (
        cfg["price_in_per_m"].as_f64().unwrap_or(0.0),
        cfg["price_out_per_m"].as_f64().unwrap_or(0.0),
    )
}

fn compute_turn_cost(cfg: &Value, model: &str, usage: &Value, pi: u64, po: u64) -> f64 {
    if let Some(c) = usage["cost_usd"].as_f64().or_else(|| usage["cost"].as_f64()) {
        if c.is_finite() && c >= 0.0 {
            return c;
        }
    }
    let (pin, pout) = model_price_pair(cfg, model);
    (pi as f64) * pin / 1e6 + (po as f64) * pout / 1e6
}

fn sanitize_tool_call_id(raw: &str, idx: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .take(56)
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') && raw == trimmed && raw.len() <= 64 {
        raw.to_string()
    } else if trimmed.is_empty() {
        format!("call_{idx}")
    } else {
        format!("call_{trimmed}_{idx}")
    }
}

fn value_content_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                item.as_str()
                    .map(String::from)
                    .or_else(|| item["text"].as_str().map(String::from))
                    .or_else(|| item["content"].as_str().map(String::from))
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

fn api_base_host(api_base: &str) -> String {
    let s = api_base.trim();
    let after_scheme = s.split_once("://").map(|(_, rest)| rest).unwrap_or(s);
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if let Some(bracketed) = host_port.strip_prefix('[').and_then(|r| r.split(']').next()) {
        bracketed.to_ascii_lowercase()
    } else {
        host_port.split(':').next().unwrap_or("").to_ascii_lowercase()
    }
}

fn host_matches_any(host: &str, domains: &[&str]) -> bool {
    !host.is_empty() && domains.iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Return `(send_reasoning, fill_empty_on_tool_calls)` for the configured OpenAI-compatible target.
fn reasoning_history_policy(cfg: &Value) -> (bool, bool) {
    let host = api_base_host(cfg["api_base"].as_str().unwrap_or(""));
    let raw_model = cfg["model"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    let slug = raw_model
        .rsplit('/')
        .next()
        .unwrap_or("")
        .split('@')
        .next()
        .unwrap_or("");

    let interleaved_host = host_matches_any(
        &host,
        &[
            "deepseek.com",
            "moonshot.ai",
            "moonshot.cn",
            "kimi.ai",
            "kimi.com",
            "bigmodel.cn",
            "z.ai",
            "minimax.io",
            "minimax.cn",
            "minimaxi.com",
            "aliyuncs.com",
            "qwencloud.com",
        ],
    );
    let interleaved_slug = slug.starts_with("deepseek-reasoner")
        || slug.strip_prefix("deepseek-r").is_some_and(|r| r.as_bytes().first().is_some_and(u8::is_ascii_digit))
        || slug.starts_with("deepseek-v3.2")
        || slug.strip_prefix("deepseek-v").is_some_and(|r| matches!(r.as_bytes().first(), Some(b'4'..=b'9')))
        || slug.starts_with("deepseek-flash")
        || slug.strip_prefix("kimi-k").is_some_and(|r| matches!(r.as_bytes().first(), Some(b'2'..=b'9')))
        || slug.strip_prefix("glm-4.").is_some_and(|r| matches!(r.as_bytes().first(), Some(b'5'..=b'9')))
        || slug.strip_prefix("glm-").is_some_and(|r| matches!(r.as_bytes().first(), Some(b'5'..=b'9')))
        || slug.strip_prefix("minimax-m").is_some_and(|r| matches!(r.as_bytes().first(), Some(b'2'..=b'9')))
        || slug.strip_prefix("qwen").is_some_and(|r| matches!(r.as_bytes().first(), Some(b'3'..=b'9')))
        || slug.starts_with("qwq");

    let fill_empty = host_matches_any(
        &host,
        &[
            "deepseek.com",
            "moonshot.ai",
            "moonshot.cn",
            "kimi.ai",
            "kimi.com",
            "bigmodel.cn",
            "z.ai",
        ],
    ) || slug.starts_with("deepseek-reasoner")
        || slug.strip_prefix("deepseek-r").is_some_and(|r| r.as_bytes().first().is_some_and(u8::is_ascii_digit))
        || slug.starts_with("deepseek-v3.2")
        || slug.strip_prefix("deepseek-v").is_some_and(|r| matches!(r.as_bytes().first(), Some(b'4'..=b'9')))
        || slug.starts_with("deepseek-flash")
        || slug.strip_prefix("kimi-k").is_some_and(|r| matches!(r.as_bytes().first(), Some(b'2'..=b'9')))
        || slug.starts_with("glm-");

    let default_send = interleaved_host || interleaved_slug || host_matches_any(&host, &["openrouter.ai"]);
    match &cfg["send_reasoning"] {
        Value::Bool(true) => (true, fill_empty),
        Value::Bool(false) => (false, false),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "on" | "true" | "always" => (true, fill_empty),
            "off" | "false" | "never" => (false, false),
            _ => (default_send, fill_empty),
        },
        _ => (default_send, fill_empty),
    }
}

/// Strip provider-specific fields and ensure tool call IDs are valid across all model APIs.
fn canonicalize_transcript_msgs(msgs: &mut Vec<Value>) {
    canonicalize_transcript_msgs_with(msgs, false);
}

/// Normalize transcript messages and optionally retain assistant `reasoning_content` for interleaved-reasoning models.
fn canonicalize_transcript_msgs_with(msgs: &mut Vec<Value>, keep_reasoning: bool) {
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut seq = 0usize;
    let mut out = Vec::with_capacity(msgs.len());
    for m in msgs.drain(..) {
        let Some(role_raw) = m["role"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let role = role_raw.to_ascii_lowercase();
        let content = value_content_to_string(&m["content"]);
        match role.as_str() {
            "tool" => {
                let raw_id = m["tool_call_id"].as_str().unwrap_or("");
                let mapped_id = if let Some(existing) = id_map.get(raw_id) {
                    existing.clone()
                } else {
                    let s = sanitize_tool_call_id(raw_id, seq);
                    seq += 1;
                    if !raw_id.is_empty() {
                        id_map.insert(raw_id.to_string(), s.clone());
                    }
                    s
                };
                out.push(json!({"role": "tool", "tool_call_id": mapped_id, "content": content}));
            }
            "assistant" => {
                let mut msg = json!({"role": "assistant", "content": content});
                if keep_reasoning {
                    let rc = m["reasoning_content"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| m["reasoning"].as_str().filter(|s| !s.is_empty()));
                    if let Some(r) = rc {
                        msg["reasoning_content"] = json!(r);
                    }
                }
                if let Some(arr) = m["tool_calls"].as_array() {
                    let mut clean_tcs = Vec::new();
                    for tc in arr {
                        let f = if tc["function"].is_object() { &tc["function"] } else { tc };
                        let name = f["name"].as_str().unwrap_or("").trim();
                        if name.is_empty() {
                            continue;
                        }
                        let raw_id = tc["id"].as_str().unwrap_or("");
                        let safe_id = sanitize_tool_call_id(raw_id, seq);
                        seq += 1;
                        if !raw_id.is_empty() {
                            id_map.insert(raw_id.to_string(), safe_id.clone());
                        }
                        let args_str = match &f["arguments"] {
                            Value::String(s) => s.clone(),
                            Value::Null => "{}".into(),
                            v => serde_json::to_string(v).unwrap_or_else(|_| "{}".into()),
                        };
                        clean_tcs.push(json!({
                            "id": safe_id,
                            "type": "function",
                            "function": {"name": name, "arguments": args_str}
                        }));
                    }
                    if !clean_tcs.is_empty() {
                        msg["tool_calls"] = json!(clean_tcs);
                    }
                }
                out.push(msg);
            }
            _ => {
                out.push(json!({"role": role, "content": content}));
            }
        }
    }
    repair_pairs(&mut out);
    *msgs = out;
}

fn detect_copied_parent_chat(msgs: &[Value], self_name: &str) -> Option<String> {
    for msg in msgs.iter().take(2) {
        let Some(txt) = msg["content"].as_str() else { continue };
        for marker in ["/.nib/agents/", "\\.nib\\agents\\", "/.nib\\agents\\", "\\.nib/agents\\", "\\.nib/agents/", "\\.nib\\agents/"] {
            if let Some(pos) = txt.find(marker) {
                let rest = &txt[pos + marker.len()..];
                let src: String = rest.chars().take_while(|c| *c != '/' && *c != '\\' && !c.is_whitespace()).collect();
                if !src.is_empty() && src != self_name {
                    return Some(src);
                }
            }
        }
    }
    None
}

fn rewrite_copied_agent_context(msgs: &mut [Value], from_name: &str, to_name: &str, to_tpath: &Path) {
    if from_name == to_name {
        return;
    }
    let to_tpath_s = to_tpath.to_string_lossy().into_owned();
    for msg in msgs.iter_mut().take(2) {
        let Some(txt) = msg["content"].as_str() else { continue };
        let mut updated = txt.to_string();
        for needle in [
            format!(".nib/agents/{from_name}/transcript.json"),
            format!(".nib\\agents\\{from_name}\\transcript.json"),
            format!(".nib/agents\\{from_name}\\transcript.json"),
            format!(".nib\\agents/{from_name}\\transcript.json"),
            format!(".nib\\agents/{from_name}/transcript.json"),
            format!(".nib/agents/{from_name}\\transcript.json"),
        ] {
            if let Some(idx) = updated.find(&needle) {
                let end = idx + needle.len();
                let start = updated[..idx]
                    .rfind(|c: char| c.is_whitespace() || c == '\'' || c == '"')
                    .map(|p| p + 1)
                    .unwrap_or(0);
                updated.replace_range(start..end, &to_tpath_s);
            }
        }
        updated = updated.replace(
            &format!("You are agent \"{from_name}\"."),
            &format!("You are agent \"{to_name}\"."),
        );
        msg["content"] = json!(updated);
    }
}

/// Make every tool result follow the assistant call that asked for it, and every call have a result.
/// An interrupted run can leave either side alone, and providers then reject the whole history.
fn repair_pairs(msgs: &mut Vec<Value>) {
    let mut out: Vec<Value> = Vec::with_capacity(msgs.len());
    let mut open: Vec<String> = vec![];
    let close = |out: &mut Vec<Value>, open: &mut Vec<String>| {
        for id in open.drain(..) {
            out.push(json!({"role": "tool", "tool_call_id": id, "content": "[nib] no result was recorded for this call (the run was interrupted)."}));
        }
    };
    for mut m in msgs.drain(..) {
        if m["role"] == "tool" {
            let id = m["tool_call_id"].as_str().unwrap_or("").to_string();
            if let Some(i) = open.iter().position(|x| *x == id) {
                open.remove(i);
                out.push(m);
            }
            continue;
        }
        close(&mut out, &mut open);
        if m.get("tool_calls").and_then(|v| v.as_array()).is_some_and(|a| a.is_empty()) {
            if let Some(obj) = m.as_object_mut() {
                obj.remove("tool_calls");
            }
        }
        if let Some(calls) = m["tool_calls"].as_array() {
            open = calls.iter().filter_map(|c| c["id"].as_str().map(String::from)).collect();
        }
        out.push(m);
    }
    close(&mut out, &mut open);
    *msgs = out;
}

/// Translate OpenAI-style conversation history into an Anthropic Messages API payload.
fn openai_to_anthropic_req(model: &str, max_tokens: u64, msgs: &[Value], prompt_cache: bool, no_tools: bool) -> Value {
    let mut systems = vec![];
    let mut converted = vec![];
    for m in msgs {
        match m["role"].as_str().unwrap_or("") {
            "system" => {
                let text = m["content"].as_str().unwrap_or("").trim();
                if !text.is_empty() {
                    systems.push(text.to_string());
                }
            }
            "user" => {
                if let Some(parts) = m["content"].as_array() {
                    for part in parts {
                        match part["type"].as_str() {
                            Some("image_url") => {
                                let url = part["image_url"]["url"].as_str().unwrap_or("");
                                if let Some((head, data)) = url.strip_prefix("data:").and_then(|r| r.split_once(";base64,")) {
                                    push_anthropic_user_block(&mut converted, json!({"type": "image", "source": {"type": "base64", "media_type": head, "data": data}}));
                                }
                            }
                            _ => {
                                let text = part["text"].as_str().unwrap_or("");
                                push_anthropic_user_block(&mut converted, json!({"type": "text", "text": text}));
                            }
                        }
                    }
                } else {
                    let text = m["content"].as_str().unwrap_or("");
                    push_anthropic_user_block(&mut converted, json!({"type": "text", "text": text}));
                }
            }
            "tool" => {
                let id = m["tool_call_id"].as_str().unwrap_or("");
                let content = m["content"].as_str().unwrap_or("");
                push_anthropic_user_block(
                    &mut converted,
                    json!({"type": "tool_result", "tool_use_id": id, "content": content}),
                );
            }
            "assistant" => {
                let mut blocks = vec![];
                let text = m["content"].as_str().unwrap_or("");
                if !text.is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                if let Some(calls) = m["tool_calls"].as_array() {
                    for tc in calls {
                        let f = &tc["function"];
                        let input = match &f["arguments"] {
                            Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({})),
                            v if v.is_object() => v.clone(),
                            _ => json!({}),
                        };
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc["id"],
                            "name": f["name"],
                            "input": input
                        }));
                    }
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": " "}));
                }
                converted.push(json!({"role": "assistant", "content": blocks}));
            }
            _ => {}
        }
    }
    if prompt_cache {
        if let Some(last_user) = converted.iter_mut().rev().find(|m| m["role"].as_str() == Some("user")) {
            if let Some(last_block) = last_user["content"].as_array_mut().and_then(|arr| arr.last_mut()) {
                last_block["cache_control"] = json!({"type": "ephemeral"});
            }
        }
    }
    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": converted
    });
    if !no_tools {
        let tool = json!({
            "name": "bash",
            "description": "Run a bash command. Returns stdout and stderr.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout_s": {"type": "integer", "description": "seconds before the command is killed (default 120; raise for builds, installs, or long runs)"},
                    "background": {"type": "boolean", "description": "return at once; output goes to a log file"}
                },
                "required": ["command"]
            }
        });
        let mut img_tool = json!({
            "name": "view_image",
            "description": "Look at an image file (png, jpg, gif, webp) so you can read it yourself. The path is resolved in the same shell as bash. Prefer this over OCR.",
            "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
        });
        if prompt_cache {
            img_tool["cache_control"] = json!({"type": "ephemeral"});
        }
        body["tools"] = json!([tool, img_tool]);
    }
    if !systems.is_empty() {
        let joined = systems.join("\n\n");
        body["system"] = if prompt_cache {
            json!([{"type": "text", "text": joined, "cache_control": {"type": "ephemeral"}}])
        } else {
            json!(joined)
        };
    }
    body
}

/// Normalize an Anthropic Messages API response into the OpenAI chat completion shape used internally.
fn anthropic_to_openai_resp(resp: &Value) -> Value {
    let finish = match resp["stop_reason"].as_str().unwrap_or("") {
        "max_tokens" => "length",
        "tool_use" => "tool_calls",
        _ => "stop",
    };
    let mut texts = vec![];
    let mut tool_calls = vec![];
    if let Some(blocks) = resp["content"].as_array() {
        for b in blocks {
            match b["type"].as_str().unwrap_or("") {
                "text" => {
                    if let Some(t) = b["text"].as_str() {
                        texts.push(t);
                    }
                }
                "tool_use" => {
                    let args = serde_json::to_string(&b["input"]).unwrap_or_else(|_| "{}".into());
                    tool_calls.push(json!({
                        "id": b["id"],
                        "type": "function",
                        "function": {"name": b["name"], "arguments": args}
                    }));
                }
                _ => {}
            }
        }
    }
    let mut message = json!({"role": "assistant", "content": texts.join("")});
    if !tool_calls.is_empty() {
        message["tool_calls"] = json!(tool_calls);
    }
    let u = &resp["usage"];
    let cache_read = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
    let pi = u["input_tokens"].as_u64().unwrap_or(0)
        + u["cache_creation_input_tokens"].as_u64().unwrap_or(0)
        + cache_read;
    let po = u["output_tokens"].as_u64().unwrap_or(0);
    json!({
        "choices": [{"finish_reason": finish, "message": message}],
        "usage": {
            "prompt_tokens": pi,
            "completion_tokens": po,
            "prompt_tokens_details": {"cached_tokens": cache_read}
        }
    })
}

fn shell_command(cfg: &Value, cmd: &str) -> Command {
    // "shell" setting: argv prefix that receives the command, e.g. a docker exec wrapper.
    let sh: Vec<String> = cfg["shell"].as_array().map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    let sh = if sh.is_empty() { default_shell() } else { sh };
    let mut c = Command::new(&sh[0]);
    #[cfg(unix)]
    c.args(&sh[1..]).arg(cmd);
    #[cfg(windows)]
    {
        let is_cmd = Path::new(&sh[0])
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("cmd"));
        if is_cmd {
            if !sh[1..].iter().any(|a| a.eq_ignore_ascii_case("/s")) {
                c.arg("/S");
            }
            c.args(&sh[1..]).raw_arg(format!("\"{cmd}\""));
        } else {
            c.args(&sh[1..]).arg(cmd);
        }
    }
    c
}

fn parse_retry_after(val: Option<&str>) -> Option<u64> {
    val.and_then(|v| v.trim().parse::<u64>().ok()).map(|s| s.clamp(1, 300))
}

fn is_transient_rate_limit(low: &str) -> bool {
    low.contains("429")
        || low.contains("rate limit")
        || low.contains("rate_limit")
        || low.contains("too many requests")
        || low.contains("overloaded")
        || low.contains("resource_exhausted")
}

fn validate_model_resp(v: Value) -> Result<Value, String> {
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        let msg = err["message"].as_str().map(String::from).unwrap_or_else(|| err.to_string());
        return Err(format!("model error: {}", truncate(&msg, 600)));
    }
    if v["choices"].as_array().is_none_or(|c| c.is_empty()) {
        return Err(format!("missing choices in response: {}", truncate(&v.to_string(), 400)));
    }
    Ok(v)
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum WaitOutcome {
    Exited(process::ExitStatus),
    TimedOut,
    Cancelled,
}

fn wait_with_timeout_poll(
    child: &mut process::Child,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    mut on_tick: impl FnMut(),
) -> WaitOutcome {
    #[cfg(unix)]
    let pid = child.id() as i32;
    #[cfg(windows)]
    let job = win::assign_job(child.as_raw_handle());
    let deadline = Instant::now() + timeout;
    let mut nap = 2u64;
    let kill_child = |child: &mut process::Child| {
        #[cfg(unix)]
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            if let Some(ref j) = job {
                win::kill_job(j);
            } else {
                let _ = child.kill();
            }
        }
        let _ = child.wait();
    };
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                on_tick();
                return WaitOutcome::Exited(st);
            }
            Ok(None) => {}
            Err(_) => {
                on_tick();
                return WaitOutcome::TimedOut;
            }
        }
        on_tick();
        if cancelled() {
            kill_child(child);
            return WaitOutcome::Cancelled;
        }
        if Instant::now() >= deadline {
            kill_child(child);
            return WaitOutcome::TimedOut;
        }
        thread::sleep(Duration::from_millis(nap));
        nap = (nap * 2).min(50);
    }
}

fn sleep_interruptible(dur: Duration, cancelled: &dyn Fn() -> bool) -> bool {
    let end = Instant::now() + dur;
    while Instant::now() < end {
        if cancelled() {
            return false;
        }
        let rem = end.saturating_duration_since(Instant::now());
        thread::sleep(rem.min(Duration::from_millis(50)));
    }
    !cancelled()
}

fn parse_openai_sse<R: BufRead>(
    mut reader: R,
    cancelled: &dyn Fn() -> bool,
    mut on_text: impl FnMut(&str),
    mut on_thinking: impl FnMut(&str),
) -> Result<(Value, bool), String> {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut finish = String::new();
    let mut usage = Value::Null;
    let mut calls: Vec<(Option<String>, String, String)> = vec![];
    let mut was_cancelled = false;
    let mut line = String::new();
    loop {
        if cancelled() {
            was_cancelled = true;
            break;
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                if cancelled() {
                    was_cancelled = true;
                    break;
                }
                return Err(format!("stream read: {e}"));
            }
        }
        if cancelled() {
            was_cancelled = true;
            break;
        }
        let s = line.trim_end_matches(['\r', '\n']);
        let Some(data) = s.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data == "[DONE]" {
            break;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
            let msg = err["message"].as_str().map(String::from).unwrap_or_else(|| err.to_string());
            return Err(format!("model error: {}", truncate(&msg, 600)));
        }
        if v.get("usage").is_some_and(|u| !u.is_null()) {
            usage = v["usage"].clone();
        }
        if let Some(c0) = v["choices"].as_array().and_then(|c| c.first()) {
            if let Some(fr) = c0["finish_reason"].as_str().filter(|s| !s.is_empty()) {
                finish = fr.to_string();
            }
            let d = &c0["delta"];
            if let Some(r) = d["reasoning_content"]
                .as_str()
                .or_else(|| d["reasoning"].as_str())
                .filter(|s| !s.is_empty())
            {
                on_thinking(r);
                reasoning.push_str(r);
            }
            if let Some(t) = d["content"].as_str().filter(|s| !s.is_empty()) {
                on_text(t);
                content.push_str(t);
            }
            if let Some(arr) = d["tool_calls"].as_array() {
                for tc in arr {
                    let idx = tc["index"].as_u64().unwrap_or(calls.len() as u64) as usize;
                    while calls.len() <= idx {
                        calls.push((None, String::new(), String::new()));
                    }
                    if let Some(id) = tc["id"].as_str().filter(|s| !s.is_empty()) {
                        calls[idx].0 = Some(id.to_string());
                    }
                    if let Some(name) = tc["function"]["name"].as_str() {
                        calls[idx].1.push_str(name);
                    }
                    if let Some(args) = tc["function"]["arguments"].as_str() {
                        calls[idx].2.push_str(args);
                    }
                }
            }
        }
    }
    let tool_calls: Vec<Value> = calls
        .into_iter()
        .enumerate()
        .filter(|(_, (_, name, _))| !name.is_empty())
        .map(|(i, (id, name, args))| {
            let args = if args.is_empty() { "{}".into() } else { args };
            json!({
                "id": id.unwrap_or_else(|| format!("call_{i}")),
                "type": "function",
                "function": {"name": name, "arguments": args}
            })
        })
        .collect();
    let has_calls = !tool_calls.is_empty();
    let mut msg = json!({"role": "assistant", "content": content});
    if !reasoning.is_empty() {
        msg["reasoning_content"] = json!(reasoning);
    }
    if has_calls {
        msg["tool_calls"] = json!(tool_calls);
    }
    if finish.is_empty() {
        finish = if has_calls { "tool_calls".into() } else { "stop".into() };
    }
    Ok((json!({"choices": [{"finish_reason": finish, "message": msg}], "usage": usage}), was_cancelled))
}

fn parse_anthropic_sse<R: BufRead>(
    mut reader: R,
    cancelled: &dyn Fn() -> bool,
    mut on_text: impl FnMut(&str),
    mut on_thinking: impl FnMut(&str),
) -> Result<(Value, bool), String> {
    let mut text = String::new();
    let mut blocks: Vec<(String, String, String, String)> = vec![];
    let mut stop_reason = String::new();
    let (mut in_tok, mut cache_create, mut cache_read, mut out_tok) = (0u64, 0u64, 0u64, 0u64);
    let mut was_cancelled = false;
    let mut line = String::new();
    loop {
        if cancelled() {
            was_cancelled = true;
            break;
        }
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                if cancelled() {
                    was_cancelled = true;
                    break;
                }
                return Err(format!("stream read: {e}"));
            }
        }
        if cancelled() {
            was_cancelled = true;
            break;
        }
        let s = line.trim_end_matches(['\r', '\n']);
        let Some(data) = s.strip_prefix("data:") else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        match v["type"].as_str().unwrap_or("") {
            "error" => {
                let msg = v["error"]["message"].as_str().map(String::from).unwrap_or_else(|| v.to_string());
                return Err(format!("model error: {}", truncate(&msg, 600)));
            }
            "message_start" => {
                let u = &v["message"]["usage"];
                in_tok = u["input_tokens"].as_u64().unwrap_or(in_tok);
                cache_create = u["cache_creation_input_tokens"].as_u64().unwrap_or(cache_create);
                cache_read = u["cache_read_input_tokens"].as_u64().unwrap_or(cache_read);
                out_tok = u["output_tokens"].as_u64().unwrap_or(out_tok);
            }
            "content_block_start" => {
                let idx = v["index"].as_u64().unwrap_or(blocks.len() as u64) as usize;
                while blocks.len() <= idx {
                    blocks.push((String::new(), String::new(), String::new(), String::new()));
                }
                let cb = &v["content_block"];
                let bt = cb["type"].as_str().unwrap_or("").to_string();
                if bt == "tool_use" {
                    let init = if cb["input"].is_object() && !cb["input"].as_object().is_some_and(|m| m.is_empty()) {
                        cb["input"].to_string()
                    } else {
                        String::new()
                    };
                    blocks[idx] = (
                        bt,
                        cb["id"].as_str().unwrap_or("").to_string(),
                        cb["name"].as_str().unwrap_or("").to_string(),
                        init,
                    );
                } else if bt == "thinking" {
                    blocks[idx].0 = bt;
                    if let Some(t) = cb["thinking"].as_str().filter(|s| !s.is_empty()) {
                        on_thinking(t);
                    }
                } else if bt == "text" {
                    blocks[idx].0 = bt;
                    if let Some(t) = cb["text"].as_str().filter(|s| !s.is_empty()) {
                        on_text(t);
                        text.push_str(t);
                    }
                }
            }
            "content_block_delta" => {
                let idx = v["index"].as_u64().unwrap_or(0) as usize;
                let d = &v["delta"];
                match d["type"].as_str().unwrap_or("") {
                    "thinking_delta" => {
                        if let Some(t) = d["thinking"].as_str().filter(|s| !s.is_empty()) {
                            on_thinking(t);
                        }
                    }
                    "text_delta" => {
                        if let Some(t) = d["text"].as_str().filter(|s| !s.is_empty()) {
                            on_text(t);
                            text.push_str(t);
                        }
                    }
                    "input_json_delta" if idx < blocks.len() => {
                        if let Some(pj) = d["partial_json"].as_str() {
                            blocks[idx].3.push_str(pj);
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(sr) = v["delta"]["stop_reason"].as_str() {
                    stop_reason = sr.to_string();
                }
                if let Some(ot) = v["usage"]["output_tokens"].as_u64() {
                    out_tok = ot;
                }
            }
            "message_stop" => break,
            _ => {}
        }
    }
    let tool_calls: Vec<Value> = blocks
        .into_iter()
        .filter(|(bt, _, name, _)| bt == "tool_use" && !name.is_empty())
        .map(|(_, id, name, args)| {
            let args = if args.is_empty() { "{}".into() } else { args };
            json!({"id": id, "type": "function", "function": {"name": name, "arguments": args}})
        })
        .collect();
    let has_calls = !tool_calls.is_empty();
    let finish = match stop_reason.as_str() {
        "max_tokens" => "length",
        "tool_use" => "tool_calls",
        _ => if has_calls { "tool_calls" } else { "stop" },
    };
    let mut msg = json!({"role": "assistant", "content": text});
    if has_calls {
        msg["tool_calls"] = json!(tool_calls);
    }
    let pi = in_tok + cache_create + cache_read;
    Ok((
        json!({
            "choices": [{"finish_reason": finish, "message": msg}],
            "usage": {
                "prompt_tokens": pi,
                "completion_tokens": out_tok,
                "prompt_tokens_details": {"cached_tokens": cache_read}
            }
        }),
        was_cancelled,
    ))
}

fn flush_preview_lines(
    chunk: &[u8],
    partial: &mut String,
    shown: &mut usize,
    skipped: &mut usize,
    color: bool,
    flush_partial: bool,
) {
    if !chunk.is_empty() {
        partial.push_str(&String::from_utf8_lossy(chunk));
    }
    let print_line = |ln: &str, shown: &mut usize, skipped: &mut usize| {
        if *shown < 12 {
            if color {
                println!("  \x1b[2m│\x1b[0m {ln}");
            } else {
                println!("  │ {ln}");
            }
            *shown += 1;
        } else {
            *skipped += 1;
        }
    };
    while let Some(nl) = partial.find('\n') {
        let ln = partial[..nl].trim_end_matches('\r').to_string();
        print_line(&ln, shown, skipped);
        partial.drain(..=nl);
    }
    if flush_partial && !partial.is_empty() {
        let ln = partial.trim_end_matches('\r').to_string();
        print_line(&ln, shown, skipped);
        partial.clear();
    }
    let _ = io::stdout().flush();
}

fn format_cli_messages(msgs: &[Value], no_tools: bool) -> (String, String) {
    let mut sys_parts = Vec::new();
    let mut conv_parts = Vec::new();
    if no_tools {
        sys_parts.push("STRICT NON-AGENTIC MODE: Reply directly in plain text. Do not call tools or output JSON tool calls.".to_string());
    } else {
        sys_parts.push(
            "EXTERNAL TOOL MODE: You have NO built-in tools. Return JSON matching the schema: \
             when running a shell command set `tool_calls: [{\"name\":\"bash\",\"command\":\"...\"}]` (optional `timeout_s`, `background`) and keep `content: \"\"`. \
             When finished with no further command needed, return non-empty `content` and `tool_calls: []`."
                .to_string(),
        );
    }
    for m in msgs {
        let role = m["role"].as_str().unwrap_or("user").to_ascii_lowercase();
        let text = m["content"].as_str().unwrap_or("").trim();
        match role.as_str() {
            "system" => {
                if !text.is_empty() {
                    sys_parts.push(text.to_string());
                }
            }
            "tool" => {
                let id = m["tool_call_id"].as_str().unwrap_or("");
                conv_parts.push(format!("[TOOL_RESULT id={id}]\n{text}"));
            }
            _ => {
                let mut block = Vec::new();
                if !text.is_empty() {
                    block.push(format!("[{}]\n{text}", role.to_ascii_uppercase()));
                }
                if let Some(tcs) = m["tool_calls"].as_array() {
                    for tc in tcs {
                        let id = tc["id"].as_str().unwrap_or("");
                        let name = tc["function"]["name"].as_str().unwrap_or("bash");
                        let args = tc["function"]["arguments"].as_str().unwrap_or("{}");
                        block.push(format!("[TOOL_CALL id={id}] {name}({args})"));
                    }
                }
                if !block.is_empty() {
                    conv_parts.push(block.join("\n"));
                }
            }
        }
    }
    (sys_parts.join("\n\n"), conv_parts.join("\n\n"))
}

fn normalize_cli_usage(raw: &Value, backend: Option<SubBackend>) -> Value {
    if raw.get("prompt_tokens").is_some() {
        let pt = raw["prompt_tokens"].as_u64().unwrap_or(0);
        let ct = raw["completion_tokens"].as_u64().unwrap_or(0);
        let cr = raw["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
        return json!({
            "prompt_tokens": pt,
            "completion_tokens": ct,
            "total_tokens": pt + ct,
            "prompt_tokens_details": {"cached_tokens": cr}
        });
    }
    let cached = raw["cache_read_input_tokens"]
        .as_u64()
        .or_else(|| raw["cache_read_tokens"].as_u64())
        .or_else(|| raw["cached_input_tokens"].as_u64())
        .unwrap_or(0);
    let inp = raw["input_tokens"].as_u64().unwrap_or(0);
    let cache_create = raw["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    let out = raw["output_tokens"].as_u64().unwrap_or(0);
    let prompt_tok = if matches!(backend, Some(SubBackend::Claude))
        || raw.get("cache_read_input_tokens").is_some()
        || raw.get("cache_creation_input_tokens").is_some()
    {
        inp + cache_create + cached
    } else {
        inp.max(cached)
    };
    json!({
        "prompt_tokens": prompt_tok,
        "completion_tokens": out,
        "total_tokens": prompt_tok + out,
        "prompt_tokens_details": {"cached_tokens": cached}
    })
}

fn strip_code_fence(s: &str) -> &str {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|i| &rest[i + 1..]).unwrap_or(rest);
        return after_lang.strip_suffix("```").unwrap_or(after_lang).trim();
    }
    t
}

fn normalize_cli_output(structured: Option<&Value>, text: &str, no_tools: bool, usage: Value) -> Value {
    let parsed_text = if !no_tools && structured.is_none() {
        serde_json::from_str::<Value>(strip_code_fence(text))
            .ok()
            .filter(|v| v.is_object() && (v.get("tool_calls").and_then(|x| x.as_array()).is_some() || v.get("content").is_some()))
    } else {
        None
    };
    let obj = structured.or(parsed_text.as_ref());
    let mut final_text = text.to_string();
    let mut calls = Vec::new();
    if let Some(o) = obj {
        if let Some(c) = o["content"].as_str() {
            final_text = c.to_string();
        }
        if !no_tools {
            if let Some(arr) = o["tool_calls"].as_array() {
                for (i, tc) in arr.iter().enumerate() {
                    if let Some(fn_obj) = tc.get("function").filter(|f| f.is_object()) {
                        let name = fn_obj["name"].as_str().unwrap_or("bash");
                        let args = match &fn_obj["arguments"] {
                            Value::String(s) => s.clone(),
                            v => v.to_string(),
                        };
                        calls.push(json!({
                            "id": tc["id"].as_str().unwrap_or(&format!("sub_{}_{}", now_ms(), i)),
                            "type": "function",
                            "function": {"name": name, "arguments": args}
                        }));
                    } else if let Some(cmd) = tc["command"].as_str() {
                        let name = tc["name"].as_str().unwrap_or("bash");
                        let mut arg_obj = json!({"command": cmd});
                        if let Some(ts) = tc["timeout_s"].as_u64() {
                            arg_obj["timeout_s"] = json!(ts);
                        }
                        if let Some(bg) = tc["background"].as_bool() {
                            arg_obj["background"] = json!(bg);
                        }
                        calls.push(json!({
                            "id": format!("sub_{}_{}", now_ms(), i),
                            "type": "function",
                            "function": {"name": name, "arguments": arg_obj.to_string()}
                        }));
                    }
                }
            }
        }
    }
    let mut msg = json!({"role": "assistant", "content": final_text});
    if !calls.is_empty() {
        msg["tool_calls"] = json!(calls);
    }
    let finish = if !calls.is_empty() { "tool_calls" } else { "stop" };
    json!({"choices": [{"finish_reason": finish, "message": msg}], "usage": usage})
}

fn parse_subscription_output(backend: SubBackend, stdout_s: &str, no_tools: bool) -> Result<Value, String> {
    let trimmed = stdout_s.trim();
    if trimmed.is_empty() {
        return Err("subscription CLI returned empty stdout".into());
    }
    match backend {
        SubBackend::Codex => {
            let mut last_text = String::new();
            let mut raw_usage = Value::Null;
            let mut err_msg = String::new();
            for line in trimmed.lines() {
                let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                match ev["type"].as_str().unwrap_or("") {
                    "item.completed" => {
                        let item = &ev["item"];
                        if item["type"].as_str() == Some("agent_message") {
                            if let Some(t) = item["text"].as_str() {
                                last_text = t.to_string();
                            }
                        }
                    }
                    "turn.completed" => {
                        if !ev["usage"].is_null() {
                            raw_usage = ev["usage"].clone();
                        }
                    }
                    "error" => {
                        if let Some(m) = ev["message"].as_str() {
                            err_msg = m.to_string();
                        }
                    }
                    _ => {}
                }
            }
            if last_text.is_empty() && !err_msg.is_empty() {
                return Err(format!("codex error: {err_msg}"));
            }
            let usage = normalize_cli_usage(&raw_usage, Some(SubBackend::Codex));
            Ok(normalize_cli_output(None, &last_text, no_tools, usage))
        }
        SubBackend::Claude => {
            let v: Value = serde_json::from_str(trimmed)
                .map_err(|e| format!("claude invalid JSON: {e}: {}", truncate(trimmed, 300)))?;
            let obj = if let Some(arr) = v.as_array() {
                arr.iter().rev().find(|item| item["type"].as_str() == Some("result")).or_else(|| arr.last()).ok_or_else(|| "claude returned empty JSON array".to_string())?
            } else {
                &v
            };
            if obj["is_error"].as_bool() == Some(true) {
                let msg = obj["result"].as_str().or_else(|| obj["error"].as_str()).unwrap_or("claude error");
                return Err(msg.to_string());
            }
            let structured = obj.get("structured_output").filter(|x| !x.is_null());
            let text = obj["result"].as_str().unwrap_or("");
            let usage = normalize_cli_usage(&obj["usage"], Some(SubBackend::Claude));
            Ok(normalize_cli_output(structured, text, no_tools, usage))
        }
        SubBackend::Agy => {
            let parsed = serde_json::from_str::<Value>(trimmed).ok();
            let mut obj = None;
            if let Some(v) = parsed {
                if v.get("event").and_then(|e| e.as_str()) == Some("result") && v.get("result").is_some() {
                    obj = Some(v["result"].clone());
                } else {
                    obj = Some(v);
                }
            } else {
                for line in trimmed.lines().rev() {
                    let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if ev.get("event").and_then(|e| e.as_str()) == Some("result") && ev.get("result").is_some() {
                        obj = Some(ev["result"].clone());
                        break;
                    }
                    if ev.get("status").is_some() || ev.get("response").is_some() || ev.get("structured_output").is_some() {
                        obj = Some(ev);
                        break;
                    }
                }
            }
            let Some(o) = obj else {
                return Err(format!("agy invalid JSON: {}", truncate(trimmed, 300)));
            };
            let st = o["status"].as_str().unwrap_or("").to_ascii_uppercase();
            if st == "ERROR" || st == "FAILED" {
                let msg = o["error"].as_str().or_else(|| o["message"].as_str()).unwrap_or("agy failed");
                return Err(msg.to_string());
            }
            let structured = o.get("structured_output").filter(|x| !x.is_null());
            let text = o["response"].as_str().or_else(|| o["result"].as_str()).unwrap_or("");
            let usage = normalize_cli_usage(&o["usage"], Some(SubBackend::Agy));
            Ok(normalize_cli_output(structured, text, no_tools, usage))
        }
    }
}

struct CmdOut {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[derive(Clone)]
struct AcpSink {
    writer: Arc<std::sync::Mutex<Box<dyn Write + Send>>>,
    session_id: String,
}

impl AcpSink {
    fn emit(&self, update: Value) {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": self.session_id,
                "update": update
            }
        });
        if let Ok(mut w) = self.writer.lock() {
            let _ = writeln!(w, "{msg}");
            let _ = w.flush();
        }
    }
}

struct Agent {
    dir: PathBuf,
    cfg: Value,
    msgs: Vec<Value>,
    last_written: String,
    turn: u64,
    tok_in: u64,
    tok_out: u64,
    tok_cached: u64,
    empties: u64,
    ctx: u64,
    cost: f64,
    parent_chat: Option<String>,
    by_model: BTreeMap<String, ModelStats>,
    model_switches: Vec<Value>,
    start: Instant,
    bg: u64,
    quiet: bool,
    interactive: bool,
    ephemeral: bool,
    color: bool,
    cancel: Arc<AtomicBool>,
    use_global_cancel: bool,
    retry_base_ms: u64,
    last_cmd: String,
    repeats: u64,
    acp_sink: Option<AcpSink>,
    work_dir: Option<PathBuf>,
}

impl Agent {
    fn emit_acp(&self, update: Value) {
        if let Some(ref sink) = self.acp_sink {
            sink.emit(update);
        }
    }

    fn event(&self, kind: &str, mut data: Value) {
        if self.ephemeral {
            return;
        }
        data["t"] = json!(now_ms() as u64);
        data["kind"] = json!(kind);
        data["turn"] = json!(self.turn);
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(self.dir.join("events.jsonl")) {
            let _ = writeln!(f, "{data}");
        }
    }

    fn save(&mut self, status: &str) {
        if self.ephemeral {
            return;
        }
        let tpath = self.dir.join("transcript.json");
        let _lock = TranscriptLock::acquire(&self.dir).ok();
        if !self.last_written.is_empty() {
            if let Ok(disk_s) = fs::read_to_string(&tpath) {
                if disk_s != self.last_written {
                    match serde_json::from_str::<Value>(&disk_s).ok().and_then(|v| validate_transcript_msgs(v).ok()) {
                        Some(validated) => {
                            let base: Vec<Value> = serde_json::from_str(&self.last_written).unwrap_or_default();
                            let before = self.msgs.len();
                            let reconciled = reconcile_transcript(&base, &self.msgs, validated);
                            self.event(
                                "transcript_edited",
                                json!({"before": before, "after": reconciled.len(), "reconciled": true}),
                            );
                            self.msgs = reconciled;
                        }
                        None => {
                            self.event("transcript_edit_rejected", json!({}));
                        }
                    }
                }
            }
        }
        let s = serde_json::to_string_pretty(&self.msgs).unwrap_or_default();
        write_atomic(&tpath, &s);
        self.last_written = s;
        drop(_lock);
        let by_model_json: serde_json::Map<String, Value> = self
            .by_model
            .iter()
            .map(|(m, st)| {
                (
                    m.clone(),
                    json!({
                        "turns": st.turns,
                        "tok_in": st.tok_in,
                        "tok_cached": st.tok_cached,
                        "tok_out": st.tok_out,
                        "cost_usd": st.cost_usd
                    }),
                )
            })
            .collect();
        let mut meta = json!({
            "status": status, "turn": self.turn, "tok_in": self.tok_in, "tok_out": self.tok_out,
            "tok_cached": self.tok_cached, "ctx": self.ctx, "cost_usd": self.cost,
            "elapsed_s": self.start.elapsed().as_secs(), "model": self.cfg["model"],
            "pid": process::id(), "updated_ms": now_ms() as u64,
            "by_model": Value::Object(by_model_json)
        });
        if let Some(ref p) = self.parent_chat {
            meta["parent_chat"] = json!(p);
        }
        if !self.model_switches.is_empty() {
            meta["model_switches"] = json!(self.model_switches);
        }
        write_atomic(&self.dir.join("meta.json"), &meta.to_string());
    }

    // Adopt the transcript if something other than nib changed it.
    fn reload_if_edited(&mut self) -> Option<Value> {
        if self.ephemeral {
            return None;
        }
        let _lock = TranscriptLock::acquire(&self.dir).ok();
        let Ok(s) = fs::read_to_string(self.dir.join("transcript.json")) else { return None };
        if s == self.last_written {
            return None;
        }
        match serde_json::from_str::<Value>(&s).ok().and_then(|v| validate_transcript_msgs(v).ok()) {
            Some(v) => {
                self.event("transcript_edited", json!({"before": self.msgs.len(), "after": v.len()}));
                self.msgs = v;
                self.last_written = s;
                None
            }
            None => {
                self.event("transcript_edit_rejected", json!({}));
                Some(json!({"role": "user", "content": "[nib] Your edit of the transcript was not a valid JSON list of messages and was ignored."}))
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

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst) || (self.use_global_cancel && is_global_cancelled())
    }

    fn status_bar(&self) -> String {
        let model = self.cfg["model"].as_str().filter(|s| !s.is_empty()).unwrap_or("(unset)");
        let win = self.cfg["context_window"].as_u64().unwrap_or(0);
        let pct = self.ctx.saturating_mul(100).checked_div(win).unwrap_or(0);
        let cached = if self.tok_cached > 0 { format!(" ({} cached)", fmt_k(self.tok_cached)) } else { String::new() };
        let line = format!(
            "─ {} · turn {} · ctx {}/{} ({}%) · tok {}{}/{} · ${:.4} ─",
            model, self.turn, fmt_k(self.ctx), fmt_k(win), pct, fmt_k(self.tok_in), cached, fmt_k(self.tok_out), self.cost
        );
        if self.color { format!("\x1b[2m{line}\x1b[0m") } else { line }
    }

    fn meter(&self) -> String {
        let cached = if self.tok_cached > 0 { format!(" ({} cached)", fmt_k(self.tok_cached)) } else { String::new() };
        format!(
            "[turn {} | ctx {}/{} | tok {}{} in {} out | ${:.4} | {}s]",
            self.turn,
            fmt_k(self.ctx),
            fmt_k(self.cfg["context_window"].as_u64().unwrap_or(0)),
            fmt_k(self.tok_in),
            cached,
            fmt_k(self.tok_out),
            self.cost,
            self.start.elapsed().as_secs()
        )
    }

    /// Read an image through the same shell as bash (it may be a container) and return (mime, base64, note).
    fn load_image(&mut self, args: &Value) -> Result<(String, String, String), String> {
        let Some(path) = args["path"].as_str().filter(|p| !p.is_empty()) else {
            return Err("error: view_image needs a string 'path'".into());
        };
        let lower = path.to_ascii_lowercase();
        let mime = match lower.rsplit('.').next().unwrap_or("") {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            _ => return Err("error: view_image supports png, jpg, gif and webp files".into()),
        };
        let q = path.replace('\'', "'\\''");
        let cmd = format!(
            "f='{q}'; [ -f \"$f\" ] || {{ echo \"error: no such file: $f\"; exit 3; }}; n=$(wc -c < \"$f\"); [ \"$n\" -le 5000000 ] || {{ echo \"error: image too large ($n bytes, max 5000000)\"; exit 4; }}; base64 < \"$f\" | tr -d '\\n'"
        );
        let saved = self.cfg["output_max_chars"].clone();
        self.cfg["output_max_chars"] = json!(8_000_000u64);
        let out = self.bash(&json!({"command": cmd}));
        self.cfg["output_max_chars"] = saved;
        let b64 = out.trim();
        if b64.is_empty() || b64.starts_with("error:") || b64.contains("[exit ") || b64.contains("[full output") {
            return Err(if b64.is_empty() { "error: could not read image".into() } else { truncate(b64, 300) });
        }
        let note = format!("image attached: {path} ({} bytes base64); it is in the next message", b64.len());
        Ok((mime.to_string(), b64.to_string(), note))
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
        let mut c = shell_command(&self.cfg, cmd);
        if let Some(ref wd) = self.work_dir {
            c.current_dir(wd);
        }
        #[cfg(unix)]
        c.stdin(Stdio::null()).stdout(out).stderr(err).process_group(0);
        #[cfg(windows)]
        c.stdin(Stdio::null()).stdout(out).stderr(err).creation_flags(win::CREATE_NEW_PROCESS_GROUP);
        let mut child = match c.spawn() {
            Ok(ch) => ch,
            Err(e) => return format!("error: cannot start bash: {e}"),
        };
        let pid = child.id() as i32;
        if self.interactive {
            let preview = truncate(cmd, 240);
            if self.color {
                println!("\x1b[36m$\x1b[0m \x1b[1m{preview}\x1b[0m");
            } else {
                println!("$ {preview}");
            }
            let _ = io::stdout().flush();
        }
        if background {
            thread::spawn(move || {
                let _ = child.wait();
            });
            let msg = format!("started in background: pid {pid}, output in {}", out_path.display());
            if self.interactive {
                println!("  │ {msg}");
            }
            return msg;
        }
        let interactive = self.interactive;
        let color = self.color;
        let mut shown_pos = 0u64;
        let mut shown_lines = 0usize;
        let mut skipped_lines = 0usize;
        let mut partial = String::new();
        let cancel_flag = self.cancel.clone();
        let use_global = self.use_global_cancel;
        let is_canc = || cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled());
        let outcome = wait_with_timeout_poll(&mut child, Duration::from_secs(t), &is_canc, || {
            if !interactive {
                return;
            }
            if let Ok(mut f) = fs::File::open(&out_path) {
                use io::Seek;
                if f.seek(io::SeekFrom::Start(shown_pos)).is_ok() {
                    let mut buf = Vec::new();
                    if f.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                        shown_pos += buf.len() as u64;
                        flush_preview_lines(&buf, &mut partial, &mut shown_lines, &mut skipped_lines, color, false);
                    }
                }
            }
        });
        if interactive {
            flush_preview_lines(&[], &mut partial, &mut shown_lines, &mut skipped_lines, color, true);
        }
        let raw = fs::read(&out_path).unwrap_or_default();
        let text = String::from_utf8_lossy(&raw);
        let max = self.cfg["output_max_chars"].as_u64().unwrap_or(20000) as usize;
        let mut res = truncate(&text, max);
        if raw.len() > max {
            res.push_str(&format!("\n[full output: {}]", out_path.display()));
        } else {
            let _ = fs::remove_file(&out_path);
        }
        if interactive && skipped_lines > 0 {
            if raw.len() > max {
                println!("  │ ... (+{skipped_lines} more lines, log: {})", out_path.display());
            } else {
                println!("  │ ... (+{skipped_lines} more lines)");
            }
        }
        match outcome {
            WaitOutcome::Exited(st) if st.success() => {
                if res.is_empty() {
                    res = "(ok, no output)".into();
                }
            }
            WaitOutcome::Exited(st) => {
                let code = st.code().unwrap_or(-1);
                if interactive {
                    println!("  │ [exit {code}]");
                }
                res.push_str(&format!("\n[exit {code}]"));
            }
            WaitOutcome::TimedOut => {
                if interactive {
                    println!("  │ [killed after {t}s timeout]");
                }
                res.push_str(&format!("\n[killed after {t}s timeout; use a larger timeout_s (max {max_t}) or background=true]"));
            }
            WaitOutcome::Cancelled => {
                if interactive {
                    println!("  │ [interrupted]");
                }
                if !res.is_empty() {
                    res.push('\n');
                }
                res.push_str("[interrupted by user while executing bash]");
            }
        }
        res
    }

    fn openai_req_body(&self) -> Value {
        let (send_reasoning, fill_empty) = reasoning_history_policy(&self.cfg);
        let messages: Vec<Value> = self
            .msgs
            .iter()
            .map(|m| {
                if m["role"].as_str() != Some("assistant") {
                    return m.clone();
                }
                let mut out = m.clone();
                if let Some(obj) = out.as_object_mut() {
                    if !send_reasoning {
                        obj.remove("reasoning_content");
                        obj.remove("reasoning");
                        obj.remove("reasoning_details");
                    } else {
                        if !obj.get("reasoning_content").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
                            if let Some(r) = obj
                                .get("reasoning")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                            {
                                obj.insert("reasoning_content".into(), json!(r));
                            }
                        }
                        obj.remove("reasoning");
                        obj.remove("reasoning_details");
                        let has_calls = obj.get("tool_calls").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
                        if fill_empty && has_calls && !obj.get("reasoning_content").is_some_and(Value::is_string) {
                            obj.insert("reasoning_content".into(), json!(""));
                        }
                    }
                }
                out
            })
            .collect();
        let mut body = json!({
            "model": self.cfg["model"],
            "messages": messages,
            "max_tokens": self.cfg["max_output_tokens"]
        });
        if self.cfg["no_tools"].as_bool() != Some(true) {
            body["tools"] = json!([{"type": "function", "function": {
                "name": "bash",
                "description": "Run a bash command. Returns stdout and stderr.",
                "parameters": {"type": "object", "properties": {
                    "command": {"type": "string"},
                    "timeout_s": {"type": "integer", "description": "seconds before the command is killed (default 120; raise for builds, installs, or long runs)"},
                    "background": {"type": "boolean", "description": "return at once; output goes to a log file"}
                }, "required": ["command"]}
            }}, {"type": "function", "function": {
                "name": "view_image",
                "description": "Look at an image file (png, jpg, gif, webp) so you can read it yourself. The path is resolved in the same shell as bash. Prefer this over OCR.",
                "parameters": {"type": "object", "properties": {
                    "path": {"type": "string"}
                }, "required": ["path"]}
            }}]);
        }
        if let Some(eff) = self.cfg["reasoning_effort"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            body["reasoning_effort"] = json!(eff);
        }
        body
    }

    fn run_command_with_timeout(&self, c: &mut Command, stdin_bytes: &[u8], timeout: Duration) -> Result<CmdOut, String> {
        c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(unix)]
        c.process_group(0);
        #[cfg(windows)]
        c.creation_flags(win::CREATE_NEW_PROCESS_GROUP);
        let mut child = c.spawn().map_err(|e| format!("spawn_err:{}:{e}", e.kind() == io::ErrorKind::NotFound))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let input = stdin_bytes.to_vec();
        let w_thread = thread::spawn(move || {
            if let Some(mut s) = stdin {
                let _ = s.write_all(&input);
            }
        });
        let out_thread = thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut s) = stdout {
                let _ = s.read_to_end(&mut buf);
            }
            buf
        });
        let err_thread = thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut s) = stderr {
                let _ = s.read_to_end(&mut buf);
            }
            buf
        });
        let cancel_flag = self.cancel.clone();
        let use_global = self.use_global_cancel;
        let outcome = wait_with_timeout_poll(
            &mut child,
            timeout,
            &|| cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled()),
            || {},
        );
        let _ = w_thread.join();
        let out_bytes = out_thread.join().unwrap_or_default();
        let err_bytes = err_thread.join().unwrap_or_default();
        match outcome {
            WaitOutcome::Cancelled => Err("interrupted by user".into()),
            WaitOutcome::TimedOut => Err(format!("timed out after {}s", timeout.as_secs())),
            WaitOutcome::Exited(st) => Ok(CmdOut {
                code: st.code(),
                stdout: out_bytes,
                stderr: err_bytes,
            }),
        }
    }

    fn call_model_cmd(&mut self, argv: &[String], body: &Value) -> Result<Value, String> {
        let payload = serde_json::to_vec(body).map_err(|e| format!("serialize request: {e}"))?;
        let timeout = Duration::from_secs(self.cfg["request_timeout_s"].as_u64().unwrap_or(600).max(1));
        let mut last = String::new();
        for attempt in 0..4u64 {
            if self.cancelled() {
                return Err("interrupted by user".into());
            }
            if attempt > 0 {
                let cancel_flag = self.cancel.clone();
                let use_global = self.use_global_cancel;
                let ok = sleep_interruptible(Duration::from_millis(2u64.pow(attempt as u32) * self.retry_base_ms), &|| {
                    cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled())
                });
                if !ok {
                    return Err("interrupted by user".into());
                }
            }
            let mut c = Command::new(&argv[0]);
            c.args(&argv[1..]);
            if let Some(ref wd) = self.work_dir {
                c.current_dir(wd);
            }
            match self.run_command_with_timeout(&mut c, &payload, timeout) {
                Err(e) if e == "interrupted by user" => return Err(e),
                Err(e) => {
                    last = if let Some(rest) = e.strip_prefix("spawn_err:") {
                        let msg = rest.split_once(':').map(|x| x.1).unwrap_or(rest);
                        format!("cannot start model_cmd: {msg}")
                    } else {
                        format!("model_cmd {e}")
                    };
                }
                Ok(CmdOut { code: Some(0), stdout: out_bytes, .. }) => match serde_json::from_slice::<Value>(&out_bytes) {
                    Ok(v) => match validate_model_resp(v) {
                        Ok(ok_v) => return Ok(ok_v),
                        Err(e) => last = e,
                    },
                    Err(e) => last = format!("model_cmd invalid JSON: {e}"),
                },
                Ok(CmdOut { code, stdout: out_bytes, stderr: err_bytes }) => {
                    let err_s = String::from_utf8_lossy(&err_bytes);
                    let out_s = String::from_utf8_lossy(&out_bytes);
                    let detail = if err_s.trim().is_empty() { out_s.trim() } else { err_s.trim() };
                    last = format!("model_cmd exited {}: {}", code.unwrap_or(-1), truncate(detail, 600));
                    if code == Some(2) {
                        self.event("model_error", json!({"attempt": attempt, "error": last}));
                        return Err(last);
                    }
                }
            }
            self.event("model_error", json!({"attempt": attempt, "error": last}));
        }
        Err(last)
    }

    fn call_subscription_cli(&mut self, backend: SubBackend, sub_model: &str) -> Result<(Value, bool), String> {
        self.call_subscription_cli_with(backend, sub_model, None)
    }

    fn call_subscription_cli_with(&mut self, backend: SubBackend, sub_model: &str, cmd_override: Option<&[String]>) -> Result<(Value, bool), String> {
        let no_tools = self.cfg["no_tools"].as_bool() == Some(true);
        let effort = self.cfg["reasoning_effort"].as_str().unwrap_or("").trim().to_string();
        let timeout = Duration::from_secs(self.cfg["request_timeout_s"].as_u64().unwrap_or(600).max(1));
        let (sys_prompt, conv_prompt) = format_cli_messages(&self.msgs, no_tools);
        let schema_path = if matches!(backend, SubBackend::Codex | SubBackend::Agy) && !no_tools {
            if self.ephemeral {
                Some(env::temp_dir().join(format!("nib-cli-schema-{}-{}.json", process::id(), now_ms())))
            } else {
                Some(self.dir.join("cli-schema.json"))
            }
        } else {
            None
        };
        struct TempSchemaCleanup(Option<PathBuf>);
        impl Drop for TempSchemaCleanup {
            fn drop(&mut self) {
                if let Some(ref p) = self.0 {
                    let _ = fs::remove_file(p);
                }
            }
        }
        struct TempDirCleanup(Option<PathBuf>);
        impl Drop for TempDirCleanup {
            fn drop(&mut self) {
                if let Some(ref p) = self.0 {
                    let _ = fs::remove_dir_all(p);
                }
            }
        }
        let _cleanup = if let Some(ref p) = schema_path {
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
            fs::write(p, BASH_TOOL_SCHEMA_JSON).map_err(|e| format!("write schema file: {e}"))?;
            TempSchemaCleanup(self.ephemeral.then(|| p.clone()))
        } else {
            TempSchemaCleanup(None)
        };
        let (agy_dir, agy_settings_path, _agy_cleanup) = if backend == SubBackend::Agy {
            let seq = AGY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!("nib-agy-{}-{}-{seq}", process::id(), now_ms()));
            let agents_dir = dir.join(".agents").join("agents");
            fs::create_dir_all(&agents_dir).map_err(|e| format!("create agy agents dir: {e}"))?;
            fs::write(agents_dir.join("nib-bridge.md"), AGY_BRIDGE_AGENT_MD)
                .map_err(|e| format!("write nib-bridge.md: {e}"))?;
            fs::write(agents_dir.join("nib-plain.md"), AGY_PLAIN_AGENT_MD)
                .map_err(|e| format!("write nib-plain.md: {e}"))?;
            let sp = dir.join("settings.json");
            fs::write(&sp, AGY_DENY_SETTINGS_JSON).map_err(|e| format!("write agy settings: {e}"))?;
            (Some(dir.clone()), Some(sp), TempDirCleanup(Some(dir)))
        } else {
            (None, None, TempDirCleanup(None))
        };

        let (bin, extra_args): (String, Vec<String>) = if let Some(argv) = cmd_override.filter(|a| !a.is_empty()) {
            (argv[0].clone(), argv[1..].to_vec())
        } else {
            let b = match backend {
                SubBackend::Claude => env::var("NIB_CLAUDE_BIN").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "claude".into()),
                SubBackend::Agy => env::var("NIB_AGY_BIN").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "agy".into()),
                SubBackend::Codex => env::var("NIB_CODEX_BIN").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "codex".into()),
            };
            (b, vec![])
        };
        #[cfg(windows)]
        let is_batch = bin.to_ascii_lowercase().ends_with(".cmd") || bin.to_ascii_lowercase().ends_with(".bat");
        #[cfg(not(windows))]
        let is_batch = false;

        let mut last = String::new();
        let mut limited = false;
        let mut attempt = 0u64;
        loop {
            if self.cancelled() {
                return Err("interrupted by user".into());
            }
            let max_attempts = if limited { 5 } else { 3 };
            if attempt >= max_attempts {
                break;
            }
            if attempt > 0 {
                let delay_s = if limited {
                    (15 * 2u64.pow(attempt.min(3) as u32 - 1)).min(120)
                } else {
                    2u64.pow(attempt as u32)
                };
                let cancel_flag = self.cancel.clone();
                let use_global = self.use_global_cancel;
                if !sleep_interruptible(Duration::from_millis(delay_s * self.retry_base_ms), &|| {
                    cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled())
                }) {
                    return Err("interrupted by user".into());
                }
            }

            let mut c = Command::new(&bin);
            if !extra_args.is_empty() {
                c.args(&extra_args);
            }
            if let Some(ref wd) = self.work_dir {
                c.current_dir(wd);
            }
            let stdin_text = match backend {
                SubBackend::Claude => {
                    for k in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"] {
                        c.env_remove(k);
                    }
                    c.args([
                        "-p",
                        "--model",
                        sub_model,
                        "--tools",
                        "",
                        "--setting-sources",
                        "",
                        "--strict-mcp-config",
                        "--disable-slash-commands",
                        "--no-session-persistence",
                        "--output-format",
                        "json",
                    ]);
                    if !effort.is_empty() {
                        c.args(["--effort", &effort]);
                    }
                    if is_batch {
                        if !no_tools {
                            c.args(["--json-schema", BASH_TOOL_SCHEMA_JSON]);
                        }
                        format!("[SYSTEM]\n{sys_prompt}\n\n{conv_prompt}")
                    } else {
                        c.args(["--system-prompt", &sys_prompt]);
                        if !no_tools {
                            c.args(["--json-schema", BASH_TOOL_SCHEMA_JSON]);
                        }
                        conv_prompt.clone()
                    }
                }
                SubBackend::Agy => {
                    for k in ["GEMINI_API_KEY", "GOOGLE_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY", "OPENROUTER_API_KEY"] {
                        c.env_remove(k);
                    }
                    if let Some(ref ad) = agy_dir {
                        c.current_dir(ad);
                    }
                    let agent_name = if no_tools { "nib-plain" } else { "nib-bridge" };
                    c.args(["--agent", agent_name]);
                    if let Some(ref sp) = agy_settings_path {
                        c.arg("--settings").arg(sp);
                    }
                    let resolved = normalize_agy_model(sub_model, &effort);
                    c.args([
                        "--model",
                        &resolved,
                        "--input-format",
                        "stream-json",
                        "--output-format",
                        "stream-json",
                        "--disable-slash-commands",
                        "--print-timeout",
                        &format!("{}s", timeout.as_secs().max(1)),
                    ]);
                    if !effort.is_empty() {
                        c.args(["--effort", &effort]);
                    }
                    if let Some(ref sp) = schema_path {
                        c.arg("--json-schema").arg(sp);
                    }
                    let full = format!("{sys_prompt}\n\n{conv_prompt}");
                    format!("{}\n", json!({"event": "user", "message": {"content": full}}))
                }
                SubBackend::Codex => {
                    for k in ["OPENAI_API_KEY", "OPENAI_BASE_URL", "OPENAI_API_BASE"] {
                        c.env_remove(k);
                    }
                    c.args([
                        "exec",
                        "--sandbox",
                        "read-only",
                        "--skip-git-repo-check",
                        "--json",
                        "-m",
                        sub_model,
                    ]);
                    if !effort.is_empty() {
                        c.args(["-c", &format!("model_reasoning_effort=\"{effort}\"")]);
                    }
                    if let Some(ref sp) = schema_path {
                        c.arg("--output-schema").arg(sp);
                    }
                    c.arg("-");
                    format!("{sys_prompt}\n\n{conv_prompt}")
                }
            };

            match self.run_command_with_timeout(&mut c, stdin_text.as_bytes(), timeout) {
                Err(e) if e == "interrupted by user" => return Err(e),
                Err(e) => {
                    limited = false;
                    if let Some(rest) = e.strip_prefix("spawn_err:") {
                        let (not_found, msg) = rest.split_once(':').unwrap_or(("false", rest));
                        if not_found == "true" {
                            let hint = match backend {
                                SubBackend::Claude => "claude CLI not found on PATH (install Claude Code or run `claude login`)",
                                SubBackend::Agy => "agy CLI not found on PATH (install Antigravity CLI or run `agy`)",
                                SubBackend::Codex => "codex CLI not found on PATH (install Codex CLI or run `codex login`)",
                            };
                            return Err(format!("{hint}: {msg}"));
                        }
                        last = format!("cannot start {bin}: {msg}");
                    } else {
                        last = format!("{bin} {e}");
                    }
                }
                Ok(CmdOut { code: Some(0), stdout: out_bytes, .. }) => {
                    limited = false;
                    let out_s = String::from_utf8_lossy(&out_bytes);
                    match parse_subscription_output(backend, &out_s, no_tools) {
                        Ok(v) => return Ok((v, false)),
                        Err(e) => last = e,
                    }
                }
                Ok(CmdOut { code, stdout: out_bytes, stderr: err_bytes }) => {
                    let err_s = String::from_utf8_lossy(&err_bytes);
                    let out_s = String::from_utf8_lossy(&out_bytes);
                    let combined = format!("{}\n{}", err_s.trim(), out_s.trim());
                    let detail = combined.trim();
                    let low = detail.to_ascii_lowercase();
                    last = format!("{bin} exited {}: {}", code.unwrap_or(-1), truncate(detail, 600));
                    if low.contains("not logged in")
                        || low.contains("please login")
                        || low.contains("log in")
                        || low.contains("authentication required")
                        || low.contains("not authenticated")
                        || low.contains("unauthorized")
                        || low.contains("401")
                    {
                        self.event("model_error", json!({"attempt": attempt, "error": last}));
                        return Err(last);
                    }
                    limited = is_transient_rate_limit(&low);
                }
            }
            self.event("model_error", json!({"attempt": attempt, "error": last}));
            attempt += 1;
        }
        Err(last)
    }

    fn record_model_switch(&mut self, from: &str, to: &str, source: &str) {
        if from.is_empty() || from == to {
            return;
        }
        canonicalize_transcript_msgs(&mut self.msgs);
        let rec = json!({
            "t": now_ms() as u64,
            "turn": self.turn,
            "from": from,
            "to": to,
            "source": source,
            "tok_in": self.tok_in,
            "tok_cached": self.tok_cached,
            "tok_out": self.tok_out,
            "cost_usd": self.cost
        });
        self.model_switches.push(rec.clone());
        self.event("model_switch", rec);
    }

    fn call_model(&mut self) -> Result<(Value, bool), String> {
        let cur_model = self.cfg["model"].as_str().unwrap_or("");
        let is_anthropic = self.cfg["api_format"].as_str() == Some("anthropic");
        let is_sub = parse_subscription_model(cur_model).is_some();
        let (want_reasoning, _) = reasoning_history_policy(&self.cfg);
        canonicalize_transcript_msgs_with(&mut self.msgs, !is_anthropic && !is_sub && want_reasoning);
        let win = self.cfg["context_window"].as_u64().unwrap_or(0);
        if win > 0 && self.ctx * 4 > win * 3 {
            let n = elide_old(&mut self.msgs, 12);
            if n > 0 {
                self.event("elided", json!({"outputs": n, "ctx": self.ctx}));
            }
        }
        struct ThinkingIndicator {
            active: std::cell::Cell<bool>,
            reasoning_chars: std::cell::Cell<usize>,
            started: Instant,
            last_draw: std::cell::Cell<Option<Instant>>,
        }
        impl ThinkingIndicator {
            fn show(active: bool) -> Self {
                if active {
                    print!("\r\x1b[2m· thinking...\x1b[0m");
                    let _ = io::stdout().flush();
                }
                Self {
                    active: std::cell::Cell::new(active),
                    reasoning_chars: std::cell::Cell::new(0),
                    started: Instant::now(),
                    last_draw: std::cell::Cell::new(None),
                }
            }
            fn pulse_thinking(&self, chunk: &str) {
                if !self.active.get() {
                    return;
                }
                let chars = self.reasoning_chars.get() + chunk.chars().count();
                self.reasoning_chars.set(chars);
                let should_draw = match self.last_draw.get() {
                    None => true,
                    Some(prev) => prev.elapsed() >= Duration::from_millis(100),
                };
                if should_draw {
                    let secs = self.started.elapsed().as_secs_f64();
                    print!("\r\x1b[2K\x1b[2m· thinking ({secs:.1}s, {chars} chars)...\x1b[0m");
                    let _ = io::stdout().flush();
                    self.last_draw.set(Some(Instant::now()));
                }
            }
            fn clear(&self) {
                if self.active.get() {
                    print!("\r\x1b[2K");
                    let _ = io::stdout().flush();
                    self.active.set(false);
                }
            }
        }
        impl Drop for ThinkingIndicator {
            fn drop(&mut self) {
                self.clear();
            }
        }

        let mut indicator = ThinkingIndicator::show(self.interactive && self.color && io::stdout().is_terminal());
        if let Some(argv) = parse_model_cmd(&self.cfg["model_cmd"]) {
            let body = self.openai_req_body();
            let res = self.call_model_cmd(&argv, &body).map(|v| (v, false));
            indicator.clear();
            return res;
        }
        let req_model = self.cfg["model"].as_str().unwrap_or("").to_string();
        if let Some((backend, sub_model)) = parse_subscription_model(&req_model) {
            let res = self.call_subscription_cli(backend, &sub_model);
            indicator.clear();
            return res;
        }
        let is_anthropic = self.cfg["api_format"].as_str() == Some("anthropic");
        let base = self.cfg["api_base"].as_str().unwrap_or("");
        let mut want_stream = self.interactive || self.cfg["stream"].as_bool() == Some(true);
        let url = if is_anthropic {
            anthropic_url(base)
        } else {
            format!("{}/chat/completions", base.trim_end_matches('/'))
        };
        let key = env::var(self.cfg["api_key_env"].as_str().unwrap_or(DEFAULT_API_KEY_ENV)).unwrap_or_default();
        let mut last = String::new();
        // A rate limit (429) clears on the provider's clock, not ours: wait far longer
        // for it (Retry-After or 30s doubling to 5 min, 10 tries) than for a transient error.
        let mut limited = false;
        let mut retry_after_s: Option<u64> = None;
        let mut attempt = 0u64;
        loop {
            if self.cancelled() {
                return Err("interrupted by user".into());
            }
            let max_attempts = if limited { 10 } else { 4 };
            if attempt >= max_attempts {
                break;
            }
            if attempt > 0 {
                let s = if let Some(ra) = retry_after_s.take() {
                    ra
                } else if limited {
                    (30 * 2u64.pow(attempt.min(4) as u32 - 1)).min(300)
                } else {
                    2u64.pow(attempt as u32)
                };
                if self.interactive {
                    indicator.clear();
                    let note = format!("[retry {attempt}/{max_attempts} in {s}s: {}]", truncate(&last, 120));
                    if self.color {
                        println!("\x1b[2m{note}\x1b[0m");
                    } else {
                        println!("{note}");
                    }
                    let _ = io::stdout().flush();
                }
                let cancel_flag = self.cancel.clone();
                let use_global = self.use_global_cancel;
                if !sleep_interruptible(Duration::from_millis(s * self.retry_base_ms), &|| {
                    cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled())
                }) {
                    return Err("interrupted by user".into());
                }
                indicator = ThinkingIndicator::show(self.interactive && self.color && io::stdout().is_terminal());
            }
            let mut body = if is_anthropic {
                let model = self.cfg["model"].as_str().unwrap_or("");
                let max_tok = self.cfg["max_output_tokens"].as_u64().unwrap_or(16384);
                let cache = self.cfg["prompt_cache"].as_bool().unwrap_or(true);
                let no_tools = self.cfg["no_tools"].as_bool() == Some(true);
                openai_to_anthropic_req(model, max_tok, &self.msgs, cache, no_tools)
            } else {
                self.openai_req_body()
            };
            if want_stream {
                body["stream"] = json!(true);
                if !is_anthropic {
                    body["stream_options"] = json!({"include_usage": true});
                }
            }
            // Budget-aware timeout: never let one request run past max_minutes.
            let req_timeout = match self.request_timeout_for_budget() {
                Some(t) => t,
                None => {
                    last = "max_minutes budget exhausted during model request".to_string();
                    break;
                }
            };
            let agent = ureq::AgentBuilder::new().timeout(req_timeout).build();
            let mut req = agent.post(&url);
            if is_anthropic {
                req = req.set("anthropic-version", "2023-06-01");
                if !key.is_empty() {
                    req = req.set("x-api-key", &key);
                }
            } else if !key.is_empty() {
                req = req.set("Authorization", &format!("Bearer {key}"));
            }
            match req.send_json(&body) {
                Ok(r) => {
                    let is_sse = r.content_type().to_ascii_lowercase().contains("text/event-stream");
                    if is_sse {
                        let interactive = self.interactive;
                        let mut streamed = false;
                        let cancel_flag = self.cancel.clone();
                        let use_global = self.use_global_cancel;
                        let is_canc = || cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled());
                        let reader = BufReader::new(r.into_reader());
                        let is_anthropic_sse = is_anthropic;
                        let acp_sink = self.acp_sink.clone();
                        let parsed = if is_anthropic_sse {
                            parse_anthropic_sse(
                                reader,
                                &is_canc,
                                |chunk| {
                                    if let Some(ref sink) = acp_sink {
                                        sink.emit(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": chunk}}));
                                        streamed = true;
                                    } else if interactive {
                                        indicator.clear();
                                        print!("{chunk}");
                                        let _ = io::stdout().flush();
                                        streamed = true;
                                    }
                                },
                                |chunk| indicator.pulse_thinking(chunk),
                            )
                        } else {
                            parse_openai_sse(
                                reader,
                                &is_canc,
                                |chunk| {
                                    if let Some(ref sink) = acp_sink {
                                        sink.emit(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": chunk}}));
                                        streamed = true;
                                    } else if interactive {
                                        indicator.clear();
                                        print!("{chunk}");
                                        let _ = io::stdout().flush();
                                        streamed = true;
                                    }
                                },
                                |chunk| indicator.pulse_thinking(chunk),
                            )
                        };
                        match parsed {
                            Ok((_, true)) => return Err("interrupted by user".into()),
                            Ok((v, false)) => return Ok((v, streamed)),
                            Err(e) => last = e,
                        }
                    } else {
                        match r.into_json::<Value>() {
                            Ok(v) => {
                                if is_anthropic {
                                    if v.get("error").is_some_and(|e| !e.is_null()) || v["type"].as_str() == Some("error") {
                                        let msg = v["error"]["message"].as_str().map(String::from).unwrap_or_else(|| v.to_string());
                                        last = format!("model error: {}", truncate(&msg, 600));
                                    } else {
                                        return Ok((anthropic_to_openai_resp(&v), false));
                                    }
                                } else {
                                    match validate_model_resp(v) {
                                        Ok(ok_v) => return Ok((ok_v, false)),
                                        Err(e) => last = e,
                                    }
                                }
                            }
                            Err(e) => last = format!("bad response body: {e}"),
                        }
                    }
                }
                Err(ureq::Error::Status(code, r)) => {
                    if code == 400 && want_stream {
                        want_stream = false;
                        continue;
                    }
                    retry_after_s = if code == 429 { parse_retry_after(r.header("retry-after")) } else { None };
                    let t = r.into_string().unwrap_or_default();
                    last = format!("HTTP {code}: {}", truncate(&t, 600));
                    limited = code == 429;
                    if code < 500 && code != 429 && code != 408 {
                        break;
                    }
                }
                Err(e) => {
                    retry_after_s = None;
                    last = format!("{e}");
                }
            }
            self.event("model_error", json!({"attempt": attempt, "error": last}));
            attempt += 1;
        }
        Err(last)
    }

    fn handle_interrupt(&mut self) -> bool {
        if !(self.interactive || self.use_global_cancel) || !self.cancelled() {
            return false;
        }
        repair_pairs(&mut self.msgs);
        self.event("interrupted", json!({}));
        self.save("idle");
        clear_cancelled();
        self.cancel.store(false, Ordering::SeqCst);
        if self.acp_sink.is_some() {
            return true;
        }
        if self.interactive {
            println!("\n[interrupted — ready for next prompt]");
        } else {
            println!("\n[interrupted]");
        }
        true
    }

    fn request_timeout_for_budget(&self) -> Option<Duration> {
        let base = self.cfg["request_timeout_s"].as_u64().unwrap_or(600).max(1) as f64;
        let max_min = self.cfg["max_minutes"].as_f64().unwrap_or(0.0);
        budget_request_timeout(base, max_min, self.start.elapsed().as_secs_f64())
    }

    fn run(&mut self) -> i32 {
        let max_turns = self.cfg["max_turns"].as_u64().unwrap_or(200);
        let max_cost = self.cfg["max_cost_usd"].as_f64().unwrap_or(0.0);
        let max_min = self.cfg["max_minutes"].as_f64().unwrap_or(0.0);
        let start_turn = self.turn;
        let step_turns = self.cfg["step_turns"].as_u64().filter(|&n| n > 0);
        self.save("running");
        loop {
            if self.handle_interrupt() {
                return 130;
            }
            if let Some(w) = self.reload_if_edited() {
                self.msgs.push(w);
            }
            self.drain_inbox();
            let over = if step_turns.is_some_and(|st| self.turn.saturating_sub(start_turn) >= st) {
                Some("step_turns")
            } else if max_turns > 0 && self.turn >= max_turns {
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
                if why == "step_turns" {
                    self.save("idle");
                    eprintln!("nib: paused at {why} {}", self.meter());
                    return 0;
                }
                self.save(if self.interactive { "idle" } else { "limit" });
                eprintln!("nib: stopped at {why} {}", self.meter());
                return 2;
            }
            self.turn += 1;
            let (resp, streamed) = match self.call_model() {
                Ok(v) => v,
                Err(e) => {
                    if self.handle_interrupt() {
                        return 130;
                    }
                    self.event("stop", json!({"reason": "model_error", "error": e}));
                    self.save(if self.interactive { "idle" } else { "error" });
                    eprintln!("nib: model call failed: {e}");
                    return 1;
                }
            };
            if self.interactive && streamed {
                println!();
            }
            let u = &resp["usage"];
            let (pi, po) = (u["prompt_tokens"].as_u64().unwrap_or(0), u["completion_tokens"].as_u64().unwrap_or(0));
            let pc = u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
            let cur_model = self.cfg["model"].as_str().unwrap_or("").to_string();
            let turn_cost = compute_turn_cost(&self.cfg, &cur_model, u, pi, po);
            self.tok_in += pi;
            self.tok_out += po;
            self.tok_cached += pc;
            self.ctx = pi + po;
            self.cost += turn_cost;
            let entry = self.by_model.entry(cur_model.clone()).or_default();
            entry.turns += 1;
            entry.tok_in += pi;
            entry.tok_cached += pc;
            entry.tok_out += po;
            entry.cost_usd += turn_cost;
            let finish = resp["choices"][0]["finish_reason"].as_str().unwrap_or("").to_string();
            let m = &resp["choices"][0]["message"];
            let content = m["content"].as_str().unwrap_or("").to_string();
            let no_tools = self.cfg["no_tools"].as_bool() == Some(true);
            let mut calls = if no_tools {
                vec![]
            } else {
                m["tool_calls"].as_array().cloned().unwrap_or_default()
            };
            // Some small models write the tool call as text. Recover the command, or say nothing ran.
            let textual = !no_tools && calls.is_empty() && (content.contains("<function=") || content.contains("tool_call>"));
            if textual {
                if let Some(cmd) = text_call(&content) {
                    let args = json!({"command": cmd}).to_string();
                    calls.push(json!({"id": format!("text-{}", self.turn), "type": "function",
                        "function": {"name": "bash", "arguments": args}}));
                }
            }
            let mut am = json!({"role": "assistant", "content": content});
            if let Some(r) = m["reasoning_content"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| m["reasoning"].as_str().filter(|s| !s.is_empty()))
            {
                am["reasoning_content"] = json!(r);
            }
            if !calls.is_empty() {
                am["tool_calls"] = json!(calls);
            }
            let am_saved = am.clone();
            self.msgs.push(am);
            self.event("assistant", json!({"model": cur_model, "content": content, "calls": calls.len(), "in": pi, "cached": pc, "out": po, "cost_usd": turn_cost}));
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
                let cancel_flag = self.cancel.clone();
                let use_global = self.use_global_cancel;
                let _ = sleep_interruptible(Duration::from_millis(10 * self.empties * self.retry_base_ms), &|| {
                    cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled())
                });
                continue;
            }
            self.empties = 0;
            if calls.is_empty() {
                self.event("stop", json!({"reason": "done"}));
                if self.acp_sink.is_some() {
                    if !streamed && !content.trim().is_empty() {
                        self.emit_acp(json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": content}
                        }));
                    }
                    self.save("idle");
                } else if self.interactive {
                    if !streamed && !content.trim().is_empty() {
                        println!("{content}");
                    }
                    self.save("idle");
                } else {
                    self.save("done");
                    println!("{content}");
                    eprintln!("nib: done {}", self.meter());
                }
                return 0;
            }
            self.save("running");
            let n = calls.len();
            let mut results = Vec::with_capacity(n);
            let mut pending_images: Vec<(String, String)> = Vec::new();
            for (i, call) in calls.iter().enumerate() {
                let f = &call["function"];
                let call_id = call["id"].as_str().unwrap_or("call_0").to_string();
                let args = match &f["arguments"] {
                    Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::Null),
                    v => v.clone(),
                };
                let t0 = Instant::now();
                let mut out = if f["name"].as_str() == Some("view_image") {
                    match self.load_image(&args) {
                        Ok((mime, b64, note)) => {
                            pending_images.push((mime, b64));
                            note
                        }
                        Err(e) => e,
                    }
                } else if f["name"].as_str() != Some("bash") {
                    format!("error: unknown tool {}; tools are bash and view_image", f["name"])
                } else if args.is_null() {
                    "error: arguments were not valid JSON".to_string()
                } else {
                    let cmd_preview = args["command"].as_str().unwrap_or("").to_string();
                    if self.acp_sink.is_some() {
                        self.emit_acp(json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": call_id,
                            "title": format!("bash: {}", truncate(&cmd_preview, 80)),
                            "kind": "execute",
                            "status": "in_progress",
                            "rawInput": {"command": cmd_preview}
                        }));
                    } else if !self.quiet && !self.interactive {
                        eprintln!("$ {}", truncate(&cmd_preview, 300));
                    }
                    let mut o = self.bash(&args);
                    // a model stuck on one command gets told so; the same input will not give a new result
                    let cmd = args["command"].as_str().unwrap_or("").to_string();
                    if cmd == self.last_cmd {
                        self.repeats += 1;
                        if self.repeats >= 3 {
                            o.push_str(&format!("\n[nib] this exact command has now run {} times in a row. Repeating it will not change the result; run a different command.", self.repeats + 1));
                        }
                    } else {
                        self.last_cmd = cmd;
                        self.repeats = 0;
                    }
                    o
                };
                if self.acp_sink.is_some() {
                    let status = if out.contains("[exit ") || out.starts_with("error:") { "failed" } else { "completed" };
                    self.emit_acp(json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id,
                        "status": status,
                        "content": [{"type": "content", "content": {"type": "text", "text": out}}],
                        "rawOutput": {"output": out}
                    }));
                }
                self.event("tool", json!({"command": args["command"], "ms": t0.elapsed().as_millis() as u64, "bytes": out.len()}));
                if i + 1 == n {
                    out.push('\n');
                    out.push_str(&self.meter());
                }
                results.push((call["id"].clone(), out));
                if (self.interactive || self.use_global_cancel) && self.cancelled() {
                    break;
                }
            }
            let edit_warn = self.reload_if_edited();
            let has_inflight_call = self.msgs.last().and_then(|m| m["tool_calls"].as_array()).is_some_and(|tcs| {
                calls.iter().all(|c| tcs.iter().any(|tc| tc["id"] == c["id"]))
            });
            if !has_inflight_call {
                self.msgs.push(am_saved);
            }
            for (id, out) in results {
                self.msgs.push(json!({"role": "tool", "tool_call_id": id, "content": out}));
            }
            if !pending_images.is_empty() {
                // tool messages carry text only, so images ride in a user message right after them
                let mut parts = vec![json!({"type": "text", "text": "[nib] image(s) from view_image:"})];
                for (mime, b64) in pending_images {
                    parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{b64}")}}));
                }
                self.msgs.push(json!({"role": "user", "content": parts}));
            }
            if let Some(w) = edit_warn {
                self.msgs.push(w);
            }
            if self.handle_interrupt() {
                return 130;
            }
            if !self.quiet && !self.interactive {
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
    if pid <= 0 {
        return false;
    }
    #[cfg(unix)]
    {
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }
    #[cfg(windows)]
    {
        u32::try_from(pid).is_ok_and(win::is_alive)
    }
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
    (
        "edit",
        "#!/bin/sh\n# nib scaffold: atomically inspect or edit an agent's transcript under lock.\nexec \"$NIB_BIN\" _edit \"$@\"\n",
    ),
    (
        "say",
        r##"#!/bin/sh
# nib scaffold: single-reply non-agentic plain-text writer (no bash tool exposed).
# Usage: nib say [-m MODEL] [-f CTX_FILE ...] [-o OUT_FILE] [--append|--no-append] [-q] <prompt|->
set -eu
model=""
out=""
append=1
quiet=0
ctx_files=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -m|--model)
      [ "$#" -ge 2 ] || { echo "usage: nib say [-m MODEL] [-f FILE] [-o OUT] <prompt|->" >&2; exit 2; }
      model="$2"; shift 2 ;;
    -f|--file)
      [ "$#" -ge 2 ] || { echo "usage: nib say [-m MODEL] [-f FILE] [-o OUT] <prompt|->" >&2; exit 2; }
      ctx_files="${ctx_files}${ctx_files:+
}$2"; shift 2 ;;
    -o|--out)
      [ "$#" -ge 2 ] || { echo "usage: nib say [-m MODEL] [-f FILE] [-o OUT] <prompt|->" >&2; exit 2; }
      out="$2"; shift 2 ;;
    --append) append=1; shift ;;
    --no-append) append=0; shift ;;
    -q|--quiet) quiet=1; shift ;;
    --) shift; break ;;
    -h|--help)
      echo "usage: nib say [-m MODEL] [-f FILE ...] [-o OUT_FILE] [--append|--no-append] [-q] <prompt|->"
      exit 0 ;;
    *) break ;;
  esac
done

prompt="$*"
if [ "$prompt" = "-" ] || { [ -z "$prompt" ] && [ ! -t 0 ]; }; then
  prompt="$(cat)"
fi
if [ -z "$prompt" ]; then
  echo "usage: nib say [-m MODEL] [-f FILE ...] [-o OUT_FILE] <prompt|->" >&2
  exit 2
fi

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
printf '%s\n' "$prompt" > "$tmp"
if [ -n "$ctx_files" ]; then
  printf '%s\n' "$ctx_files" | while IFS= read -r f; do
    [ -n "$f" ] || continue
    printf '\n<context file="%s">\n' "$f" >> "$tmp"
    cat "$f" >> "$tmp"
    printf '\n</context>\n' >> "$tmp"
  done
fi

set -- _run --no-tools
if [ -n "$model" ]; then
  set -- "$@" -m "$model"
fi
set -- "$@" -

if [ "$quiet" -eq 1 ]; then
  reply="$(NIB_QUIET=1 "$NIB_BIN" "$@" < "$tmp")"
else
  reply="$("$NIB_BIN" "$@" < "$tmp")"
fi

if [ -n "$out" ]; then
  mkdir -p "$(dirname "$out")"
  if [ "$append" -eq 1 ]; then
    printf '%s\n' "$reply" >> "$out"
  else
    printf '%s\n' "$reply" > "$out"
  fi
fi
printf '%s\n' "$reply"
"##,
    ),
];

/// Skills are plain folders: DIR/NAME/SKILL.md with optional `name:` and
/// `description:` frontmatter lines. Only one line per skill reaches the
/// model; it reads the file itself when the work matches. Project skills
/// shadow home skills of the same name.
fn find_skills(root: &Path, home: Option<&Path>) -> Vec<(String, String, PathBuf)> {
    let mut out: Vec<(String, String, PathBuf)> = vec![];
    let mut dirs = vec![root.join(".nib").join("skills")];
    if let Some(h) = home {
        dirs.push(h.join(".config").join("nib").join("skills"));
    }
    for d in dirs {
        let mut found = vec![];
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path().join("SKILL.md");
            let Ok(text) = fs::read_to_string(&p) else { continue };
            let mut name = e.file_name().to_string_lossy().to_string();
            let mut desc = String::new();
            if let Some(fm) = text.strip_prefix("---").and_then(|t| t.split("\n---").next()) {
                for l in fm.lines() {
                    if let Some(v) = l.strip_prefix("name:") {
                        name = v.trim().trim_matches('"').to_string();
                    } else if let Some(v) = l.strip_prefix("description:") {
                        desc = v.trim().trim_matches('"').to_string();
                    }
                }
            }
            if desc.is_empty() {
                desc = text.lines().find(|l| !l.trim().is_empty() && !l.starts_with("---") && !l.starts_with('#')).unwrap_or("").trim().to_string();
            }
            if !out.iter().any(|s| s.0 == name) {
                found.push((name, truncate(&desc, 300), p));
            }
        }
        found.sort();
        out.extend(found);
    }
    out
}

fn skills_block(skills: &[(String, String, PathBuf)]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut s = String::from("Skills are available. Each is a file of tested instructions; read it with your shell before doing work it covers.\n");
    for (n, d, p) in skills {
        s.push_str(&format!("- {n}: {d} ({})\n", p.display()));
    }
    s.push('\n');
    s
}

fn write_nib_agents_md(root: &Path) {
    let p = root.join(".nib/AGENTS.md");
    if p.exists() {
        return; // never clobber a project's edits
    }
    let _ = fs::write(p, NIB_AGENTS_MD);
}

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
            #[cfg(unix)]
            let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o755));
        }
    }
}

#[cfg(unix)]
fn find_bin_override(root: &Path, cmd: &str) -> Option<PathBuf> {
    let script = root.join(".nib/bin").join(cmd);
    let meta = fs::metadata(&script).ok()?;
    (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(script)
}

#[cfg(windows)]
fn find_bin_override(root: &Path, cmd: &str) -> Option<PathBuf> {
    let bin = root.join(".nib/bin");
    ["exe", "cmd", "bat"]
        .into_iter()
        .map(|ext| bin.join(format!("{cmd}.{ext}")))
        .find(|p| p.is_file())
}

/// If .nib/bin/<cmd> is an executable file, run it instead of the built-in and
/// return its exit code. $NIB_BIN points at the real binary so the script can
/// call the kernel (_run, _ls, ...). None means fall back to the built-in.
fn bin_dispatch(root: &Path, cmd: &str, args: &[String]) -> Option<i32> {
    let script = find_bin_override(root, cmd)?;
    let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("nib"));
    let mut c = Command::new(&script);
    c.args(args).env("NIB_BIN", &exe).env("NIB_ROOT", root);
    if let Some(bindir) = exe.parent() {
        c.env("PATH", prepend_path(bindir));
    }
    Some(c.status().ok()?.code().unwrap_or(1))
}

fn init_root_from(cwd: &Path, env_root: Option<&str>) -> PathBuf {
    match env_root.filter(|s| !s.is_empty()) {
        Some(r) => PathBuf::from(r),
        None => cwd.to_path_buf(),
    }
}

fn cmd_init(root: &Path) {
    let d = root.join(".nib");
    fs::create_dir_all(d.join("agents")).unwrap_or_else(|e| die(&format!("cannot create .nib: {e}")));
    let c = d.join("config.json");
    if !c.exists() {
        let _ = fs::write(&c, serde_json::to_string_pretty(&defaults()).unwrap());
    }
    write_scaffold(root);
    write_nib_agents_md(root);
    println!("{}", d.display());
}

fn build_initial_messages(root: &Path, cfg: &Value, name: &str, tpath: &Path, goal_text: &str) -> Vec<Value> {
    if cfg["no_tools"].as_bool() == Some(true) {
        return vec![
            json!({"role": "system", "content": NO_TOOLS_PROMPT}),
            json!({"role": "user", "content": goal_text.trim()}),
        ];
    }
    let custom = fs::read_to_string(root.join(".nib/prompt.md")).ok();
    let default_t = cfg["timeout_s"].as_u64().unwrap_or(120);
    let max_t = cfg["max_timeout_s"].as_u64().unwrap_or(3600);
    let sys = custom
        .as_deref()
        .unwrap_or(PROMPT)
        .replace("{transcript}", &tpath.to_string_lossy())
        .replace("{nibdir}", &root.join(".nib").to_string_lossy())
        .replace("{timeout_s}", &default_t.to_string())
        .replace("{max_timeout_s}", &max_t.to_string());
    let mut first = String::new();
    if let Ok(a) = fs::read_to_string(root.join("AGENTS.md")) {
        first.push_str(a.trim());
        first.push_str("\n\n");
    }
    if cfg["skills"].as_str() != Some("off") {
        let home = home_dir();
        first.push_str(&skills_block(&find_skills(root, home.as_deref())));
    }
    // With a custom shell the commands run somewhere else, so the host path would mislead.
    if cfg["shell"].as_array().is_none_or(|a| a.is_empty()) {
        first.push_str(&format!("You are agent \"{name}\". Working directory: {}\n\nGoal: {}", root.display(), goal_text.trim()));
    } else {
        first.push_str(&format!("You are agent \"{name}\".\n\nGoal: {}", goal_text.trim()));
    }
    vec![json!({"role": "system", "content": sys}), json!({"role": "user", "content": first})]
}

fn check_model_configured(cfg: &Value) {
    if cfg["model"].as_str().unwrap_or("").is_empty() && parse_model_cmd(&cfg["model_cmd"]).is_none() {
        die("no model set. Run `nib setup` or set one:\n  nib setup              auto-detect signed-in CLIs & API keys\n  NIB_MODEL=claude/claude-opus-5-5 nib \"fix tests\"  (Claude Pro/Max CLI)\n  NIB_MODEL=agy/gemini-4-carbon nib \"fix tests\"     (Antigravity CLI)\n  NIB_MODEL=codex/gpt-6.2-astra nib \"fix tests\"     (Codex / ChatGPT CLI)\n  ANTHROPIC_API_KEY=...  NIB_MODEL=claude-sonnet-5-5 nib \"fix tests\"\n  OPENAI_API_KEY=...     NIB_MODEL=gpt-6.2-astra nib \"fix tests\"\n  OPENROUTER_API_KEY=... NIB_MODEL=anthropic/claude-opus-5-5 nib \"fix tests\"\n  ZAI_API_KEY=...        NIB_MODEL=glm-5.4 nib \"fix tests\"\n  NIB_API_BASE=http://127.0.0.1:11434/v1 NIB_MODEL=qwen3 nib \"fix tests\"");
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DetectedModel {
    id: String,
    provider: String,
    label: String,
    api_base: Option<String>,
    api_key_env: Option<String>,
    api_format: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DetectedProvider {
    id: String,
    name: String,
    ready: bool,
    detail: String,
    models: Vec<DetectedModel>,
}

fn find_bin_in_path(bin: &str, path_env: Option<&str>) -> Option<String> {
    let p = Path::new(bin);
    if bin.contains('/') || bin.contains('\\') {
        return p.is_file().then(|| bin.to_string());
    }
    let sep = if cfg!(windows) { ';' } else { ':' };
    for dir in path_env.unwrap_or("").split(sep).filter(|s| !s.is_empty()) {
        let cand = Path::new(dir).join(bin);
        if cand.is_file() {
            return Some(cand.to_string_lossy().into_owned());
        }
        #[cfg(windows)]
        for ext in ["exe", "cmd", "bat"] {
            let cw = Path::new(dir).join(format!("{bin}.{ext}"));
            if cw.is_file() {
                return Some(cw.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn file_non_empty(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 2)
}

fn normalize_ollama_base(raw: Option<String>) -> String {
    let host = raw.unwrap_or_default();
    let t = host.trim().trim_end_matches('/');
    if t.is_empty() {
        return "http://127.0.0.1:11434".into();
    }
    if t.starts_with("http://") || t.starts_with("https://") {
        t.to_string()
    } else {
        format!("http://{t}")
    }
}

fn real_check_cli_auth(kind: &str, bin: &str) -> bool {
    match kind {
        "claude" => {
            let mut c = Command::new(bin);
            c.args(["auth", "status"]);
            for k in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"] {
                c.env_remove(k);
            }
            c.output().is_ok_and(|o| {
                let s = String::from_utf8_lossy(&o.stdout);
                s.contains("\"loggedIn\":true") || s.contains("\"loggedIn\": true")
            })
        }
        "codex" => {
            let mut c = Command::new(bin);
            c.args(["login", "status"]);
            for k in ["OPENAI_API_KEY", "OPENAI_BASE_URL", "OPENAI_API_BASE"] {
                c.env_remove(k);
            }
            c.stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
        }
        _ => false,
    }
}

fn real_probe_ollama(host: &str) -> Vec<String> {
    let url = format!("{}/api/tags", host.trim_end_matches('/'));
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_millis(300)).build();
    let Ok(resp) = agent.get(&url).call() else {
        return vec![];
    };
    let Ok(v) = resp.into_json::<Value>() else {
        return vec![];
    };
    v["models"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["name"].as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn detect_providers_with(
    get_env: &dyn Fn(&str) -> Option<String>,
    home: Option<&Path>,
    path_env: Option<&str>,
    check_cli_auth: &dyn Fn(&str, &str) -> bool,
    probe_ollama: &dyn Fn(&str) -> Vec<String>,
) -> Vec<DetectedProvider> {
    let mut out = Vec::new();
    let has_env = |k: &str| get_env(k).is_some_and(|v| !v.is_empty());

    // 1. Claude Code CLI subscription
    let claude_bin = get_env("NIB_CLAUDE_BIN")
        .filter(|s| !s.is_empty())
        .and_then(|b| find_bin_in_path(&b, path_env))
        .or_else(|| find_bin_in_path("claude", path_env));
    let claude_file_auth = home.is_some_and(|h| {
        file_non_empty(&h.join(".claude/.credentials.json"))
            || fs::read_to_string(h.join(".claude.json"))
                .is_ok_and(|s| s.contains("oauthAccount") || s.contains("claudeAiOauth"))
    });
    let claude_ready = claude_bin.as_ref().is_some_and(|b| claude_file_auth || check_cli_auth("claude", b));
    let claude_detail = if claude_ready {
        "signed in (subscription CLI, API keys stripped)".into()
    } else if claude_bin.is_some() {
        "CLI installed; run `claude login`".into()
    } else {
        "not installed".into()
    };
    out.push(DetectedProvider {
        id: "claude".into(),
        name: "Claude Code (Pro / Max)".into(),
        ready: claude_ready,
        detail: claude_detail,
        models: if claude_ready {
            vec![
                DetectedModel { id: "claude/claude-opus-5-5".into(), provider: "claude".into(), label: "Claude Opus 5.5 via Claude subscription".into(), api_base: None, api_key_env: None, api_format: None },
                DetectedModel { id: "claude/claude-sonnet-5-5".into(), provider: "claude".into(), label: "Claude Sonnet 5.5 via Claude subscription".into(), api_base: None, api_key_env: None, api_format: None },
            ]
        } else {
            vec![]
        },
    });

    // 2. Antigravity CLI subscription
    let agy_bin = get_env("NIB_AGY_BIN")
        .filter(|s| !s.is_empty())
        .and_then(|b| find_bin_in_path(&b, path_env))
        .or_else(|| find_bin_in_path("agy", path_env));
    let agy_file_auth = home.is_some_and(|h| {
        file_non_empty(&h.join(".gemini/antigravity-cli/antigravity-oauth-token"))
            || h.join(".gemini/antigravity-cli/jetski_state.pbtxt").is_file()
    });
    let agy_ready = agy_bin.is_some() && agy_file_auth;
    let agy_detail = if agy_ready {
        "signed in (subscription CLI, API keys stripped)".into()
    } else if agy_bin.is_some() {
        "CLI installed; sign in via `agy`".into()
    } else {
        "not installed".into()
    };
    out.push(DetectedProvider {
        id: "agy".into(),
        name: "Antigravity CLI".into(),
        ready: agy_ready,
        detail: agy_detail,
        models: if agy_ready {
            vec![
                DetectedModel { id: "agy/gemini-4-carbon".into(), provider: "agy".into(), label: "Gemini 4 Carbon via Antigravity".into(), api_base: None, api_key_env: None, api_format: None },
                DetectedModel { id: "agy/gemini-4-neon".into(), provider: "agy".into(), label: "Gemini 4 Neon via Antigravity".into(), api_base: None, api_key_env: None, api_format: None },
                DetectedModel { id: "agy/claude-opus-5-5".into(), provider: "agy".into(), label: "Claude Opus 5.5 via Antigravity".into(), api_base: None, api_key_env: None, api_format: None },
                DetectedModel { id: "agy/claude-sonnet-5-5".into(), provider: "agy".into(), label: "Claude Sonnet 5.5 via Antigravity".into(), api_base: None, api_key_env: None, api_format: None },
            ]
        } else {
            vec![]
        },
    });

    // 3. Codex CLI subscription
    let codex_bin = get_env("NIB_CODEX_BIN")
        .filter(|s| !s.is_empty())
        .and_then(|b| find_bin_in_path(&b, path_env))
        .or_else(|| find_bin_in_path("codex", path_env));
    let codex_file_auth = home.is_some_and(|h| file_non_empty(&h.join(".codex/auth.json")));
    let codex_ready = codex_bin.as_ref().is_some_and(|b| codex_file_auth || check_cli_auth("codex", b));
    let codex_detail = if codex_ready {
        "signed in (subscription CLI, API keys stripped)".into()
    } else if codex_bin.is_some() {
        "CLI installed; run `codex login`".into()
    } else {
        "not installed".into()
    };
    out.push(DetectedProvider {
        id: "codex".into(),
        name: "OpenAI Codex (ChatGPT)".into(),
        ready: codex_ready,
        detail: codex_detail,
        models: if codex_ready {
            vec![
                DetectedModel { id: "codex/gpt-6.2-astra".into(), provider: "codex".into(), label: "GPT-6.2-astra via Codex subscription".into(), api_base: None, api_key_env: None, api_format: None },
                DetectedModel { id: "codex/gpt-6.2-sol".into(), provider: "codex".into(), label: "GPT-6.2-sol via Codex subscription".into(), api_base: None, api_key_env: None, api_format: None },
            ]
        } else {
            vec![]
        },
    });

    // 4-9. API Key providers
    struct ApiSpec<'a> {
        id: &'a str,
        name: &'a str,
        env_key: &'a str,
        base: &'a str,
        fmt: &'a str,
        models: &'a [(&'a str, &'a str)],
    }
    let api_specs: &[ApiSpec<'_>] = &[
        ApiSpec { id: "openrouter", name: "OpenRouter", env_key: "OPENROUTER_API_KEY", base: "https://openrouter.ai/api/v1", fmt: "openai", models: &[
            ("anthropic/claude-opus-5-5", "Claude Opus 5.5 on OpenRouter"),
            ("anthropic/claude-sonnet-5-5", "Claude Sonnet 5.5 on OpenRouter"),
            ("openai/gpt-6.2-astra", "GPT-6.2-astra on OpenRouter"),
            ("google/gemini-4-carbon", "Gemini 4 Carbon on OpenRouter"),
        ]},
        ApiSpec { id: "anthropic", name: "Anthropic API", env_key: "ANTHROPIC_API_KEY", base: "https://api.anthropic.com/v1", fmt: "anthropic", models: &[
            ("claude-opus-5-5", "Claude Opus 5.5 direct API"),
            ("claude-sonnet-5-5", "Claude Sonnet 5.5 direct API"),
        ]},
        ApiSpec { id: "openai", name: "OpenAI API", env_key: "OPENAI_API_KEY", base: "https://api.openai.com/v1", fmt: "openai", models: &[
            ("gpt-6.2-astra", "GPT-6.2-astra direct API"),
        ]},
        ApiSpec { id: "gemini", name: "Gemini API", env_key: "GEMINI_API_KEY", base: "https://generativelanguage.googleapis.com/v1beta/openai", fmt: "openai", models: &[
            ("gemini-4-carbon", "Gemini 4 Carbon API"),
        ]},
        ApiSpec { id: "deepseek", name: "DeepSeek API", env_key: "DEEPSEEK_API_KEY", base: "https://api.deepseek.com/v1", fmt: "openai", models: &[
            ("deepseek-chat", "DeepSeek Chat"),
            ("deepseek-reasoner", "DeepSeek Reasoner"),
        ]},
        ApiSpec { id: "zai", name: "Z.ai / GLM", env_key: "ZAI_API_KEY", base: "https://api.z.ai/api/coding/paas/v4", fmt: "openai", models: &[
            ("glm-5.4", "GLM 5.4 Coding Plan"),
        ]},
    ];
    for spec in api_specs {
        let ready = has_env(spec.env_key);
        out.push(DetectedProvider {
            id: spec.id.into(),
            name: spec.name.into(),
            ready,
            detail: if ready { format!("{} set", spec.env_key) } else { format!("set {}", spec.env_key) },
            models: if ready {
                spec.models
                    .iter()
                    .map(|(mid, lbl)| DetectedModel {
                        id: (*mid).into(),
                        provider: spec.id.into(),
                        label: (*lbl).into(),
                        api_base: Some(spec.base.into()),
                        api_key_env: Some(spec.env_key.into()),
                        api_format: Some(spec.fmt.into()),
                    })
                    .collect()
            } else {
                vec![]
            },
        });
    }

    // 10. Local Ollama
    let ollama_host = normalize_ollama_base(get_env("OLLAMA_HOST"));
    let ollama_models = if get_env("NIB_SKIP_OLLAMA").as_deref() == Some("1") {
        vec![]
    } else {
        probe_ollama(&ollama_host)
    };
    let ollama_ready = !ollama_models.is_empty();
    let ollama_v1 = format!("{}/v1", ollama_host.trim_end_matches('/'));
    out.push(DetectedProvider {
        id: "ollama".into(),
        name: "Ollama (local)".into(),
        ready: ollama_ready,
        detail: if ollama_ready {
            format!("{} models at {ollama_host}", ollama_models.len())
        } else {
            format!("no models detected at {ollama_host}")
        },
        models: ollama_models
            .into_iter()
            .map(|m| DetectedModel {
                label: format!("{m} via local Ollama"),
                id: m,
                provider: "ollama".into(),
                api_base: Some(ollama_v1.clone()),
                api_key_env: Some(String::new()),
                api_format: Some("openai".into()),
            })
            .collect(),
    });
    out
}

fn detect_providers() -> Vec<DetectedProvider> {
    let home = home_dir();
    let path_env = env::var("PATH").ok();
    detect_providers_with(
        &|k| env::var(k).ok(),
        home.as_deref(),
        path_env.as_deref(),
        &real_check_cli_auth,
        &real_probe_ollama,
    )
}

fn ready_models(providers: &[DetectedProvider]) -> Vec<DetectedModel> {
    providers.iter().filter(|p| p.ready).flat_map(|p| p.models.iter().cloned()).collect()
}

fn apply_model_choice(cfg: &mut Value, choice: &DetectedModel) {
    cfg["model"] = json!(choice.id);
    if parse_subscription_model(&choice.id).is_some() {
        cfg["api_base"] = json!(DEFAULT_API_BASE);
        cfg["api_key_env"] = json!(DEFAULT_API_KEY_ENV);
        cfg["api_format"] = json!("openai");
        return;
    }
    if let Some(ref b) = choice.api_base {
        cfg["api_base"] = json!(b);
    }
    if let Some(ref k) = choice.api_key_env {
        cfg["api_key_env"] = json!(if k.is_empty() { DEFAULT_API_KEY_ENV } else { k });
    }
    if let Some(ref f) = choice.api_format {
        cfg["api_format"] = json!(f);
    }
    resolve_provider(cfg, &|k| env::var(k).is_ok_and(|v| !v.is_empty()));
}

fn save_model_config(path: &Path, choice: &DetectedModel) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let mut doc = match fs::read_to_string(path) {
        Ok(s) => serde_json::from_str::<Value>(&s).unwrap_or_else(|_| json!({})),
        Err(_) => json!({}),
    };
    if !doc.is_object() {
        doc = json!({});
    }
    if let Some(obj) = doc.as_object_mut() {
        obj.insert("model".into(), json!(choice.id));
        if parse_subscription_model(&choice.id).is_some() {
            obj.remove("api_base");
            obj.remove("api_key_env");
            obj.remove("api_format");
        } else {
            if let Some(ref b) = choice.api_base {
                obj.insert("api_base".into(), json!(b));
            } else {
                obj.remove("api_base");
            }
            if let Some(ref k) = choice.api_key_env {
                if k.is_empty() {
                    obj.remove("api_key_env");
                } else {
                    obj.insert("api_key_env".into(), json!(k));
                }
            }
            if let Some(ref f) = choice.api_format {
                obj.insert("api_format".into(), json!(f));
            }
        }
    }
    let pretty = serde_json::to_string_pretty(&doc).map_err(|e| format!("serialize config: {e}"))?;
    write_atomic(path, &(pretty + "\n"));
    Ok(())
}

fn interactive_pick_model(
    providers: &[DetectedProvider],
    color: bool,
    reader: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Option<DetectedModel> {
    let models = ready_models(providers);
    if models.is_empty() {
        return None;
    }
    let _ = writeln!(out, "Detected ready providers & models:");
    for (idx, m) in models.iter().enumerate() {
        let num = idx + 1;
        if color {
            let _ = writeln!(out, "  \x1b[38;5;208m[{num}]\x1b[0m \x1b[1m{:<30}\x1b[0m \x1b[2m{}\x1b[0m", m.id, m.label);
        } else {
            let _ = writeln!(out, "  [{num}] {:<30} {}", m.id, m.label);
        }
    }
    let _ = write!(out, "Choose [1] (Enter for [1], or number/model ID): ");
    let _ = out.flush();
    let mut line = String::new();
    let read_res = reader.read_line(&mut line);
    let choice_s = if read_res.is_ok() { line.trim() } else { "" };
    if choice_s.is_empty() {
        return Some(models[0].clone());
    }
    if let Ok(n) = choice_s.parse::<usize>() {
        if n >= 1 && n <= models.len() {
            return Some(models[n - 1].clone());
        }
    }
    if let Some(found) = models.iter().find(|m| m.id == choice_s) {
        return Some(found.clone());
    }
    Some(DetectedModel {
        id: choice_s.to_string(),
        provider: "custom".into(),
        label: choice_s.to_string(),
        api_base: None,
        api_key_env: None,
        api_format: None,
    })
}

fn cmd_models(root: &Path, args: &[String]) -> i32 {
    let as_json = args.iter().any(|a| a == "--json");
    let cfg = load_config(root, &[]);
    let active = cfg["model"].as_str().unwrap_or("").to_string();
    let providers = detect_providers();
    if as_json {
        let pjson: Vec<Value> = providers
            .iter()
            .map(|p| {
                let mjson: Vec<Value> = p
                    .models
                    .iter()
                    .map(|m| {
                        json!({
                            "id": m.id,
                            "provider": m.provider,
                            "label": m.label,
                            "api_base": m.api_base,
                            "api_key_env": m.api_key_env,
                            "api_format": m.api_format,
                        })
                    })
                    .collect();
                json!({
                    "id": p.id,
                    "name": p.name,
                    "ready": p.ready,
                    "detail": p.detail,
                    "models": mjson,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&json!({"active_model": active, "providers": pjson})).unwrap());
        return 0;
    }
    println!("Active model: {}", if active.is_empty() { "(unset)" } else { &active });
    println!("Providers:");
    for p in &providers {
        let mark = if p.ready { "ready" } else { "-" };
        println!("  {:<26} {:<6} {}", p.name, mark, p.detail);
    }
    let models = ready_models(&providers);
    println!("\nModels ({} ready):", models.len());
    if models.is_empty() {
        println!("  (none detected; sign in via `claude login` / `agy` / `codex login`, or export an API key)");
    } else {
        for (idx, m) in models.iter().enumerate() {
            let star = if m.id == active { "*" } else { " " };
            println!(" {star}[{}] {:<30} {}", idx + 1, m.id, m.label);
        }
    }
    0
}

fn setup_target_path(root: &Path, local: bool) -> PathBuf {
    if local {
        return root.join(".nib/config.json");
    }
    home_dir()
        .map(|h| h.join(".config/nib/config.json"))
        .unwrap_or_else(|| root.join(".nib/config.json"))
}

fn cmd_setup(root: &Path, args: &[String]) -> i32 {
    let mut non_interactive = false;
    let mut local = false;
    let mut explicit_model: Option<String> = None;
    for a in args {
        match a.as_str() {
            "--non-interactive" => non_interactive = true,
            "--local" => local = true,
            "--global" => local = false,
            s if s.starts_with('-') => {
                eprintln!("nib setup: unknown option: {s}");
                return 1;
            }
            s => explicit_model = Some(s.to_string()),
        }
    }
    let providers = detect_providers();
    let models = ready_models(&providers);
    let target = setup_target_path(root, local);

    let chosen = if let Some(ref em) = explicit_model {
        models.iter().find(|m| m.id == *em).cloned().unwrap_or(DetectedModel {
            id: em.clone(),
            provider: "custom".into(),
            label: em.clone(),
            api_base: None,
            api_key_env: None,
            api_format: None,
        })
    } else if non_interactive || !io::stdin().is_terminal() {
        let Some(first) = models.first() else {
            eprintln!("nib setup: no signed-in CLI (`claude`, `agy`, `codex`), API key, or Ollama model detected.");
            eprintln!("Run `claude login`, `agy`, or `codex login`, or export OPENROUTER_API_KEY / ANTHROPIC_API_KEY / OPENAI_API_KEY / GEMINI_API_KEY / ZAI_API_KEY.");
            return 1;
        };
        first.clone()
    } else {
        println!("nib setup ({})", target.display());
        for p in &providers {
            let tag = if p.ready { "[ok]" } else { "[  ]" };
            println!("  {tag} {:<26} {}", p.name, p.detail);
        }
        let stdin = io::stdin();
        let mut locked = stdin.lock();
        let color = io::stdout().is_terminal() && env::var("NO_COLOR").is_err();
        let Some(picked) = interactive_pick_model(&providers, color, &mut locked, &mut io::stdout()) else {
            eprintln!("\nnib setup: no ready provider detected.");
            eprintln!("Run `claude login`, `agy`, or `codex login`, or export OPENROUTER_API_KEY / ANTHROPIC_API_KEY / OPENAI_API_KEY / GEMINI_API_KEY / ZAI_API_KEY.");
            return 1;
        };
        picked
    };

    if let Err(e) = save_model_config(&target, &chosen) {
        eprintln!("nib setup: {e}");
        return 1;
    }
    println!("saved model `{}` to {}", chosen.id, target.display());
    0
}

fn acp_available_models(cfg: &Value, providers: &[DetectedProvider]) -> Value {
    let cur = cfg["model"].as_str().unwrap_or("").to_string();
    let mut seen = Vec::new();
    let mut avail = Vec::new();
    if !cur.is_empty() {
        seen.push(cur.clone());
        avail.push(json!({"modelId": cur, "name": cur, "description": "Active configured model"}));
    }
    for m in ready_models(providers) {
        if !seen.contains(&m.id) {
            seen.push(m.id.clone());
            avail.push(json!({"modelId": m.id, "name": m.id, "description": m.label}));
        }
    }
    json!({"currentModelId": cur, "availableModels": avail})
}

fn acp_config_options(cfg: &Value, providers: &[DetectedProvider]) -> Value {
    let cur_model = cfg["model"].as_str().unwrap_or("");
    let cur_effort = cfg["reasoning_effort"].as_str().filter(|s| !s.is_empty()).unwrap_or("high");
    let mut model_opts: Vec<Value> = Vec::new();
    let mut seen = Vec::new();
    if !cur_model.is_empty() {
        seen.push(cur_model.to_string());
        model_opts.push(json!({"value": cur_model, "name": cur_model}));
    }
    for m in ready_models(providers) {
        if !seen.contains(&m.id) {
            seen.push(m.id.clone());
            model_opts.push(json!({"value": m.id, "name": m.id}));
        }
    }
    json!([
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": cur_model,
            "options": model_opts
        },
        {
            "id": "reasoning_effort",
            "name": "Reasoning Effort",
            "category": "thought_level",
            "type": "select",
            "currentValue": cur_effort,
            "options": [
                {"value": "low", "name": "low"},
                {"value": "medium", "name": "medium"},
                {"value": "high", "name": "high"},
                {"value": "xhigh", "name": "xhigh"}
            ]
        }
    ])
}

fn acp_extract_prompt_text(params: &Value) -> String {
    if let Some(s) = params["prompt"].as_str() {
        return s.to_string();
    }
    let Some(arr) = params["prompt"].as_array() else {
        return params["text"].as_str().unwrap_or("").to_string();
    };
    let mut out = Vec::new();
    for item in arr {
        match item["type"].as_str().unwrap_or("") {
            "text" => {
                if let Some(t) = item["text"].as_str().filter(|s| !s.is_empty()) {
                    out.push(t.to_string());
                }
            }
            "resource" => {
                let res = &item["resource"];
                let uri = res["uri"].as_str().unwrap_or("context");
                if let Some(t) = res["text"].as_str().filter(|s| !s.is_empty()) {
                    out.push(format!("[{uri}]\n{t}"));
                }
            }
            _ => {
                if let Some(t) = item["text"].as_str().filter(|s| !s.is_empty()) {
                    out.push(t.to_string());
                }
            }
        }
    }
    out.join("\n\n")
}

struct AcpSession {
    cancel: Arc<AtomicBool>,
    agent: Arc<std::sync::Mutex<Agent>>,
    cwd: PathBuf,
}

fn write_rpc_line(writer: &Arc<std::sync::Mutex<Box<dyn Write + Send>>>, payload: &Value) {
    if let Ok(mut w) = writer.lock() {
        let _ = writeln!(w, "{payload}");
        let _ = w.flush();
    }
}

fn run_acp_loop<R: BufRead, W: Write + Send + 'static>(root: &Path, mut reader: R, writer: W) -> i32 {
    let shared_writer: Arc<std::sync::Mutex<Box<dyn Write + Send>>> =
        Arc::new(std::sync::Mutex::new(Box::new(writer)));
    let mut sessions: std::collections::HashMap<String, AcpSession> = std::collections::HashMap::new();
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();
    let mut next_sid = 1u64;
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                eprintln!("nib acp: read error: {e}");
                break;
            }
        }
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(s) else {
            write_rpc_line(&shared_writer, &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}));
            continue;
        };
        let id = req.get("id").cloned();
        let method = req["method"].as_str().unwrap_or("");
        let params = &req["params"];

        match method {
            "initialize" => {
                if let Some(rid) = id {
                    write_rpc_line(&shared_writer, &json!({
                        "jsonrpc": "2.0",
                        "id": rid,
                        "result": {
                            "protocolVersion": 1,
                            "agentCapabilities": {
                                "loadSession": true,
                                "promptCapabilities": {"embeddedContext": true}
                            },
                            "agentInfo": {
                                "name": "nib",
                                "title": "nib",
                                "version": env!("CARGO_PKG_VERSION")
                            }
                        }
                    }));
                }
            }
            "authenticate" => {
                if let Some(rid) = id {
                    write_rpc_line(&shared_writer, &json!({"jsonrpc": "2.0", "id": rid, "result": {}}));
                }
            }
            "session/new" | "session/load" => {
                let is_load = method == "session/load";
                let cwd = params["cwd"]
                    .as_str()
                    .filter(|p| !p.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| root.to_path_buf());
                let sid = if is_load {
                    params["sessionId"].as_str().unwrap_or("").to_string()
                } else {
                    let s = format!("acp-{}-{}", now_ms(), next_sid);
                    next_sid += 1;
                    s
                };
                if sid.is_empty() {
                    if let Some(rid) = id {
                        write_rpc_line(&shared_writer, &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"missing sessionId"}}));
                    }
                    continue;
                }
                let mut cfg = load_config(&cwd, &[]);
                let providers = detect_providers();
                if cfg["model"].as_str().unwrap_or("").is_empty() && parse_model_cmd(&cfg["model_cmd"]).is_none() {
                    if let Some(first) = ready_models(&providers).first() {
                        apply_model_choice(&mut cfg, first);
                    }
                }
                let dir = agents_dir(&cwd).join(&sid);
                let _ = fs::create_dir_all(dir.join("inbox"));
                let _ = fs::create_dir_all(dir.join("out"));
                let mut agent = open_agent(dir, cfg.clone(), false, false);
                agent.quiet = true;
                agent.color = false;
                agent.work_dir = Some(cwd.clone());
                agent.acp_sink = Some(AcpSink {
                    writer: shared_writer.clone(),
                    session_id: sid.clone(),
                });
                let cancel = agent.cancel.clone();
                let models_val = acp_available_models(&cfg, &providers);
                let opts_val = acp_config_options(&cfg, &providers);
                sessions.insert(
                    sid.clone(),
                    AcpSession {
                        cancel,
                        agent: Arc::new(std::sync::Mutex::new(agent)),
                        cwd,
                    },
                );
                if let Some(rid) = id {
                    let res = if is_load {
                        json!({"models": models_val, "configOptions": opts_val})
                    } else {
                        json!({"sessionId": sid, "models": models_val, "configOptions": opts_val})
                    };
                    write_rpc_line(&shared_writer, &json!({"jsonrpc": "2.0", "id": rid, "result": res}));
                }
            }
            "session/set_model" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                let mid = params["modelId"].as_str().unwrap_or("").trim();
                let Some(sess) = sessions.get(sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(&shared_writer, &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}));
                    }
                    continue;
                };
                if let Ok(mut ag) = sess.agent.lock() {
                    let providers = detect_providers();
                    if let Some(found) = ready_models(&providers).into_iter().find(|m| m.id == mid) {
                        apply_model_choice(&mut ag.cfg, &found);
                    } else {
                        apply_model_choice(
                            &mut ag.cfg,
                            &DetectedModel {
                                id: mid.to_string(),
                                provider: "custom".into(),
                                label: mid.to_string(),
                                api_base: None,
                                api_key_env: None,
                                api_format: None,
                            },
                        );
                    }
                }
                if let Some(rid) = id {
                    write_rpc_line(&shared_writer, &json!({"jsonrpc": "2.0", "id": rid, "result": {}}));
                }
            }
            "session/set_config_option" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                let cid = params["configId"].as_str().unwrap_or("");
                let val = params["value"].as_str().unwrap_or("").trim();
                let Some(sess) = sessions.get(sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(&shared_writer, &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}));
                    }
                    continue;
                };
                let cfg_snap = if let Ok(mut ag) = sess.agent.lock() {
                    if cid == "model" {
                        let providers = detect_providers();
                        if let Some(found) = ready_models(&providers).into_iter().find(|m| m.id == val) {
                            apply_model_choice(&mut ag.cfg, &found);
                        } else {
                            apply_model_choice(
                                &mut ag.cfg,
                                &DetectedModel {
                                    id: val.to_string(),
                                    provider: "custom".into(),
                                    label: val.to_string(),
                                    api_base: None,
                                    api_key_env: None,
                                    api_format: None,
                                },
                            );
                        }
                    } else if cid == "reasoning_effort" || cid == "thought_level" {
                        ag.cfg["reasoning_effort"] = json!(val);
                    }
                    ag.cfg.clone()
                } else {
                    Value::Null
                };
                if let Some(rid) = id {
                    let providers = detect_providers();
                    write_rpc_line(&shared_writer, &json!({
                        "jsonrpc": "2.0",
                        "id": rid,
                        "result": {"configOptions": acp_config_options(&cfg_snap, &providers)}
                    }));
                }
            }
            "session/cancel" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                if let Some(sess) = sessions.get(sid) {
                    sess.cancel.store(true, Ordering::SeqCst);
                }
            }
            "session/prompt" => {
                let sid = params["sessionId"].as_str().unwrap_or("").to_string();
                let prompt_text = acp_extract_prompt_text(params);
                let Some(sess) = sessions.get(&sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(&shared_writer, &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}));
                    }
                    continue;
                };
                sess.cancel.store(false, Ordering::SeqCst);
                let agent_arc = sess.agent.clone();
                let cwd = sess.cwd.clone();
                let w_arc = shared_writer.clone();
                workers.push(thread::spawn(move || {
                    let rc = if let Ok(mut ag) = agent_arc.lock() {
                        if ag.cfg["model"].as_str().unwrap_or("").is_empty() && parse_model_cmd(&ag.cfg["model_cmd"]).is_none() {
                            -1
                        } else {
                            if ag.msgs.is_empty() {
                                let tpath = ag.dir.join("transcript.json");
                                let cfg_snap = ag.cfg.clone();
                                ag.msgs = build_initial_messages(&cwd, &cfg_snap, &sid, &tpath, &prompt_text);
                            } else {
                                ag.msgs.push(json!({"role": "user", "content": prompt_text}));
                            }
                            ag.run()
                        }
                    } else {
                        -2
                    };
                    if let Some(rid) = id {
                        if rc == -1 {
                            write_rpc_line(&w_arc, &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32000,"message":"no model configured; run `nib setup` or set an API key"}}));
                        } else if rc == 1 {
                            write_rpc_line(&w_arc, &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32000,"message":"model call failed"}}));
                        } else {
                            let reason = match rc {
                                130 => "cancelled",
                                2 => "max_turn_requests",
                                _ => "end_turn",
                            };
                            write_rpc_line(&w_arc, &json!({"jsonrpc": "2.0", "id": rid, "result": {"stopReason": reason}}));
                        }
                    }
                }));
            }
            _ => {
                if let Some(rid) = id {
                    write_rpc_line(&shared_writer, &json!({
                        "jsonrpc": "2.0",
                        "id": rid,
                        "error": {"code": -32601, "message": format!("Method not found: {method}")}
                    }));
                }
            }
        }
    }
    for w in workers {
        let _ = w.join();
    }
    0
}

fn cmd_acp(root: &Path) -> i32 {
    let stdin = io::stdin();
    let reader = BufReader::new(stdin.lock());
    run_acp_loop(root, reader, io::stdout())
}

fn setup_agent_env(root: &Path, name: &str) {
    if let Ok(exe) = env::current_exe() {
        if let Some(bin) = exe.parent() {
            env::set_var("PATH", prepend_path(bin));
        }
    }
    env::set_var("NIB_ROOT", root);
    env::set_var("NIB_AGENT", name);
    let _ = env::set_current_dir(root);
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedRunArgs {
    name: String,
    name_explicit: bool,
    detach: bool,
    fresh: bool,
    goal: Option<String>,
    over: Vec<(String, String)>,
}

fn build_detached_run_args(name: &str, over: &[(String, String)], goal: &str) -> Vec<String> {
    let mut out = vec!["_run".to_string(), "-n".to_string(), name.to_string()];
    for (k, v) in over {
        out.push(format!("{k}={v}"));
    }
    out.push("--".to_string());
    out.push(goal.to_string());
    out
}

fn fmt_k(n: u64) -> String {
    if n >= 1000 { format!("{:.1}k", n as f64 / 1000.0) } else { n.to_string() }
}

fn is_kv_override(s: &str) -> Option<(&str, &str)> {
    s.split_once('=').filter(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

fn validate_agent_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.starts_with('.') {
        Err("bad agent name".into())
    } else {
        Ok(())
    }
}

fn clear_agent_state(dir: &Path) -> Result<(), String> {
    for fname in ["transcript.json", "meta.json", "goal.json"] {
        if let Err(e) = fs::remove_file(dir.join(fname)) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(format!("cannot clear {fname}: {e}"));
            }
        }
    }
    Ok(())
}

fn read_goal(dir: &Path) -> Option<Value> {
    let s = fs::read_to_string(dir.join("goal.json")).ok()?;
    let v: Value = serde_json::from_str(&s).ok()?;
    (v.is_object() && v["objective"].as_str().is_some_and(|o| !o.trim().is_empty())).then_some(v)
}

fn write_goal(dir: &Path, goal: &Value) {
    if let Ok(s) = serde_json::to_string_pretty(goal) {
        write_atomic(&dir.join("goal.json"), &s);
    }
}

fn clear_goal(dir: &Path) -> bool {
    fs::remove_file(dir.join("goal.json")).is_ok()
}

fn new_goal_record(objective: &str, token_budget: Option<u64>) -> Value {
    let now = now_ms() as u64;
    json!({
        "objective": objective,
        "status": "active",
        "tokenBudget": token_budget,
        "tokensUsed": 0u64,
        "timeUsedSeconds": 0u64,
        "continuations": 0u64,
        "startedAtMs": now,
        "updatedAtMs": now,
    })
}

fn extract_token_budget(text: &str) -> (String, Option<u64>) {
    let mut budget: Option<u64> = None;
    let mut out_lines = Vec::new();
    for line in text.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let mut kept = Vec::with_capacity(tokens.len());
        let mut i = 0;
        while i < tokens.len() {
            let t = tokens[i];
            let low = t.to_ascii_lowercase();
            if let Some(rest) = low.strip_prefix("--max-tokens=") {
                if let Some(n) = rest.parse::<u64>().ok().filter(|&n| n > 0) {
                    budget = Some(n);
                    i += 1;
                    continue;
                }
            } else if low == "--max-tokens" {
                if let Some(n) = tokens.get(i + 1).and_then(|v| v.parse::<u64>().ok()).filter(|&n| n > 0) {
                    budget = Some(n);
                    i += 2;
                    continue;
                }
            }
            kept.push(t);
            i += 1;
        }
        let joined = kept.join(" ");
        if !joined.is_empty() || line.trim().is_empty() {
            out_lines.push(joined);
        }
    }
    (out_lines.join("\n").trim().to_string(), budget)
}

#[derive(Debug, PartialEq, Eq)]
enum GoalCmd {
    Status,
    Clear,
    Pause,
    Resume,
    Set {
        objective: String,
        prompt: String,
        token_budget: Option<u64>,
    },
}

fn parse_goal_cmd(rest: &str) -> GoalCmd {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return GoalCmd::Status;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "status" => GoalCmd::Status,
        "clear" => GoalCmd::Clear,
        "pause" => GoalCmd::Pause,
        "resume" => GoalCmd::Resume,
        _ => {
            let (clean, token_budget) = extract_token_budget(trimmed);
            if clean.trim().is_empty() {
                GoalCmd::Status
            } else {
                let objective = clean.split("\n\n").next().unwrap_or(&clean).trim().to_string();
                GoalCmd::Set {
                    objective,
                    prompt: clean,
                    token_budget,
                }
            }
        }
    }
}

fn format_goal_status(goal: Option<&Value>) -> String {
    let Some(g) = goal else {
        return "No active /goal on this agent.".to_string();
    };
    let status = g["status"].as_str().unwrap_or("unknown");
    let obj = g["objective"].as_str().unwrap_or("");
    let used = g["tokensUsed"].as_u64().unwrap_or(0);
    let secs = g["timeUsedSeconds"].as_u64().unwrap_or(0);
    let cont = g["continuations"].as_u64().unwrap_or(0);
    let tok_str = match g["tokenBudget"].as_u64() {
        Some(b) => format!("{used} / {b} tokens"),
        None => format!("{used} tokens"),
    };
    format!("Goal status: {status}\nObjective: {obj}\nProgress: {tok_str} | {secs}s elapsed | {cont} continuations")
}

fn build_goal_prompt(goal: &Value, pass: u64, max_passes: u64, initial_prompt: Option<&str>) -> String {
    let obj = goal["objective"].as_str().unwrap_or("");
    let used = goal["tokensUsed"].as_u64().unwrap_or(0);
    let budget_info = match goal["tokenBudget"].as_u64() {
        Some(b) => format!(" ({used}/{b} tokens used)"),
        None if used > 0 => format!(" ({used} tokens used)"),
        None => String::new(),
    };
    let pass_label = if max_passes > 0 {
        format!("[pass {pass}/{max_passes}{budget_info}]")
    } else {
        format!("[pass {pass}{budget_info}]")
    };
    match initial_prompt {
        Some(p) => format!(
            "{p}\n\n--- Active /goal {pass_label} ---\nObjective: {obj}\nKeep working until every requirement and verification check is genuinely complete.\nOnly include {GOAL_COMPLETE_MARKER} in your final plain-text reply once every deliverable is verified.\nIf explicitly instructed to stop or cancel, output {GOAL_CANCELLED_MARKER}."
        ),
        None => format!(
            "Continue working toward your active /goal {pass_label}: {obj}\nVerify concrete outputs (files, tests, runtime state) before concluding. Include {GOAL_COMPLETE_MARKER} only when every requirement is complete, or {GOAL_CANCELLED_MARKER} if cancelled."
        ),
    }
}

fn last_assistant_text(msgs: &[Value]) -> String {
    msgs.iter()
        .rev()
        .find(|m| m["role"].as_str() == Some("assistant"))
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string()
}

fn open_ephemeral_agent(dir: PathBuf, cfg: Value) -> Agent {
    let color = false;
    let quiet = env::var("NIB_QUIET").is_ok();
    Agent {
        dir,
        cfg,
        msgs: vec![],
        last_written: String::new(),
        turn: 0,
        tok_in: 0,
        tok_out: 0,
        tok_cached: 0,
        empties: 0,
        ctx: 0,
        cost: 0.0,
        parent_chat: None,
        by_model: BTreeMap::new(),
        model_switches: vec![],
        start: Instant::now(),
        bg: 0,
        quiet,
        interactive: false,
        ephemeral: true,
        color,
        cancel: Arc::new(AtomicBool::new(false)),
        use_global_cancel: false,
        retry_base_ms: 1000,
        last_cmd: String::new(),
        repeats: 0,
        acp_sink: None,
        work_dir: None,
    }
}

fn open_agent(dir: PathBuf, cfg: Value, interactive: bool, use_global_cancel: bool) -> Agent {
    let tpath = dir.join("transcript.json");
    let raw = {
        let _lock = TranscriptLock::acquire(&dir).ok();
        fs::read_to_string(&tpath).ok()
    };
    let mut msgs: Vec<Value> = raw.as_deref().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    let last_written = if msgs.is_empty() { String::new() } else { raw.unwrap_or_default() };
    let prev_meta = if msgs.is_empty() { Value::Null } else { read_meta(&dir) };
    let self_name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let explicit_parent = cfg["parent_chat"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| env::var("NIB_PARENT_CHAT").ok().filter(|s| !s.trim().is_empty()));
    let copied_from = if prev_meta.is_null() && !msgs.is_empty() && !self_name.is_empty() {
        detect_copied_parent_chat(&msgs, &self_name)
    } else {
        None
    };
    let cur_model_s = cfg["model"].as_str().unwrap_or("");
    let is_anthropic = cfg["api_format"].as_str() == Some("anthropic");
    let is_sub = parse_subscription_model(cur_model_s).is_some();
    let (want_reasoning, _) = reasoning_history_policy(&cfg);
    canonicalize_transcript_msgs_with(&mut msgs, copied_from.is_none() && !is_anthropic && !is_sub && want_reasoning);
    if let Some(ref src) = copied_from {
        rewrite_copied_agent_context(&mut msgs, src, &self_name, &tpath);
    }
    let parent_chat = explicit_parent
        .or_else(|| prev_meta["parent_chat"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from))
        .or(copied_from.clone());
    let mut by_model: BTreeMap<String, ModelStats> = BTreeMap::new();
    if let Some(bm) = prev_meta["by_model"].as_object() {
        for (m, v) in bm {
            by_model.insert(
                m.clone(),
                ModelStats {
                    turns: v["turns"].as_u64().unwrap_or(0),
                    tok_in: v["tok_in"].as_u64().unwrap_or(0),
                    tok_cached: v["tok_cached"].as_u64().unwrap_or(0),
                    tok_out: v["tok_out"].as_u64().unwrap_or(0),
                    cost_usd: v["cost_usd"].as_f64().unwrap_or(0.0),
                },
            );
        }
    }
    let model_switches = prev_meta["model_switches"].as_array().cloned().unwrap_or_default();
    let color = interactive && ((io::stdout().is_terminal() && env::var("NO_COLOR").is_err()) || env::var("NIB_COLOR").is_ok_and(|v| v == "1"));
    let quiet = !interactive && env::var("NIB_QUIET").is_ok();
    let mut agent = Agent {
        dir,
        cfg,
        msgs,
        last_written,
        turn: prev_meta["turn"].as_u64().unwrap_or(0),
        tok_in: prev_meta["tok_in"].as_u64().unwrap_or(0),
        tok_out: prev_meta["tok_out"].as_u64().unwrap_or(0),
        tok_cached: prev_meta["tok_cached"].as_u64().unwrap_or(0),
        empties: 0,
        ctx: prev_meta["ctx"].as_u64().unwrap_or(0),
        cost: prev_meta["cost_usd"].as_f64().unwrap_or(0.0),
        parent_chat,
        by_model,
        model_switches,
        start: Instant::now(),
        bg: 0,
        quiet,
        interactive,
        ephemeral: false,
        color,
        cancel: Arc::new(AtomicBool::new(false)),
        use_global_cancel,
        retry_base_ms: 1000,
        last_cmd: String::new(),
        repeats: 0,
        acp_sink: None,
        work_dir: None,
    };
    let cur_model = agent.cfg["model"].as_str().unwrap_or("").to_string();
    let prev_model = prev_meta["model"].as_str().unwrap_or("").to_string();
    if let Some(ref src) = copied_from {
        agent.event("copied_chat", json!({"parent_chat": src, "to_model": cur_model, "msgs": agent.msgs.len()}));
    } else if !prev_model.is_empty() && !cur_model.is_empty() && prev_model != cur_model {
        agent.record_model_switch(&prev_model, &cur_model, "resume");
    }
    agent
}

fn run_goal_loop(agent: &mut Agent, root: &Path, name: &str, initial_prompt: Option<&str>) -> i32 {
    let max_passes = agent.cfg["goal_max_passes"].as_u64().unwrap_or(20);
    let mut pass = 1u64;
    loop {
        let Some(mut goal) = read_goal(&agent.dir) else {
            return 0;
        };
        if goal["status"].as_str() == Some("paused") {
            println!("{}", format_goal_status(Some(&goal)));
            return 0;
        }
        if goal["tokenBudget"].as_u64().is_some_and(|b| goal["tokensUsed"].as_u64().unwrap_or(0) >= b) {
            goal["status"] = json!("budgetLimited");
            goal["updatedAtMs"] = json!(now_ms() as u64);
            write_goal(&agent.dir, &goal);
            agent.event("goal_budget_limited", json!({"tokensUsed": goal["tokensUsed"], "tokenBudget": goal["tokenBudget"]}));
            println!("[goal token budget reached]");
            return 0;
        }
        if max_passes > 0 && pass > max_passes {
            goal["status"] = json!("paused");
            goal["updatedAtMs"] = json!(now_ms() as u64);
            write_goal(&agent.dir, &goal);
            println!("[goal reached max passes ({max_passes}); run resume to continue]");
            return 0;
        }
        let prompt_text = build_goal_prompt(&goal, pass, max_passes, if pass == 1 { initial_prompt } else { None });
        if agent.msgs.is_empty() {
            let tpath = agent.dir.join("transcript.json");
            agent.msgs = build_initial_messages(root, &agent.cfg, name, &tpath, &prompt_text);
        } else {
            agent.msgs.push(json!({"role": "user", "content": prompt_text}));
        }
        let start_tok = agent.tok_in + agent.tok_out;
        let t0 = Instant::now();
        let rc = agent.run();
        let delta_tok = (agent.tok_in + agent.tok_out).saturating_sub(start_tok);
        let delta_s = t0.elapsed().as_secs();

        let Some(mut cur) = read_goal(&agent.dir) else {
            agent.event("goal_cleared", json!({}));
            return rc;
        };
        cur["tokensUsed"] = json!(cur["tokensUsed"].as_u64().unwrap_or(0) + delta_tok);
        cur["timeUsedSeconds"] = json!(cur["timeUsedSeconds"].as_u64().unwrap_or(0) + delta_s);
        cur["updatedAtMs"] = json!(now_ms() as u64);

        if cur["status"].as_str() == Some("paused") {
            write_goal(&agent.dir, &cur);
            println!("[goal paused externally]");
            return rc;
        }
        if rc == 130 {
            cur["status"] = json!("paused");
            write_goal(&agent.dir, &cur);
            return 130;
        }
        if rc != 0 {
            cur["status"] = json!("blocked");
            write_goal(&agent.dir, &cur);
            return rc;
        }

        let reply = last_assistant_text(&agent.msgs);
        if reply.contains(GOAL_CANCELLED_MARKER) {
            clear_goal(&agent.dir);
            agent.event("goal_cancelled", json!({}));
            println!("[goal cancelled]");
            return 0;
        }
        if reply.contains(GOAL_COMPLETE_MARKER) {
            cur["status"] = json!("complete");
            write_goal(&agent.dir, &cur);
            agent.event("goal_complete", json!({"tokensUsed": cur["tokensUsed"], "continuations": cur["continuations"]}));
            println!("[goal complete]");
            return 0;
        }
        if cur["tokenBudget"].as_u64().is_some_and(|b| cur["tokensUsed"].as_u64().unwrap_or(0) >= b) {
            cur["status"] = json!("budgetLimited");
            write_goal(&agent.dir, &cur);
            agent.event("goal_budget_limited", json!({"tokensUsed": cur["tokensUsed"], "tokenBudget": cur["tokenBudget"]}));
            println!("[goal token budget reached]");
            return 0;
        }
        cur["continuations"] = json!(cur["continuations"].as_u64().unwrap_or(0) + 1);
        write_goal(&agent.dir, &cur);
        pass += 1;
    }
}

fn parse_goal_cli_args(args: &[String]) -> Result<(Option<u64>, ParsedRunArgs), String> {
    let mut cli_budget: Option<u64> = None;
    let mut filtered = Vec::with_capacity(args.len());
    let mut end_of_opts = false;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if !end_of_opts {
            if a == "--" {
                end_of_opts = true;
                filtered.push(a.clone());
                i += 1;
                continue;
            }
            let low = a.to_ascii_lowercase();
            if let Some(rest) = low.strip_prefix("--max-tokens=") {
                let n = rest.parse::<u64>().ok().filter(|&n| n > 0).ok_or_else(|| format!("invalid --max-tokens value: {a}"))?;
                cli_budget = Some(n);
                i += 1;
                continue;
            }
            if low == "--max-tokens" {
                let Some(next) = args.get(i + 1) else {
                    return Err("missing value for --max-tokens".into());
                };
                let n = next.parse::<u64>().ok().filter(|&n| n > 0).ok_or_else(|| format!("invalid --max-tokens value: {next}"))?;
                cli_budget = Some(n);
                i += 2;
                continue;
            }
        }
        filtered.push(a.clone());
        i += 1;
    }
    Ok((cli_budget, parse_run_args(&filtered, false)?))
}

fn cmd_goal(root: &Path, args: &[String]) -> i32 {
    let (cli_budget, parsed) = parse_goal_cli_args(args).unwrap_or_else(|e| die(&e));
    validate_agent_name(&parsed.name).unwrap_or_else(|e| die(&e));
    let name = parsed.name;
    let dir = agents_dir(root).join(&name);

    let sub = parsed.goal.as_deref().unwrap_or("status");
    match sub.to_ascii_lowercase().as_str() {
        "status" if parsed.goal.is_none() || parsed.goal.as_deref().is_some_and(|s| s.eq_ignore_ascii_case("status")) => {
            println!("{}", format_goal_status(read_goal(&dir).as_ref()));
            0
        }
        "clear" => {
            if clear_goal(&dir) {
                println!("goal cleared");
            } else {
                println!("no active goal");
            }
            0
        }
        "pause" => {
            if let Some(mut g) = read_goal(&dir) {
                g["status"] = json!("paused");
                g["updatedAtMs"] = json!(now_ms() as u64);
                write_goal(&dir, &g);
                println!("{}", format_goal_status(Some(&g)));
            } else {
                println!("no active goal");
            }
            0
        }
        "resume" => {
            let mut g = read_goal(&dir).unwrap_or_else(|| die("no active goal to resume"));
            if g["status"].as_str() == Some("complete") {
                println!("goal is already complete; set a new goal or clear first");
                return 0;
            }
            if alive(read_meta(&dir)["pid"].as_i64().unwrap_or(0)) && read_meta(&dir)["status"] == "running" {
                die(&format!("agent {name} is already running; use nib msg {name} <text>"));
            }
            fs::create_dir_all(dir.join("inbox")).and_then(|_| fs::create_dir_all(dir.join("out"))).unwrap_or_else(|e| die(&format!("cannot create agent dir: {e}")));
            if let Some(b) = cli_budget {
                g["tokenBudget"] = json!(b);
            }
            g["status"] = json!("active");
            g["updatedAtMs"] = json!(now_ms() as u64);
            write_goal(&dir, &g);
            let cfg = load_config(root, &parsed.over);
            check_model_configured(&cfg);
            setup_agent_env(root, &name);
            install_sigint_handler();
            let mut a = open_agent(dir, cfg, false, true);
            a.event("goal_resume", json!({"objective": g["objective"]}));
            run_goal_loop(&mut a, root, &name, None)
        }
        _ => {
            if alive(read_meta(&dir)["pid"].as_i64().unwrap_or(0)) && read_meta(&dir)["status"] == "running" {
                die(&format!("agent {name} is already running; use nib msg {name} <text>"));
            }
            fs::create_dir_all(dir.join("inbox")).and_then(|_| fs::create_dir_all(dir.join("out"))).unwrap_or_else(|e| die(&format!("cannot create agent dir: {e}")));
            if parsed.fresh {
                clear_agent_state(&dir).unwrap_or_else(|e| die(&e));
            }
            let raw = resolve_goal_text(sub, &mut io::stdin().lock()).unwrap_or_else(|e| die(&e));
            let (clean, inline_budget) = extract_token_budget(&raw);
            let objective = clean.split("\n\n").next().unwrap_or(&clean).trim().to_string();
            if objective.is_empty() {
                die("goal objective cannot be empty");
            }
            let budget = cli_budget.or(inline_budget);
            let cfg = load_config(root, &parsed.over);
            check_model_configured(&cfg);
            let g = new_goal_record(&objective, budget);
            write_goal(&dir, &g);
            setup_agent_env(root, &name);
            install_sigint_handler();
            let mut a = open_agent(dir, cfg, false, true);
            a.event("start", json!({"model": a.cfg["model"], "goal": truncate(&objective, 2000)}));
            run_goal_loop(&mut a, root, &name, Some(&clean))
        }
    }
}

/// Parse run / interactive CLI flags, key=value overrides, and optional positional goal in any order.
fn parse_run_args(args: &[String], allow_detach: bool) -> Result<ParsedRunArgs, String> {
    let mut parsed = ParsedRunArgs {
        name: "main".to_string(),
        name_explicit: false,
        detach: false,
        fresh: false,
        goal: None,
        over: vec![],
    };
    let mut end_of_opts = false;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if !end_of_opts {
            match a.as_str() {
                "--" => {
                    end_of_opts = true;
                    i += 1;
                    continue;
                }
                "-n" | "--name" => {
                    let Some(v) = args.get(i + 1) else {
                        return Err(format!("missing value for {a}"));
                    };
                    parsed.name = v.clone();
                    parsed.name_explicit = true;
                    i += 2;
                    continue;
                }
                "-m" | "--model" => {
                    let Some(v) = args.get(i + 1) else {
                        return Err(format!("missing value for {a}"));
                    };
                    parsed.over.push(("model".to_string(), v.clone()));
                    i += 2;
                    continue;
                }
                "-d" => {
                    if !allow_detach {
                        return Err("unexpected argument: -d".into());
                    }
                    parsed.detach = true;
                    i += 1;
                    continue;
                }
                "--fresh" => {
                    parsed.fresh = true;
                    i += 1;
                    continue;
                }
                "--no-tools" => {
                    parsed.over.push(("no_tools".to_string(), "true".to_string()));
                    i += 1;
                    continue;
                }
                _ => {
                    if let Some((k, v)) = is_kv_override(a) {
                        parsed.over.push((k.to_string(), v.to_string()));
                        i += 1;
                        continue;
                    }
                    if a != "-" && a.starts_with('-') {
                        return Err(format!("unknown option: {a}"));
                    }
                }
            }
        }
        if parsed.goal.is_none() {
            parsed.goal = Some(a.clone());
        } else {
            return Err(format!("unexpected argument: {a}"));
        }
        i += 1;
    }
    Ok(parsed)
}

/// Resolve an inline goal string, `@file` path, or `-`/`@-` stdin stream.
fn resolve_goal_text(goal: &str, stdin: &mut dyn Read) -> Result<String, String> {
    if goal == "-" || goal == "@-" {
        let mut s = String::new();
        stdin.read_to_string(&mut s).map_err(|e| format!("cannot read stdin: {e}"))?;
        if s.trim().is_empty() {
            return Err("empty goal on stdin".into());
        }
        Ok(s)
    } else if let Some(p) = goal.strip_prefix('@') {
        fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"))
    } else {
        Ok(goal.to_string())
    }
}

fn cmd_run(root: &Path, args: &[String]) -> i32 {
    let parsed = parse_run_args(args, true).unwrap_or_else(|e| die(&e));
    let name = parsed.name;
    let dir = agents_dir(root).join(&name);
    let has_existing_transcript = !parsed.fresh
        && fs::read_to_string(dir.join("transcript.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
            .is_some_and(|v| !v.is_empty());
    let goal = match parsed.goal {
        Some(g) => Some(g),
        None if has_existing_transcript && !parsed.detach => None,
        None => die("run needs a goal (or an existing transcript.json to continue)"),
    };
    validate_agent_name(&name).unwrap_or_else(|e| die(&e));
    if parsed.detach {
        let goal_s = goal.unwrap_or_else(|| die("run needs a goal"));
        if alive(read_meta(&dir)["pid"].as_i64().unwrap_or(0)) && read_meta(&dir)["status"] == "running" {
            die(&format!("agent {name} is already running; use nib msg {name} <text>"));
        }
        fs::create_dir_all(dir.join("inbox")).and_then(|_| fs::create_dir_all(dir.join("out"))).unwrap_or_else(|e| die(&format!("cannot create agent dir: {e}")));
        if parsed.fresh {
            clear_agent_state(&dir).unwrap_or_else(|e| die(&e));
        }
        if goal_s == "-" || goal_s == "@-" {
            die("cannot combine -d with stdin goal '-'");
        }
        let exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("nib"));
        let log = fs::File::create(dir.join("run.log")).unwrap_or_else(|e| die(&format!("{e}")));
        let mut c = Command::new(exe);
        c.args(build_detached_run_args(&name, &parsed.over, &goal_s));
        c.env("NIB_ROOT", root).env("NIB_QUIET", "1").stdin(Stdio::null()).stderr(log.try_clone().unwrap()).stdout(log);
        #[cfg(unix)]
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        #[cfg(windows)]
        c.creation_flags(win::DETACHED_PROCESS | win::CREATE_NEW_PROCESS_GROUP);
        #[allow(clippy::zombie_processes)] // setsid() / DETACHED_PROCESS intentionally detaches; parent exits immediately.
        let ch = c.spawn().unwrap_or_else(|e| die(&format!("cannot start: {e}")));
        println!("{name} started, pid {}, folder {}", ch.id(), dir.display());
        return 0;
    }
    let mut cfg = load_config(root, &parsed.over);
    check_model_configured(&cfg);
    let no_tools = cfg["no_tools"].as_bool() == Some(true);
    if no_tools && !parsed.over.iter().any(|(k, _)| k == "max_turns") && cfg["max_turns"] == 200 {
        cfg["max_turns"] = json!(1);
    }
    let ephemeral = no_tools && !parsed.name_explicit;
    let goal_text = goal.map(|g| resolve_goal_text(&g, &mut io::stdin().lock()).unwrap_or_else(|e| die(&e)));
    let tpath = dir.join("transcript.json");
    let mut a = if ephemeral {
        open_ephemeral_agent(dir, cfg)
    } else {
        if alive(read_meta(&dir)["pid"].as_i64().unwrap_or(0)) && read_meta(&dir)["status"] == "running" {
            die(&format!("agent {name} is already running; use nib msg {name} <text>"));
        }
        fs::create_dir_all(dir.join("inbox")).and_then(|_| fs::create_dir_all(dir.join("out"))).unwrap_or_else(|e| die(&format!("cannot create agent dir: {e}")));
        if parsed.fresh {
            clear_agent_state(&dir).unwrap_or_else(|e| die(&e));
        }
        setup_agent_env(root, &name);
        open_agent(dir, cfg, false, false)
    };
    if a.msgs.is_empty() {
        let gtxt = goal_text.as_deref().unwrap_or_else(|| die("run needs a goal"));
        a.msgs = build_initial_messages(root, &a.cfg, &name, &tpath, gtxt);
        a.event("start", json!({"model": a.cfg["model"], "goal": truncate(gtxt, 2000)}));
    } else if let Some(ref gtxt) = goal_text {
        a.msgs.push(json!({"role": "user", "content": gtxt}));
        a.event("start", json!({"model": a.cfg["model"], "goal": truncate(gtxt, 2000)}));
    } else {
        a.event("resume", json!({"model": a.cfg["model"], "msgs": a.msgs.len()}));
    }
    a.run()
}

fn edit_transcript(root: &Path, dir: &Path, name: &str, cfg: &Value, args: &[String], stdin: &mut dyn Read) -> Result<String, String> {
    if args.is_empty() {
        return Err("usage: nib edit <NAME> <show|@file|-|--cmd CMD|append ROLE TEXT|compact [KEEP]>".into());
    }
    let tpath = dir.join("transcript.json");
    match args[0].as_str() {
        "show" => {
            let _lock = TranscriptLock::acquire(dir).map_err(|e| format!("cannot lock transcript: {e}"))?;
            fs::read_to_string(&tpath).map_err(|e| format!("cannot read {}: {e}", tpath.display()))
        }
        "compact" => {
            let keep = args.get(1).and_then(|s| s.parse::<usize>().ok()).unwrap_or(6);
            let _lock = TranscriptLock::acquire(dir).map_err(|e| format!("cannot lock transcript: {e}"))?;
            let raw = fs::read_to_string(&tpath).map_err(|e| format!("cannot read {}: {e}", tpath.display()))?;
            let v: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid transcript JSON: {e}"))?;
            let mut msgs = validate_transcript_msgs(v)?;
            let elided = elide_old(&mut msgs, keep);
            let out = serde_json::to_string_pretty(&msgs).unwrap_or_default();
            write_atomic(&tpath, &out);
            Ok(format!("compacted {name}: elided {elided} stale outputs ({} msgs)", msgs.len()))
        }
        "append" => {
            if args.len() < 3 {
                return Err("usage: nib edit <NAME> append <role> <text|@file|->".into());
            }
            let role = args[1].trim();
            if role.is_empty() {
                return Err("role cannot be empty".into());
            }
            let joined = args[2..].join(" ");
            let text = resolve_goal_text(&joined, stdin)?;
            let _lock = TranscriptLock::acquire(dir).map_err(|e| format!("cannot lock transcript: {e}"))?;
            let mut msgs = match fs::read_to_string(&tpath) {
                Ok(raw) => {
                    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid transcript JSON: {e}"))?;
                    validate_transcript_msgs(v)?
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
                Err(e) => return Err(format!("cannot read {}: {e}", tpath.display())),
            };
            msgs.push(json!({"role": role, "content": text}));
            repair_pairs(&mut msgs);
            let out = serde_json::to_string_pretty(&msgs).unwrap_or_default();
            write_atomic(&tpath, &out);
            Ok(format!("appended {role} to {name} ({} msgs)", msgs.len()))
        }
        "--cmd" => {
            let cmd = args.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()).ok_or_else(|| "missing command for --cmd".to_string())?;
            let _lock = TranscriptLock::acquire(dir).map_err(|e| format!("cannot lock transcript: {e}"))?;
            let raw = fs::read_to_string(&tpath).map_err(|e| format!("cannot read {}: {e}", tpath.display()))?;
            let mut c = shell_command(cfg, cmd);
            c.current_dir(root)
                .env("NIB_TRANSCRIPT", &tpath)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut ch = c.spawn().map_err(|e| format!("cannot start edit command: {e}"))?;
            if let Some(mut sin) = ch.stdin.take() {
                let bytes = raw.into_bytes();
                let w = thread::spawn(move || {
                    let _ = sin.write_all(&bytes);
                });
                let output = ch.wait_with_output().map_err(|e| format!("edit command wait: {e}"))?;
                let _ = w.join();
                if !output.status.success() {
                    let err = String::from_utf8_lossy(&output.stderr);
                    return Err(format!("edit command exited {}: {}", output.status.code().unwrap_or(-1), truncate(err.trim(), 400)));
                }
                let v: Value = serde_json::from_slice(&output.stdout).map_err(|e| format!("edit command stdout was not valid JSON: {e}"))?;
                let mut msgs = validate_transcript_msgs(v)?;
                repair_pairs(&mut msgs);
                let out = serde_json::to_string_pretty(&msgs).unwrap_or_default();
                write_atomic(&tpath, &out);
                Ok(format!("edited {name} via --cmd ({} msgs)", msgs.len()))
            } else {
                Err("cannot open stdin for edit command".into())
            }
        }
        spec => {
            let raw = resolve_goal_text(spec, stdin)?;
            let v: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid transcript JSON: {e}"))?;
            let mut msgs = validate_transcript_msgs(v)?;
            repair_pairs(&mut msgs);
            let _lock = TranscriptLock::acquire(dir).map_err(|e| format!("cannot lock transcript: {e}"))?;
            let out = serde_json::to_string_pretty(&msgs).unwrap_or_default();
            write_atomic(&tpath, &out);
            Ok(format!("updated {name} transcript ({} msgs)", msgs.len()))
        }
    }
}

fn cmd_edit(root: &Path, args: &[String]) -> i32 {
    let Some(name) = args.first() else {
        die("usage: nib edit <NAME> <show|@file|-|--cmd CMD|append ROLE TEXT|compact [KEEP]>");
    };
    validate_agent_name(name).unwrap_or_else(|e| die(&e));
    let dir = agents_dir(root).join(name);
    let cfg = load_config(root, &[]);
    match edit_transcript(root, &dir, name, &cfg, &args[1..], &mut io::stdin().lock()) {
        Ok(msg) => {
            println!("{msg}");
            0
        }
        Err(e) => {
            eprintln!("nib: {e}");
            1
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum SlashAction {
    Continue,
    Exit,
}

fn handle_slash(agent: &mut Agent, root: &Path, name: &str, line: &str) -> SlashAction {
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    match cmd {
        "/help" | "/h" | "/?" => {
            println!("Interactive commands:");
            println!("  /help               show this help");
            println!("  /goal [cmd|text]    autonomous loop (status|pause|resume|clear|[--max-tokens N] <goal>)");
            println!("  /skills             list discovered SKILL.md files");
            println!("  /ls                 list agents (status, turn, cost, min)");
            println!("  /diff               show git status and diff in workspace");
            println!("  /compact [keep]     elide stale tool outputs (default keep=6)");
            println!("  /cost               show tokens, cached tokens, cost, transcript size");
            println!("  /model [NAME]       show or switch model for next turn");
            println!("  /msg <NAME|all> <t> send an inbox message to another agent");
            println!("  /clear              reset conversation history for a new task");
            println!("  /exit | /quit       save state and exit");
            println!("  !<cmd>              run a local shell command without calling the model");
            println!("  <line>\\             continue prompt across multiple lines");
        }
        "/skills" => {
            let sk = find_skills(root, home_dir().as_deref());
            if sk.is_empty() {
                println!("(no skills found in .nib/skills/ or ~/.config/nib/skills/)");
            } else {
                for (n, d, p) in sk {
                    println!("  {n:<28} {d} ({})", p.display());
                }
            }
        }
        "/ls" => {
            if bin_dispatch(root, "ls", &[]).is_none() {
                cmd_ls(root);
            }
        }
        "/diff" => {
            let run_git = |args: &[&str]| -> String {
                Command::new("git")
                    .args(args)
                    .current_dir(root)
                    .output()
                    .map(|o| {
                        let s = String::from_utf8_lossy(&o.stdout);
                        let e = String::from_utf8_lossy(&o.stderr);
                        if s.trim().is_empty() { e.to_string() } else { s.to_string() }
                    })
                    .unwrap_or_else(|e| format!("git unavailable: {e}"))
            };
            let st = run_git(&["status", "-s"]);
            let diff = run_git(&["diff"]);
            if st.trim().is_empty() && diff.trim().is_empty() {
                println!("(clean working tree)");
            } else {
                if !st.trim().is_empty() {
                    println!("{}", st.trim_end());
                }
                if !diff.trim().is_empty() {
                    println!("{}", truncate(diff.trim_end(), 4000));
                }
            }
        }
        "/compact" => {
            let keep: usize = rest.parse().unwrap_or(6);
            let before_bytes = serde_json::to_string(&agent.msgs).map(|s| s.len()).unwrap_or(0);
            let elided = elide_old(&mut agent.msgs, keep);
            let after_bytes = serde_json::to_string(&agent.msgs).map(|s| s.len()).unwrap_or(0);
            agent.event("compacted", json!({"elided": elided, "before": before_bytes, "after": after_bytes, "keep": keep}));
            agent.save("idle");
            println!("compacted: elided {elided} stale tool outputs ({before_bytes} -> {after_bytes} B, {} msgs)", agent.msgs.len());
        }
        "/cost" => {
            let bytes = serde_json::to_string(&agent.msgs).map(|s| s.len()).unwrap_or(0);
            let win = agent.cfg["context_window"].as_u64().unwrap_or(0);
            let pct = agent.ctx.saturating_mul(100).checked_div(win).unwrap_or(0);
            println!(
                "model={} turn={} ctx={}/{} ({}%) tok_in={} cached={} tok_out={} cost=${:.4} elapsed={}s transcript={}B",
                agent.cfg["model"].as_str().unwrap_or(""),
                agent.turn,
                agent.ctx,
                win,
                pct,
                agent.tok_in,
                agent.tok_cached,
                agent.tok_out,
                agent.cost,
                agent.start.elapsed().as_secs(),
                bytes
            );
            if let Some(ref parent) = agent.parent_chat {
                println!("parent_chat={parent}");
            }
            if agent.by_model.len() > 1 {
                for (m, st) in &agent.by_model {
                    println!(
                        "  model={} turns={} in={} cached={} out={} cost=${:.6}",
                        m, st.turns, st.tok_in, st.tok_cached, st.tok_out, st.cost_usd
                    );
                }
            }
        }
        "/model" => {
            if rest.is_empty() {
                println!("model: {}", agent.cfg["model"].as_str().unwrap_or("(unset)"));
                let models = ready_models(&detect_providers());
                for (idx, m) in models.iter().enumerate() {
                    println!("  [{}] {:<28} {}", idx + 1, m.id, m.label);
                }
            } else {
                let prev_model = agent.cfg["model"].as_str().unwrap_or("").to_string();
                let providers = detect_providers();
                let models = ready_models(&providers);
                let picked = if let Ok(n) = rest.parse::<usize>() {
                    if n >= 1 && n <= models.len() {
                        Some(models[n - 1].clone())
                    } else {
                        println!("invalid selection {n} (1..{})", models.len());
                        None
                    }
                } else {
                    Some(models.iter().find(|m| m.id == rest).cloned().unwrap_or(DetectedModel {
                        id: rest.to_string(),
                        provider: "custom".into(),
                        label: rest.to_string(),
                        api_base: None,
                        api_key_env: None,
                        api_format: None,
                    }))
                };
                if let Some(choice) = picked {
                    apply_model_choice(&mut agent.cfg, &choice);
                    let new_model = agent.cfg["model"].as_str().unwrap_or("").to_string();
                    if prev_model != new_model {
                        agent.record_model_switch(&prev_model, &new_model, "interactive");
                        agent.save("idle");
                    }
                    println!("model -> {new_model}");
                }
            }
        }
        "/msg" => {
            let mut mp = rest.splitn(2, char::is_whitespace);
            let to = mp.next().unwrap_or("").trim();
            let text = mp.next().unwrap_or("").trim();
            if to.is_empty() || text.is_empty() {
                println!("usage: /msg <NAME|all> <text>");
            } else {
                let margs = vec![to.to_string(), text.to_string()];
                if bin_dispatch(root, "msg", &margs).is_none() {
                    cmd_msg(root, &margs);
                }
            }
        }
        "/clear" => {
            {
                let _lock = TranscriptLock::acquire(&agent.dir).ok();
                let _ = fs::remove_file(agent.dir.join("transcript.json"));
            }
            agent.msgs.clear();
            agent.ctx = 0;
            agent.last_written.clear();
            let _ = clear_goal(&agent.dir);
            agent.save("idle");
            println!("conversation cleared");
        }
        "/goal" => match parse_goal_cmd(rest) {
            GoalCmd::Status => println!("{}", format_goal_status(read_goal(&agent.dir).as_ref())),
            GoalCmd::Clear => {
                if clear_goal(&agent.dir) {
                    println!("goal cleared");
                } else {
                    println!("no active goal");
                }
            }
            GoalCmd::Pause => {
                if let Some(mut g) = read_goal(&agent.dir) {
                    g["status"] = json!("paused");
                    g["updatedAtMs"] = json!(now_ms() as u64);
                    write_goal(&agent.dir, &g);
                    println!("{}", format_goal_status(Some(&g)));
                } else {
                    println!("no active goal");
                }
            }
            GoalCmd::Resume => {
                let Some(mut g) = read_goal(&agent.dir) else {
                    println!("no active goal to resume");
                    return SlashAction::Continue;
                };
                if g["status"].as_str() == Some("complete") {
                    println!("goal is already complete; set a new /goal or /goal clear first");
                    return SlashAction::Continue;
                }
                g["status"] = json!("active");
                g["updatedAtMs"] = json!(now_ms() as u64);
                write_goal(&agent.dir, &g);
                agent.event("goal_resume", json!({"objective": g["objective"]}));
                let _ = run_goal_loop(agent, root, name, None);
            }
            GoalCmd::Set { objective, prompt, token_budget } => {
                let g = new_goal_record(&objective, token_budget);
                write_goal(&agent.dir, &g);
                agent.event("goal_set", json!({"objective": objective, "tokenBudget": token_budget}));
                let _ = run_goal_loop(agent, root, name, Some(&prompt));
            }
        },
        "/exit" | "/quit" => {
            agent.save("done");
            return SlashAction::Exit;
        }
        _ => println!("unknown command {cmd} (try /help)"),
    }
    SlashAction::Continue
}

fn ends_with_line_continuation(s: &str) -> bool {
    let trimmed = s.trim_end_matches(['\r', '\n']);
    trimmed.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

fn read_interactive_input(agent: &Agent, reader: &mut dyn BufRead) -> Result<Option<String>, io::Error> {
    let mut acc = String::new();
    let mut cont = false;
    loop {
        if cont {
            if agent.color {
                print!("\x1b[2m... \x1b[0m");
            } else {
                print!("... ");
            }
            let _ = io::stdout().flush();
        }
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => return Ok(if acc.is_empty() { None } else { Some(acc) }),
            Ok(_) => {
                if ends_with_line_continuation(&line) {
                    let no_nl = line.trim_end_matches(['\r', '\n']);
                    acc.push_str(&no_nl[..no_nl.len() - 1]);
                    acc.push('\n');
                    cont = true;
                    continue;
                }
                acc.push_str(&line);
                return Ok(Some(acc));
            }
            Err(e) => return Err(e),
        }
    }
}

fn interactive_resume_notice(agent: &Agent, name: &str) -> Option<String> {
    if agent.msgs.is_empty() {
        return None;
    }
    Some(format!(
        "resumed \"{name}\" · turn {} · {} ctx (/clear to start fresh)",
        agent.turn,
        fmt_k(agent.ctx)
    ))
}

fn run_interactive_loop(
    agent: &mut Agent,
    root: &Path,
    name: &str,
    initial_goal: Option<&str>,
    reader: &mut dyn BufRead,
) -> i32 {
    let ver = env!("CARGO_PKG_VERSION");
    let mod_s = agent.cfg["model"].as_str().filter(|s| !s.is_empty()).unwrap_or("(unset)");
    let skills = find_skills(root, home_dir().as_deref());
    if agent.color {
        println!("\x1b[38;5;208m\x1b[1mnib {ver}\x1b[0m · {mod_s} · {} skills (\x1b[36m/skills\x1b[0m)", skills.len());
        println!("\x1b[2mcommands: /help /goal /skills /ls /diff /model /cost /clear /exit · Ctrl+C interrupts turn\x1b[0m");
    } else {
        println!("nib {ver} · {mod_s} · {} skills (/skills)", skills.len());
        println!("commands: /help /goal /skills /ls /diff /model /cost /clear /exit · Ctrl+C interrupts turn");
    }
    if let Some(notice) = interactive_resume_notice(agent, name) {
        if agent.color {
            println!("\x1b[2m{notice}\x1b[0m");
        } else {
            println!("{notice}");
        }
    }

    let run_prompt = |agent: &mut Agent, prompt_text: &str| {
        if agent.msgs.is_empty() {
            let tpath = agent.dir.join("transcript.json");
            agent.msgs = build_initial_messages(root, &agent.cfg, name, &tpath, prompt_text);
        } else {
            agent.msgs.push(json!({"role": "user", "content": prompt_text}));
        }
        let _ = agent.run();
    };

    if let Some(g) = initial_goal.map(str::trim).filter(|s| !s.is_empty()) {
        run_prompt(agent, g);
    }

    loop {
        println!("\n{}", agent.status_bar());
        if agent.color {
            print!("\x1b[38;5;208m\x1b[1mnib>\x1b[0m ");
        } else {
            print!("nib> ");
        }
        let _ = io::stdout().flush();
        if agent.use_global_cancel {
            clear_cancelled();
        }
        agent.cancel.store(false, Ordering::SeqCst);

        let input = match read_interactive_input(agent, reader) {
            Ok(None) => {
                println!();
                agent.save("done");
                return 0;
            }
            Ok(Some(s)) => s,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                if agent.use_global_cancel {
                    clear_cancelled();
                }
                agent.cancel.store(false, Ordering::SeqCst);
                println!();
                continue;
            }
            Err(e) => {
                eprintln!("nib: input error: {e}");
                agent.save("error");
                return 1;
            }
        };
        let trimmed = input.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('/') {
            if handle_slash(agent, root, name, trimmed) == SlashAction::Exit {
                return 0;
            }
            continue;
        }
        if let Some(sh_cmd) = trimmed.strip_prefix('!') {
            let sh_cmd = sh_cmd.trim();
            if sh_cmd.is_empty() {
                println!("usage: !<command>");
            } else {
                let mut c = shell_command(&agent.cfg, sh_cmd);
                c.current_dir(root);
                match c.status() {
                    Ok(st) if st.success() => {}
                    Ok(st) => eprintln!("[exit {}]", st.code().unwrap_or(-1)),
                    Err(e) => eprintln!("nib: {e}"),
                }
            }
            continue;
        }
        run_prompt(agent, trimmed);
    }
}

fn cmd_interactive(root: &Path, args: &[String]) -> i32 {
    let parsed = parse_run_args(args, false).unwrap_or_else(|e| die(&e));
    validate_agent_name(&parsed.name).unwrap_or_else(|e| die(&e));
    let name = parsed.name;
    if parsed.goal.as_deref().is_some_and(|g| g == "-" || g == "@-") {
        die("stdin goal '-' is for headless mode (use nib -p -)");
    }
    let dir = agents_dir(root).join(&name);
    if alive(read_meta(&dir)["pid"].as_i64().unwrap_or(0)) && read_meta(&dir)["status"] == "running" {
        die(&format!("agent {name} is already running; use nib msg {name} <text>"));
    }
    fs::create_dir_all(dir.join("inbox")).and_then(|_| fs::create_dir_all(dir.join("out"))).unwrap_or_else(|e| die(&format!("cannot create agent dir: {e}")));
    if parsed.fresh {
        clear_agent_state(&dir).unwrap_or_else(|e| die(&e));
    }
    let mut cfg = load_config(root, &parsed.over);
    let stdin = io::stdin();
    let mut locked = stdin.lock();
    if cfg["model"].as_str().unwrap_or("").is_empty() && parse_model_cmd(&cfg["model_cmd"]).is_none() {
        let providers = detect_providers();
        let color = io::stdout().is_terminal() && env::var("NO_COLOR").is_err();
        if let Some(choice) = interactive_pick_model(&providers, color, &mut locked, &mut io::stdout()) {
            apply_model_choice(&mut cfg, &choice);
            let target = setup_target_path(root, false);
            let _ = save_model_config(&target, &choice);
        } else {
            check_model_configured(&cfg);
        }
    }
    check_model_configured(&cfg);
    let goal_text = parsed
        .goal
        .as_deref()
        .map(|g| resolve_goal_text(g, &mut io::empty()).unwrap_or_else(|e| die(&e)));
    setup_agent_env(root, &name);
    install_sigint_handler();
    let mut a = open_agent(dir, cfg, true, true);
    a.event("start", json!({"model": a.cfg["model"], "interactive": true}));
    run_interactive_loop(&mut a, root, &name, goal_text.as_deref(), &mut locked)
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
        #[cfg(unix)]
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
        #[cfg(windows)]
        if let Ok(p) = u32::try_from(pid) {
            win::terminate(p);
        }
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
        None => {
            if io::stdin().is_terminal() && io::stdout().is_terminal() {
                cmd_interactive(&root, &[])
            } else {
                println!("{HELP}");
                0
            }
        }
        Some("-h") | Some("--help") | Some("help") => {
            println!("{HELP}");
            0
        }
        Some("-i") | Some("--interactive") => cmd_interactive(&root, &args[1..]),
        Some("-p") | Some("--print") => {
            let mut rest = args[1..].to_vec();
            if parse_run_args(&rest, true).is_ok_and(|p| p.goal.is_none()) {
                if !io::stdin().is_terminal() {
                    let has_existing_transcript = parse_run_args(&rest, true).is_ok_and(|p| {
                        !p.fresh
                            && fs::read_to_string(agents_dir(&root).join(&p.name).join("transcript.json"))
                                .ok()
                                .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
                                .is_some_and(|v| !v.is_empty())
                    });
                    let mut stdin_peek = String::new();
                    if io::stdin().read_to_string(&mut stdin_peek).is_ok() && !stdin_peek.trim().is_empty() {
                        let p = root.join(format!(".nib/.stdin-goal-{}.tmp", process::id()));
                        let _ = fs::create_dir_all(root.join(".nib"));
                        if fs::write(&p, &stdin_peek).is_ok() {
                            rest.push(format!("@{}", p.display()));
                        } else {
                            rest.push("-".to_string());
                        }
                    } else if !has_existing_transcript {
                        die("empty goal on stdin");
                    }
                } else {
                    let has_existing_transcript = parse_run_args(&rest, true).is_ok_and(|p| {
                        !p.fresh
                            && fs::read_to_string(agents_dir(&root).join(&p.name).join("transcript.json"))
                                .ok()
                                .and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
                                .is_some_and(|v| !v.is_empty())
                    });
                    if !has_existing_transcript {
                        die("usage: nib -p [-m MODEL] [--fresh] <goal|@file|-> [key=value ...]");
                    }
                }
            }
            let code = bin_dispatch(&root, "run", &rest).unwrap_or_else(|| cmd_run(&root, &rest));
            let _ = fs::remove_file(root.join(format!(".nib/.stdin-goal-{}.tmp", process::id())));
            code
        }
        Some("-V") | Some("--version") => {
            println!("nib {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("init") => {
            let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let env_root = env::var("NIB_ROOT").ok();
            let target = init_root_from(&cwd, env_root.as_deref());
            cmd_init(&target);
            0
        }
        Some("setup") => cmd_setup(&root, &args[1..]),
        Some("models") => cmd_models(&root, &args[1..]),
        Some("acp") => cmd_acp(&root),
        Some("goal") => cmd_goal(&root, &args[1..]),
        Some("skills") => {
            let home = home_dir();
            for (n, d, p) in find_skills(&root, home.as_deref()) {
                println!("{n}\t{d}\t{}", p.display());
            }
            0
        }
        // Reserved kernel commands: always built-in, never dispatched to
        // .nib/bin/, so scaffold scripts can call back without recursing.
        Some("_run") => cmd_run(&root, &args[1..]),
        Some("_edit") => cmd_edit(&root, &args[1..]),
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
        Some("say") => bin_dispatch(&root, "say", &args[1..]).unwrap_or_else(|| {
            eprintln!("nib: no .nib/bin/say; run `nib init` or use `nib -p --no-tools`");
            2
        }),
        // Scaffold commands: run .nib/bin/<cmd> if present, else the built-in.
        Some(c @ ("run" | "edit" | "ls" | "msg" | "tail" | "stop")) => {
            if let Some(code) = bin_dispatch(&root, c, &args[1..]) {
                code
            } else {
                match c {
                    "run" => cmd_run(&root, &args[1..]),
                    "edit" => cmd_edit(&root, &args[1..]),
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
        // Bare goal or interactive options without a positional goal.
        Some(_) => {
            if parse_run_args(&args, true).is_ok_and(|p| p.goal.is_none() && !p.detach)
                && io::stdin().is_terminal()
                && io::stdout().is_terminal()
            {
                cmd_interactive(&root, &args)
            } else {
                bin_dispatch(&root, "run", &args).unwrap_or_else(|| cmd_run(&root, &args))
            }
        }
    };
    process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = env::temp_dir().join(format!("nib-test-{tag}-{}-{}", process::id(), now_ms()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn test_agent(dir: PathBuf, cfg: Value, msgs: Vec<Value>) -> Agent {
        Agent {
            dir,
            cfg,
            msgs,
            last_written: String::new(),
            turn: 0,
            tok_in: 0,
            tok_out: 0,
            tok_cached: 0,
            empties: 0,
            ctx: 0,
            cost: 0.0,
            parent_chat: None,
            by_model: BTreeMap::new(),
            model_switches: vec![],
            start: Instant::now(),
            bg: 0,
            quiet: true,
            interactive: false,
            ephemeral: false,
            color: false,
            cancel: Arc::new(AtomicBool::new(false)),
            use_global_cancel: false,
            retry_base_ms: 1,
            last_cmd: String::new(),
            repeats: 0,
            acp_sink: None,
            work_dir: None,
        }
    }

    type MockResp = (u16, Vec<(&'static str, &'static str)>, Value);
    type MockServer = (String, std::sync::mpsc::Receiver<(String, Value, String)>, thread::JoinHandle<()>);

    fn spawn_mock_http_with_headers(responses: Vec<MockResp>) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            for (status, extra_headers, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut content_len = 0usize;
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    headers.push_str(&line);
                }
                let mut buf = vec![0u8; content_len];
                reader.read_exact(&mut buf).unwrap();
                let req_json: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
                let _ = tx.send((req_line.trim().to_string(), req_json, headers));
                let payload = body.to_string();
                let reason = match status {
                    200 => "OK",
                    429 => "Too Many Requests",
                    _ => "Error",
                };
                let mut extra = String::new();
                for (k, v) in extra_headers {
                    extra.push_str(&format!("{k}: {v}\r\n"));
                }
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });
        (format!("http://{addr}/v1"), rx, handle)
    }

    fn spawn_mock_http(responses: Vec<(u16, Value)>) -> MockServer {
        let wrapped = responses.into_iter().map(|(s, b)| (s, vec![], b)).collect();
        spawn_mock_http_with_headers(wrapped)
    }

    #[test]
    fn repair_pairs_drops_orphans_and_fills_missing_results() {
        let mut m = vec![
            json!({"role": "user", "content": "go"}),
            json!({"role": "tool", "tool_call_id": "gone", "content": "x"}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "a"}, {"id": "b"}]}),
            json!({"role": "tool", "tool_call_id": "a", "content": "ok"}),
            json!({"role": "assistant", "content": "plain", "tool_calls": []}),
            json!({"role": "user", "content": "next"}),
        ];
        repair_pairs(&mut m);
        let ids: Vec<&str> = m.iter().map(|x| x["tool_call_id"].as_str().unwrap_or("-")).collect();
        assert_eq!(ids, vec!["-", "-", "a", "b", "-", "-"]);
        assert!(m[4].get("tool_calls").is_none());
        let mut ok = m.clone();
        repair_pairs(&mut ok);
        assert_eq!(ok, m);
    }

    #[test]
    fn test_elide_old_cuts_only_stale_tool_outputs() {
        let big = "x".repeat(5000);
        let mut msgs = vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": big.clone()})];
        for i in 0..10 {
            msgs.push(json!({"role": "assistant", "content": big.clone()}));
            msgs.push(json!({"role": "tool", "tool_call_id": format!("c{i}"), "content": big.clone()}));
        }
        let n = elide_old(&mut msgs, 12);
        assert_eq!(n, 4);
        assert_eq!(msgs[1]["content"].as_str().unwrap().len(), 5000);
        assert!(msgs[3]["content"].as_str().unwrap().len() < 500);
        assert_eq!(msgs[2]["content"].as_str().unwrap().len(), 5000);
        assert_eq!(msgs[21]["content"].as_str().unwrap().len(), 5000);
        assert_eq!(elide_old(&mut msgs, 12), 0);
    }

    #[test]
    fn test_truncate_ascii_and_utf8() {
        assert_eq!(truncate("hello", 10), "hello");
        let s = "αβγδεζηθικλμνξοπ";
        let out = truncate(s, 8);
        assert!(out.contains("bytes cut by nib"));
        assert!(out.starts_with("αβ"));
        assert!(out.ends_with("οπ"));
    }

    #[test]
    fn test_text_call_recovery() {
        let raw = "<tool_call><function=bash><parameter=command>echo ok\n</parameter></function></tool_call>";
        assert_eq!(text_call(raw).as_deref(), Some("echo ok"));
        assert_eq!(text_call("<parameter=command></parameter>"), None);
        assert_eq!(text_call("plain response"), None);
    }

    #[test]
    fn test_load_config_and_provider_autodetect() {
        let tmp = TempDir::new("cfg");
        fs::create_dir_all(tmp.0.join(".nib")).unwrap();
        fs::write(tmp.0.join(".nib/config.json"), r#"{"max_turns": 42}"#).unwrap();

        let cfg = load_config_env(&tmp.0, None, &[("model".into(), "claude-sonnet-5-5".into())], &|k| {
            (k == "ANTHROPIC_API_KEY").then(|| "1".into())
        });
        assert_eq!(cfg["max_turns"], 42);
        assert_eq!(cfg["api_base"], "https://api.anthropic.com/v1");
        assert_eq!(cfg["api_key_env"], "ANTHROPIC_API_KEY");
        assert_eq!(cfg["api_format"], "anthropic");

        let cfg_or = load_config_env(&tmp.0, None, &[], &|k| (k == "OPENROUTER_API_KEY").then(|| "1".into()));
        assert_eq!(cfg_or["api_base"], "https://openrouter.ai/api/v1");
        assert_eq!(cfg_or["api_key_env"], "OPENROUTER_API_KEY");
        assert_eq!(cfg_or["api_format"], "openai");

        let cfg_explicit = load_config_env(
            &tmp.0,
            None,
            &[("api_base".into(), "http://127.0.0.1:8000/v1".into())],
            &|k| (k == "ANTHROPIC_API_KEY" || k == "NIB_API_KEY").then(|| "1".into()),
        );
        assert_eq!(cfg_explicit["api_base"], "http://127.0.0.1:8000/v1");
        assert_eq!(cfg_explicit["api_key_env"], "NIB_API_KEY");
        assert_eq!(cfg_explicit["api_format"], "openai");

        let cfg_zai = load_config_env(&tmp.0, None, &[], &|k| match k {
            "ZAI_API_KEY" => Some("zai-test".into()),
            "NIB_REASONING_EFFORT" => Some("high".into()),
            "NIB_API_FORMAT" => Some("openai".into()),
            "NIB_MODEL_CMD" => Some("/usr/local/bin/adapter".into()),
            _ => None,
        });
        assert_eq!(cfg_zai["api_base"], "https://api.z.ai/api/coding/paas/v4");
        assert_eq!(cfg_zai["api_key_env"], "ZAI_API_KEY");
        assert_eq!(cfg_zai["api_format"], "openai");
        assert_eq!(cfg_zai["reasoning_effort"], "high");
        assert_eq!(cfg_zai["model_cmd"], json!(["/usr/local/bin/adapter"]));
    }

    #[test]
    fn test_budget_request_timeout_caps_to_remaining_minutes() {
        // no budget: base timeout unchanged
        assert_eq!(budget_request_timeout(300.0, 0.0, 999.0), Some(Duration::from_secs(300)));
        // plenty left: base timeout
        assert_eq!(budget_request_timeout(300.0, 8.0, 10.0), Some(Duration::from_secs(300)));
        // 60s left of an 8 min budget: capped to remaining
        assert_eq!(budget_request_timeout(300.0, 8.0, 420.0), Some(Duration::from_secs(60)));
        // exhausted: no request
        assert_eq!(budget_request_timeout(300.0, 8.0, 479.5), None);
    }

    #[test]
    fn test_anthropic_view_image_tool_and_image_parts() {
        let msgs = vec![
            json!({"role": "user", "content": "go"}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "t1", "type": "function", "function": {"name": "view_image", "arguments": "{\"path\":\"/a.png\"}"}}]}),
            json!({"role": "tool", "tool_call_id": "t1", "content": "ok"}),
            json!({"role": "user", "content": [{"type": "text", "text": "img"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}]}),
        ];
        let req = openai_to_anthropic_req("claude-sonnet-5-5", 1024, &msgs, false, false);
        assert_eq!(req["tools"][1]["name"], "view_image");
        let last = req["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(last["content"][0]["type"], "tool_result");
        assert_eq!(last["content"][2]["type"], "image");
        assert_eq!(last["content"][2]["source"]["media_type"], "image/png");
        assert_eq!(last["content"][2]["source"]["data"], "AAAA");
    }

    #[test]
    fn test_anthropic_translation() {
        let msgs = vec![
            json!({"role": "system", "content": "sys prompt"}),
            json!({"role": "user", "content": "goal"}),
            json!({
                "role": "assistant",
                "content": "checking",
                "tool_calls": [{"id": "tc1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}}]
            }),
            json!({"role": "tool", "tool_call_id": "tc1", "content": "file.txt"}),
            json!({"role": "user", "content": "inbox ping"}),
        ];
        let req_nocache = openai_to_anthropic_req("claude-sonnet-5-5", 2048, &msgs, false, false);
        assert_eq!(req_nocache["system"], "sys prompt");
        assert_eq!(req_nocache["messages"].as_array().unwrap().len(), 3);
        assert_eq!(req_nocache["messages"][2]["role"], "user");
        assert_eq!(req_nocache["messages"][2]["content"][0]["type"], "tool_result");
        assert_eq!(req_nocache["messages"][2]["content"][1]["type"], "text");
        assert!(req_nocache["messages"][2]["content"][1].get("cache_control").is_none());
        assert_eq!(req_nocache["tools"][0]["input_schema"]["required"][0], "command");
        assert!(req_nocache["tools"][0].get("cache_control").is_none());

        let req_cached = openai_to_anthropic_req("claude-sonnet-5-5", 2048, &msgs, true, false);
        assert_eq!(req_cached["system"][0]["text"], "sys prompt");
        assert_eq!(req_cached["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(req_cached["tools"][1]["cache_control"]["type"], "ephemeral");
        assert_eq!(req_cached["messages"][2]["content"][1]["cache_control"]["type"], "ephemeral");

        let resp = json!({
            "stop_reason": "tool_use",
            "content": [
                {"type": "text", "text": "running"},
                {"type": "tool_use", "id": "tu_9", "name": "bash", "input": {"command": "pwd"}}
            ],
            "usage": {"input_tokens": 100, "cache_read_input_tokens": 50, "output_tokens": 25}
        });
        let oai = anthropic_to_openai_resp(&resp);
        assert_eq!(oai["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(oai["choices"][0]["message"]["content"], "running");
        assert_eq!(oai["choices"][0]["message"]["tool_calls"][0]["id"], "tu_9");
        assert_eq!(oai["usage"]["prompt_tokens"], 150);
        assert_eq!(oai["usage"]["completion_tokens"], 25);
        assert_eq!(oai["usage"]["prompt_tokens_details"]["cached_tokens"], 50);

        let max_tok_resp = json!({"stop_reason": "max_tokens", "content": [], "usage": {"input_tokens": 10, "output_tokens": 4096}});
        assert_eq!(anthropic_to_openai_resp(&max_tok_resp)["choices"][0]["finish_reason"], "length");
    }

    #[test]
    fn test_find_skills_lists_and_shadows() {
        let tmp = TempDir::new("skills");
        let home = TempDir::new("skills-home");
        let mk = |base: &Path, dir: &str, body: &str| {
            let d = base.join(dir);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("SKILL.md"), body).unwrap();
        };
        mk(&tmp.0, ".nib/skills/prove", "---\nname: prove\ndescription: Run the test before claiming.\n---\nbody\n");
        mk(&tmp.0, ".nib/skills/plain", "# Title\n\nFirst line is the description.\n");
        mk(&home.0, ".config/nib/skills/prove", "---\ndescription: home copy\n---\n");
        mk(&home.0, ".config/nib/skills/extra", "---\ndescription: from home\n---\n");
        fs::create_dir_all(tmp.0.join(".nib/skills/empty")).unwrap();
        let sk = find_skills(&tmp.0, Some(&home.0));
        let names: Vec<&str> = sk.iter().map(|s| s.0.as_str()).collect();
        assert_eq!(names, ["plain", "prove", "extra"]);
        assert_eq!(sk[0].1, "First line is the description.");
        assert_eq!(sk[1].1, "Run the test before claiming.");
        let block = skills_block(&sk);
        assert!(block.contains("- prove: Run the test before claiming. ("));
        assert!(block.replace('\\', "/").contains(".nib/skills/prove/SKILL.md"));
        assert_eq!(skills_block(&[]), "");
    }

    #[test]
    fn test_write_scaffold_no_clobber() {
        let tmp = TempDir::new("scaffold");
        cmd_init(&tmp.0);
        let run_path = tmp.0.join(".nib/bin/run");
        assert!(run_path.is_file());
        #[cfg(unix)]
        assert_ne!(fs::metadata(&run_path).unwrap().permissions().mode() & 0o111, 0);

        fs::write(&run_path, "#!/bin/sh\n# custom\n").unwrap();
        cmd_init(&tmp.0);
        assert_eq!(fs::read_to_string(&run_path).unwrap(), "#!/bin/sh\n# custom\n");
    }

    #[test]
    fn test_write_nib_agents_md_no_clobber() {
        let tmp = TempDir::new("nib-agents-md");
        cmd_init(&tmp.0);
        let p = tmp.0.join(".nib/AGENTS.md");
        assert_eq!(fs::read_to_string(&p).unwrap(), NIB_AGENTS_MD);
        assert!(NIB_AGENTS_MD.contains("## Primitives"));
        assert!(NIB_AGENTS_MD.contains("## Concepts"));

        fs::write(&p, "# my rules\n").unwrap();
        cmd_init(&tmp.0);
        assert_eq!(fs::read_to_string(&p).unwrap(), "# my rules\n");
    }

    #[test]
    fn test_drain_inbox_and_reload_if_edited() {
        let tmp = TempDir::new("inbox");
        let dir = tmp.0.join("agent");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        let mut agent = test_agent(dir.clone(), defaults(), vec![json!({"role": "system", "content": "s"})]);
        agent.save("running");

        fs::write(dir.join("inbox/002.msg"), "second").unwrap();
        fs::write(dir.join("inbox/001.msg"), "first").unwrap();
        agent.drain_inbox();
        assert_eq!(agent.msgs.len(), 3);
        assert_eq!(agent.msgs[1]["content"], "first");
        assert_eq!(agent.msgs[2]["content"], "second");
        assert!(dir.join("inbox/delivered/001.msg").is_file());

        fs::write(dir.join("transcript.json"), r#"[{"role":"user","content":"trimmed"}]"#).unwrap();
        assert!(agent.reload_if_edited().is_none());
        assert_eq!(agent.msgs.len(), 1);
        assert_eq!(agent.msgs[0]["content"], "trimmed");

        fs::write(dir.join("transcript.json"), "{not-json").unwrap();
        if let Some(w) = agent.reload_if_edited() {
            agent.msgs.push(w);
        }
        assert_eq!(agent.msgs.len(), 2);
        assert!(agent.msgs[1]["content"].as_str().unwrap().contains("not a valid JSON list"));
    }

    #[test]
    fn test_agent_run_openai_retries_and_tool_loop() {
        let tmp = TempDir::new("oai-run");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (base, rx, handle) = spawn_mock_http(vec![
            (429, json!({"error": "rate limit"})),
            (200, json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "   "}}], "usage": {"prompt_tokens": 5, "completion_tokens": 0}})),
            (200, json!({"choices": [{"finish_reason": "length", "message": {"role": "assistant", "content": "partial"}}], "usage": {"prompt_tokens": 5, "completion_tokens": 10}})),
            (200, json!({
                "choices": [{"finish_reason": "tool_calls", "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo nib_ok\"}"}}]
                }}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            })),
            (200, json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "finished"}}], "usage": {"prompt_tokens": 20, "completion_tokens": 4}})),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "run echo"})],
        );
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();

        let mut reqs = vec![];
        while let Ok(r) = rx.try_recv() {
            reqs.push(r);
        }
        assert_eq!(reqs.len(), 5);
        assert!(reqs[0].0.starts_with("POST /v1/chat/completions"));
        assert!(agent.msgs.iter().any(|m| m["role"] == "tool" && m["content"].as_str().unwrap().contains("nib_ok")));
        assert_eq!(read_meta(&dir)["status"], "done");
    }

    #[test]
    fn test_agent_run_anthropic_loop() {
        let tmp = TempDir::new("anth-run");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (base, rx, handle) = spawn_mock_http(vec![
            (200, json!({
                "stop_reason": "tool_use",
                "content": [{"type": "tool_use", "id": "tu1", "name": "bash", "input": {"command": "printf anth_ok"}}],
                "usage": {"input_tokens": 12, "output_tokens": 8}
            })),
            (200, json!({
                "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "all good"}],
                "usage": {"input_tokens": 25, "output_tokens": 6}
            })),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("claude-sonnet-5-5");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("anthropic");
        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "go"})],
        );
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();

        let r1 = rx.recv().unwrap();
        let r2 = rx.recv().unwrap();
        assert!(r1.0.starts_with("POST /v1/messages"));
        assert!(r1.2.to_ascii_lowercase().contains("anthropic-version: 2023-06-01"));
        assert_eq!(r2.1["messages"][2]["content"][0]["type"], "tool_result");
        assert!(r2.1["messages"][2]["content"][0]["content"].as_str().unwrap().contains("anth_ok"));
        assert_eq!(read_meta(&dir)["status"], "done");
    }

    #[test]
    fn test_agent_self_edits_transcript_via_bash() {
        let tmp = TempDir::new("self-edit");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let tpath = dir.join("transcript.json");
        let py = test_python();
        let mut hex = String::new();
        for b in tpath.to_string_lossy().as_bytes() {
            use std::fmt::Write;
            let _ = write!(hex, "{b:02x}");
        }
        let edit_cmd = format!(
            "{py} -c \"import json,pathlib;p=pathlib.Path(bytes.fromhex('{hex}').decode());d=json.loads(p.read_text());p.write_text(json.dumps([d[0],d[1],d[-1]]))\""
        );

        let (base, rx, handle) = spawn_mock_http(vec![
            (200, json!({
                "choices": [{"finish_reason": "tool_calls", "message": {
                    "role": "assistant", "content": "",
                    "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo BIG_LOG_PAYLOAD\"}"}}]
                }}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            })),
            (200, json!({
                "choices": [{"finish_reason": "tool_calls", "message": {
                    "role": "assistant", "content": "",
                    "tool_calls": [{"id": "c2", "type": "function", "function": {"name": "bash", "arguments": json!({"command": edit_cmd}).to_string()}}]
                }}],
                "usage": {"prompt_tokens": 50, "completion_tokens": 5}
            })),
            (200, json!({
                "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "compacted and done"}}],
                "usage": {"prompt_tokens": 20, "completion_tokens": 4}
            })),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "compact"})],
        );
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();

        let _r1 = rx.recv().unwrap();
        let r2 = rx.recv().unwrap();
        let r3 = rx.recv().unwrap();
        assert_eq!(r2.1["messages"].as_array().unwrap().len(), 4);
        assert_eq!(r3.1["messages"].as_array().unwrap().len(), 4);
        assert_eq!(r3.1["messages"][2]["tool_calls"][0]["id"], "c2");
        assert!(fs::read_to_string(dir.join("events.jsonl")).unwrap().contains("\"kind\":\"transcript_edited\""));
    }

    fn test_python() -> &'static str {
        ["python3", "python"]
            .into_iter()
            .find(|p| {
                Command::new(p)
                    .args(["-c", "import sys"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            })
            .unwrap_or("python3")
    }

    #[test]
    fn test_bash_timeout_kills_process() {
        let tmp = TempDir::new("timeout");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("out")).unwrap();
        let mut agent = test_agent(dir, defaults(), vec![]);
        let py = test_python();
        let res = agent.bash(&json!({"command": format!("{py} -c \"import time; time.sleep(10)\""), "timeout_s": 1}));
        assert!(res.contains("[killed after 1s timeout"), "unexpected output: {res}");
        let ok_empty = agent.bash(&json!({"command": "true"}));
        assert_eq!(ok_empty, "(ok, no output)");
    }

    #[test]
    fn test_model_cmd_stdio_tool_loop_and_nonretryable_exit() {
        let tmp = TempDir::new("model-cmd");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        let script = tmp.0.join("adapter.py");
        fs::write(
            &script,
            r#"import json, sys
req = json.load(sys.stdin)
assert req.get("reasoning_effort") == "high"
msgs = req["messages"]
if len(msgs) == 2:
    out = {
        "choices": [{"finish_reason": "tool_calls", "message": {
            "role": "assistant", "content": "",
            "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo adapter_ok\"}"}}]
        }}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "prompt_tokens_details": {"cached_tokens": 4}},
    }
else:
    assert any(m.get("role") == "tool" and "adapter_ok" in m.get("content", "") for m in msgs)
    out = {
        "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "done via adapter"}}],
        "usage": {"prompt_tokens": 20, "completion_tokens": 4, "prompt_tokens_details": {"cached_tokens": 15}},
    }
print(json.dumps(out))
"#,
        )
        .unwrap();

        let py = test_python();
        let mut cfg = defaults();
        cfg["model"] = json!("adapter-model");
        cfg["reasoning_effort"] = json!("high");
        cfg["model_cmd"] = json!([py, script.to_string_lossy()]);
        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "go"})],
        );
        assert_eq!(agent.run(), 0);
        let meta = read_meta(&dir);
        assert_eq!(meta["status"], "done");
        assert_eq!(meta["tok_cached"], 19);
        assert!(agent.meter().contains("(19 cached)"));

        // Exit code 2 stops immediately without retrying.
        let fail_script = tmp.0.join("fail.py");
        fs::write(&fail_script, "import sys\nsys.stderr.write('auth error')\nsys.exit(2)\n").unwrap();
        let mut cfg2 = defaults();
        cfg2["model_cmd"] = json!([py, fail_script.to_string_lossy()]);
        let mut agent2 = test_agent(dir.clone(), cfg2, vec![json!({"role": "user", "content": "go"})]);
        assert_eq!(agent2.run(), 1);
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert_eq!(evs.lines().filter(|l| l.contains("\"kind\":\"model_error\"")).count(), 1);
    }

    #[test]
    fn test_max_turns_zero_and_retry_after_and_200_error() {
        assert_eq!(parse_retry_after(Some("12")), Some(12));
        assert_eq!(parse_retry_after(Some("999")), Some(300));
        assert_eq!(parse_retry_after(Some("0")), Some(1));
        assert_eq!(parse_retry_after(Some("not-a-num")), None);

        let tmp = TempDir::new("zero-turns");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (base, rx, handle) = spawn_mock_http_with_headers(vec![
            (429, vec![("Retry-After", "1")], json!({"error": "slow down"})),
            (200, vec![], json!({"error": {"message": "overloaded"}})),
            (200, vec![], json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "ok"}}], "usage": {"prompt_tokens": 8, "completion_tokens": 2}})),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        cfg["max_turns"] = json!(0);
        cfg["reasoning_effort"] = json!("medium");
        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "go"})],
        );
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();

        let req = rx.recv().unwrap();
        assert_eq!(req.1["reasoning_effort"], "medium");
        assert_eq!(read_meta(&dir)["status"], "done");
        assert_eq!(read_meta(&dir)["turn"], 1);
    }

    #[test]
    fn test_resume_preserves_counters_from_meta() {
        let tmp = TempDir::new("resume-meta");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        let mut a1 = test_agent(
            dir.clone(),
            defaults(),
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "first"})],
        );
        a1.turn = 3;
        a1.tok_in = 100;
        a1.tok_out = 25;
        a1.tok_cached = 40;
        a1.ctx = 125;
        a1.cost = 0.015;
        a1.save("done");

        let prev = read_meta(&dir);
        let (base, _rx, handle) = spawn_mock_http(vec![(
            200,
            json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "resumed ok"}}], "usage": {"prompt_tokens": 50, "completion_tokens": 10, "prompt_tokens_details": {"cached_tokens": 30}}}),
        )]);
        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut a2 = Agent {
            dir: dir.clone(),
            cfg,
            msgs: vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "follow up"})],
            last_written: String::new(),
            turn: prev["turn"].as_u64().unwrap_or(0),
            tok_in: prev["tok_in"].as_u64().unwrap_or(0),
            tok_out: prev["tok_out"].as_u64().unwrap_or(0),
            tok_cached: prev["tok_cached"].as_u64().unwrap_or(0),
            empties: 0,
            ctx: prev["ctx"].as_u64().unwrap_or(0),
            cost: prev["cost_usd"].as_f64().unwrap_or(0.0),
            parent_chat: None,
            by_model: BTreeMap::new(),
            model_switches: vec![],
            start: Instant::now(),
            bg: 0,
            quiet: true,
            interactive: false,
            ephemeral: false,
            color: false,
            cancel: Arc::new(AtomicBool::new(false)),
            use_global_cancel: false,
            retry_base_ms: 1,
            last_cmd: String::new(),
            repeats: 0,
            acp_sink: None,
            work_dir: None,
        };
        assert_eq!(a2.run(), 0);
        handle.join().unwrap();
        let meta = read_meta(&dir);
        assert_eq!(meta["turn"], 4);
        assert_eq!(meta["tok_in"], 150);
        assert_eq!(meta["tok_out"], 35);
        assert_eq!(meta["tok_cached"], 70);
    }

    #[test]
    fn test_openai_sse_streaming_text_and_tool_calls() {
        let sse = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo \"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",\"type\":\"function\",\"function\":{\"name\":\"ba\",\"arguments\":\"{\\\"comm\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"sh\",\"arguments\":\"and\\\":\\\"ls\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20,\"prompt_tokens_details\":{\"cached_tokens\":60}}}\n\n",
            "data: [DONE]\n\n"
        );
        let mut streamed = String::new();
        let (resp, cancelled) = parse_openai_sse(io::Cursor::new(sse.as_bytes()), &|| false, |t| streamed.push_str(t), |_| {}).unwrap();
        assert!(!cancelled);
        assert_eq!(streamed, "Hello ");
        assert_eq!(resp["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(resp["choices"][0]["message"]["content"], "Hello ");
        assert_eq!(resp["choices"][0]["message"]["tool_calls"][0]["id"], "call_abc");
        assert_eq!(resp["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "bash");
        assert_eq!(resp["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"], "{\"command\":\"ls\"}");
        assert_eq!(resp["usage"]["prompt_tokens_details"]["cached_tokens"], 60);
    }

    #[test]
    fn test_anthropic_sse_streaming_text_and_tool_use() {
        let sse = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"cache_creation_input_tokens\":5,\"cache_read_input_tokens\":80}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Check \"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"bash\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"pwd\\\"}\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":15}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let mut streamed = String::new();
        let (resp, cancelled) = parse_anthropic_sse(io::Cursor::new(sse.as_bytes()), &|| false, |t| streamed.push_str(t), |_| {}).unwrap();
        assert!(!cancelled);
        assert_eq!(streamed, "Check ");
        assert_eq!(resp["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(resp["choices"][0]["message"]["tool_calls"][0]["id"], "tu_1");
        assert_eq!(resp["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"], "{\"command\":\"pwd\"}");
        assert_eq!(resp["usage"]["prompt_tokens"], 95);
        assert_eq!(resp["usage"]["completion_tokens"], 15);
        assert_eq!(resp["usage"]["prompt_tokens_details"]["cached_tokens"], 80);
    }

    #[test]
    fn test_sse_streaming_reasoning_and_thinking_deltas() {
        let oa_sse = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"plan step 1; \"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"step 2\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Done\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_r1\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\\\"id\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":40,\"completion_tokens\":12}}\n\n",
            "data: [DONE]\n\n"
        );
        let (mut oa_text, mut oa_think) = (String::new(), String::new());
        let (oa_resp, oa_canc) = parse_openai_sse(
            io::Cursor::new(oa_sse.as_bytes()),
            &|| false,
            |t| oa_text.push_str(t),
            |r| oa_think.push_str(r),
        )
        .unwrap();
        assert!(!oa_canc);
        assert_eq!(oa_think, "plan step 1; step 2");
        assert_eq!(oa_text, "Done");
        assert_eq!(oa_resp["choices"][0]["message"]["content"], "Done");
        assert_eq!(oa_resp["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"], "{\"command\":\"id\"}");

        let ant_sse = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":30,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":5}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"first \"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"second\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Answer\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_r1\",\"name\":\"bash\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"date\\\"}\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":9}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let (mut ant_text, mut ant_think) = (String::new(), String::new());
        let (ant_resp, ant_canc) = parse_anthropic_sse(
            io::Cursor::new(ant_sse.as_bytes()),
            &|| false,
            |t| ant_text.push_str(t),
            |r| ant_think.push_str(r),
        )
        .unwrap();
        assert!(!ant_canc);
        assert_eq!(ant_think, "first second");
        assert_eq!(ant_text, "Answer");
        assert_eq!(ant_resp["choices"][0]["message"]["content"], "Answer");
        assert_eq!(ant_resp["choices"][0]["message"]["tool_calls"][0]["id"], "tu_r1");
        assert_eq!(ant_resp["usage"]["prompt_tokens"], 35);
        assert_eq!(ant_resp["usage"]["completion_tokens"], 9);
    }

    #[test]
    fn test_cancel_flag_interrupts_bash() {
        let tmp = TempDir::new("cancel-bash");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("out")).unwrap();
        let mut agent = test_agent(dir, defaults(), vec![]);
        agent.interactive = true;
        let flag = agent.cancel.clone();
        let stopper = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            flag.store(true, Ordering::SeqCst);
        });
        let py = test_python();
        let res = agent.bash(&json!({"command": format!("{py} -c \"import time; time.sleep(10)\""), "timeout_s": 20}));
        stopper.join().unwrap();
        assert!(res.contains("[interrupted by user while executing bash]"), "unexpected res: {res}");
    }

    #[test]
    fn test_interactive_repl_slash_commands_and_multiturn_streaming() {
        let tmp = TempDir::new("repl");
        let root = &tmp.0;
        let dir = root.join(".nib/agents/main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        fs::create_dir_all(root.join(".nib/skills/demo")).unwrap();
        fs::write(root.join(".nib/skills/demo/SKILL.md"), "---\nname: demo\ndescription: Demo skill.\n---\nBody\n").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let sse_responses = vec![
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Running check.\"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\\\"echo repl_ok\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":30,\"completion_tokens\":10,\"prompt_tokens_details\":{\"cached_tokens\":10}}}\n\n",
                "data: [DONE]\n\n"
            ),
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Verified repl_ok.\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":45,\"completion_tokens\":8,\"prompt_tokens_details\":{\"cached_tokens\":35}}}\n\n",
                "data: [DONE]\n\n"
            ),
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Follow-up complete.\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":55,\"completion_tokens\":6,\"prompt_tokens_details\":{\"cached_tokens\":45}}}\n\n",
                "data: [DONE]\n\n"
            ),
        ];
        let handle = thread::spawn(move || {
            for sse in sse_responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let mut content_len = 0usize;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut buf = vec![0u8; content_len];
                reader.read_exact(&mut buf).unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });

        let mut cfg = defaults();
        cfg["model"] = json!("stream-test");
        cfg["api_base"] = json!(format!("http://{addr}/v1"));
        cfg["api_format"] = json!("openai");
        let mut agent = test_agent(dir.clone(), cfg, vec![]);
        agent.interactive = true;

        let script = "/help\n/skills\n/ls\nrun echo check\n/cost\n/compact 2\nnow finish up\n/exit\n";
        let mut cursor = io::Cursor::new(script.as_bytes());
        let rc = run_interactive_loop(&mut agent, root, "main", None, &mut cursor);
        handle.join().unwrap();

        assert_eq!(rc, 0);
        assert_eq!(agent.turn, 3);
        assert_eq!(agent.tok_cached, 90);
        assert_eq!(read_meta(&dir)["status"], "done");
        assert!(agent.msgs.iter().any(|m| m["role"] == "tool" && m["content"].as_str().unwrap().contains("repl_ok")));
    }

    #[test]
    fn test_interactive_repl_multiline_and_bang_escape() {
        let tmp = TempDir::new("repl-ml");
        let root = &tmp.0;
        let dir = root.join(".nib/agents/main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            let mut content_len = 0usize;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut buf = vec![0u8; content_len];
            reader.read_exact(&mut buf).unwrap();
            tx.send(String::from_utf8_lossy(&buf).into_owned()).unwrap();
            let sse = concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Multiline ack.\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":4}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            stream.write_all(resp.as_bytes()).unwrap();
        });

        let mut cfg = defaults();
        cfg["model"] = json!("stream-test");
        cfg["api_base"] = json!(format!("http://{addr}/v1"));
        cfg["api_format"] = json!("openai");
        let mut agent = test_agent(dir.clone(), cfg, vec![]);
        agent.interactive = true;

        let script = format!(
            "!{} -c \"open('bang.txt','w').write('ok')\"\nfirst line\\\nsecond line\n/exit\n",
            test_python()
        );
        let mut cursor = io::Cursor::new(script.as_bytes());
        let rc = run_interactive_loop(&mut agent, root, "main", None, &mut cursor);
        handle.join().unwrap();

        assert_eq!(rc, 0);
        assert_eq!(agent.turn, 1);
        assert_eq!(fs::read_to_string(root.join("bang.txt")).unwrap(), "ok");
        let req_json: Value = serde_json::from_str(&rx.recv().unwrap()).unwrap();
        let user_msg = req_json["messages"][1]["content"].as_str().unwrap();
        assert!(user_msg.contains("first line\nsecond line"), "missing multiline prompt: {user_msg}");
    }

    #[test]
    fn test_prompt_and_schema_timeout_defaults() {
        let tmp = TempDir::new("timeout-prompt");
        let tpath = tmp.0.join("transcript.json");

        let cfg = defaults();
        let msgs = build_initial_messages(&tmp.0, &cfg, "main", &tpath, "check");
        let sys = msgs[0]["content"].as_str().unwrap();
        assert!(sys.contains("default timeout is 120s (pass timeout_s up to 3600 or background=true"), "unexpected sys: {sys}");

        let mut custom_cfg = defaults();
        custom_cfg["timeout_s"] = json!(180);
        custom_cfg["max_timeout_s"] = json!(7200);
        let custom_msgs = build_initial_messages(&tmp.0, &custom_cfg, "main", &tpath, "check");
        let custom_sys = custom_msgs[0]["content"].as_str().unwrap();
        assert!(custom_sys.contains("default timeout is 180s (pass timeout_s up to 7200 or background=true"), "unexpected custom sys: {custom_sys}");

        let ant_req = openai_to_anthropic_req("claude-sonnet-5-5", 2048, &msgs, false, false);
        let ant_desc = ant_req["tools"][0]["input_schema"]["properties"]["timeout_s"]["description"].as_str().unwrap();
        assert!(ant_desc.contains("default 120"), "unexpected anthropic schema desc: {ant_desc}");

        let agent = test_agent(tmp.0.clone(), cfg, msgs);
        let oai_req = agent.openai_req_body();
        let oai_desc = oai_req["tools"][0]["function"]["parameters"]["properties"]["timeout_s"]["description"].as_str().unwrap();
        assert!(oai_desc.contains("default 120"), "unexpected openai schema desc: {oai_desc}");
    }

    #[test]
    fn test_parse_run_args_and_resolve_goal() {
        let s = |xs: &[&str]| xs.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();

        let p = parse_run_args(&s(&["-m", "gpt-6.2-astra", "--fresh", "model_extra=1", "fix tests", "-n", "rev"]), true).unwrap();
        assert_eq!(
            p,
            ParsedRunArgs {
                name: "rev".into(),
                name_explicit: true,
                detach: false,
                fresh: true,
                goal: Some("fix tests".into()),
                over: vec![("model".into(), "gpt-6.2-astra".into()), ("model_extra".into(), "1".into())],
            }
        );

        let before = parse_run_args(&s(&["model=gpt-6.2-astra", "fix tests"]), true).unwrap();
        assert_eq!(before.goal.as_deref(), Some("fix tests"));
        assert_eq!(before.over, vec![("model".into(), "gpt-6.2-astra".into())]);

        let dashdash = parse_run_args(&s(&["--model", "claude-sonnet-5-5", "--", "a=b"]), true).unwrap();
        assert_eq!(dashdash.goal.as_deref(), Some("a=b"));
        assert_eq!(dashdash.over, vec![("model".into(), "claude-sonnet-5-5".into())]);

        let leading_dash = parse_run_args(&s(&["--", "-literal-goal"]), true).unwrap();
        assert_eq!(leading_dash.goal.as_deref(), Some("-literal-goal"));

        assert_eq!(parse_run_args(&s(&["-d", "go"]), false).unwrap_err(), "unexpected argument: -d");
        assert_eq!(parse_run_args(&s(&["-m"]), true).unwrap_err(), "missing value for -m");
        assert_eq!(parse_run_args(&s(&["--model"]), true).unwrap_err(), "missing value for --model");
        assert_eq!(parse_run_args(&s(&["--bogus", "go"]), true).unwrap_err(), "unknown option: --bogus");

        let mut pipe = io::Cursor::new(b"summarize diff\n");
        assert_eq!(resolve_goal_text("-", &mut pipe).unwrap(), "summarize diff\n");
        let mut pipe2 = io::Cursor::new(b"check bug");
        assert_eq!(resolve_goal_text("@-", &mut pipe2).unwrap(), "check bug");
        let mut empty_pipe = io::Cursor::new(b"   \n");
        assert_eq!(resolve_goal_text("-", &mut empty_pipe).unwrap_err(), "empty goal on stdin");
    }

    #[test]
    fn test_interactive_resume_banner_and_fresh() {
        let tmp = TempDir::new("resume-fresh");
        let dir = tmp.0.join("main");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("transcript.json"), r#"[{"role":"user","content":"old"}]"#).unwrap();
        fs::write(dir.join("meta.json"), r#"{"turn":3,"ctx":1400}"#).unwrap();

        let p = parse_run_args(&["--fresh".into()], false).unwrap();
        assert!(p.fresh);
        assert!(p.goal.is_none());

        let mut agent = test_agent(
            dir.clone(),
            defaults(),
            vec![json!({"role": "user", "content": "old"})],
        );
        agent.turn = 3;
        agent.ctx = 1400;
        let notice = interactive_resume_notice(&agent, "main").unwrap();
        assert!(notice.contains("resumed \"main\""));
        assert!(notice.contains("turn 3"));
        assert!(notice.contains("1.4k ctx"));

        clear_agent_state(&dir).unwrap();
        assert!(!dir.join("transcript.json").exists());
        assert!(!dir.join("meta.json").exists());
        agent.msgs.clear();
        assert!(interactive_resume_notice(&agent, "main").is_none());
    }

    #[test]
    fn test_load_config_env_precedence_over_init_blanks() {
        let tmp = TempDir::new("cfg-precedence");
        let home = TempDir::new("cfg-prec-home");
        fs::create_dir_all(home.0.join(".config/nib")).unwrap();
        fs::create_dir_all(tmp.0.join(".nib")).unwrap();
        fs::write(
            home.0.join(".config/nib/config.json"),
            r#"{"model": "global-model", "api_base": "http://127.0.0.1:11434/v1", "api_key_env": "CUSTOM_KEY", "max_turns": 15, "max_cost_usd": 2.5}"#,
        )
        .unwrap();
        let blank_init = defaults_with(&|_| None);
        fs::write(tmp.0.join(".nib/config.json"), serde_json::to_string_pretty(&blank_init).unwrap()).unwrap();

        let kept_global = load_config_env(&tmp.0, Some(&home.0), &[], &|_| None);
        assert_eq!(kept_global["model"], "global-model");
        assert_eq!(kept_global["api_base"], "http://127.0.0.1:11434/v1");
        assert_eq!(kept_global["api_key_env"], "CUSTOM_KEY");
        assert_eq!(kept_global["max_turns"], 15);
        assert_eq!(kept_global["max_cost_usd"], 2.5);

        let mut edited_init = blank_init.clone();
        edited_init["max_turns"] = json!(50);
        fs::write(tmp.0.join(".nib/config.json"), serde_json::to_string_pretty(&edited_init).unwrap()).unwrap();
        let partial_local = load_config_env(&tmp.0, Some(&home.0), &[], &|_| None);
        assert_eq!(partial_local["model"], "global-model");
        assert_eq!(partial_local["api_base"], "http://127.0.0.1:11434/v1");
        assert_eq!(partial_local["api_key_env"], "CUSTOM_KEY");
        assert_eq!(partial_local["max_turns"], 50);
        assert_eq!(partial_local["max_cost_usd"], 2.5);

        fs::write(tmp.0.join(".nib/config.json"), r#"{"max_turns": 200}"#).unwrap();
        let sparse_local = load_config_env(&tmp.0, Some(&home.0), &[], &|_| None);
        assert_eq!(sparse_local["max_turns"], 200);
        assert_eq!(sparse_local["model"], "global-model");

        fs::write(tmp.0.join(".nib/config.json"), serde_json::to_string_pretty(&blank_init).unwrap()).unwrap();
        let env_wins = load_config_env(&tmp.0, Some(&home.0), &[], &|k| match k {
            "NIB_MODEL" => Some("gpt-6.2-astra".into()),
            "NIB_API_BASE" => Some("http://127.0.0.1:19999/v1".into()),
            "NIB_API_FORMAT" => Some("openai".into()),
            _ => None,
        });
        assert_eq!(env_wins["model"], "gpt-6.2-astra");
        assert_eq!(env_wins["api_base"], "http://127.0.0.1:19999/v1");
        assert_eq!(env_wins["api_format"], "openai");

        let cli_wins = load_config_env(&tmp.0, Some(&home.0), &[("model".into(), "cli-model".into())], &|k| {
            (k == "NIB_MODEL").then(|| "gpt-6.2-astra".into())
        });
        assert_eq!(cli_wins["model"], "cli-model");
    }

    #[test]
    fn test_goal_parsing_and_state_lifecycle() {
        assert_eq!(parse_goal_cmd(""), GoalCmd::Status);
        assert_eq!(parse_goal_cmd("status"), GoalCmd::Status);
        assert_eq!(parse_goal_cmd("PAUSE"), GoalCmd::Pause);
        assert_eq!(parse_goal_cmd("resume"), GoalCmd::Resume);
        assert_eq!(parse_goal_cmd("clear"), GoalCmd::Clear);

        let set = parse_goal_cmd("ship release --max-tokens 50000\n\nExtra context here");
        assert_eq!(
            set,
            GoalCmd::Set {
                objective: "ship release".into(),
                prompt: "ship release\n\nExtra context here".into(),
                token_budget: Some(50000),
            }
        );

        let (budget, cli) = parse_goal_cli_args(
            &["-n", "worker", "-m", "gpt-6.2-astra", "--max-tokens=2500", "--", "fix = bug"]
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert_eq!(budget, Some(2500));
        assert_eq!(cli.name, "worker");
        assert_eq!(cli.goal.as_deref(), Some("fix = bug"));
        assert_eq!(cli.over, vec![("model".into(), "gpt-6.2-astra".into())]);

        let tmp = TempDir::new("goal-state");
        let dir = tmp.0.join("main");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(format_goal_status(None), "No active /goal on this agent.");
        let rec = new_goal_record("finish tests", Some(1000));
        write_goal(&dir, &rec);
        let loaded = read_goal(&dir).unwrap();
        assert_eq!(loaded["objective"], "finish tests");
        assert_eq!(loaded["status"], "active");
        assert_eq!(loaded["tokenBudget"], 1000);
        let status_txt = format_goal_status(Some(&loaded));
        assert!(status_txt.contains("Goal status: active"));
        assert!(status_txt.contains("0 / 1000 tokens"));
        assert!(clear_goal(&dir));
        assert!(read_goal(&dir).is_none());
    }

    #[test]
    fn test_goal_multipass_loop_complete_and_budget_and_cancel() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let replies = [
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "pass 1 done"}}], "usage": {"prompt_tokens": 20, "completion_tokens": 5}}),
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": format!("all verified {GOAL_COMPLETE_MARKER}")}}], "usage": {"prompt_tokens": 30, "completion_tokens": 10}}),
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "working towards budget"}}], "usage": {"prompt_tokens": 80, "completion_tokens": 30}}),
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": format!("stopped {GOAL_CANCELLED_MARKER}")}}], "usage": {"prompt_tokens": 15, "completion_tokens": 5}}),
            ];
            for r in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut buf = vec![0u8; content_len];
                reader.read_exact(&mut buf).unwrap();
                let body = serde_json::to_string(&r).unwrap();
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });

        let tmp = TempDir::new("goal-loop");
        let base_cfg = || {
            let mut c = defaults();
            c["model"] = json!("goal-test");
            c["api_base"] = json!(format!("http://{addr}/v1"));
            c["api_format"] = json!("openai");
            c
        };

        // 1. Multi-pass continuation -> GOAL_COMPLETE
        let d1 = tmp.0.join(".nib/agents/g1");
        fs::create_dir_all(d1.join("inbox")).unwrap();
        fs::create_dir_all(d1.join("out")).unwrap();
        write_goal(&d1, &new_goal_record("finish 2 passes", None));
        let mut a1 = test_agent(d1.clone(), base_cfg(), vec![]);
        assert_eq!(run_goal_loop(&mut a1, &tmp.0, "g1", Some("do work")), 0);
        let g1 = read_goal(&d1).unwrap();
        assert_eq!(g1["status"], "complete");
        assert_eq!(g1["continuations"], 1);
        assert_eq!(g1["tokensUsed"], 65);

        // 2. --max-tokens budget enforcement -> budgetLimited
        let d2 = tmp.0.join(".nib/agents/g2");
        fs::create_dir_all(d2.join("inbox")).unwrap();
        fs::create_dir_all(d2.join("out")).unwrap();
        write_goal(&d2, &new_goal_record("respect budget", Some(50)));
        let mut a2 = test_agent(d2.clone(), base_cfg(), vec![]);
        assert_eq!(run_goal_loop(&mut a2, &tmp.0, "g2", Some("keep going")), 0);
        let g2 = read_goal(&d2).unwrap();
        assert_eq!(g2["status"], "budgetLimited");
        assert_eq!(g2["tokensUsed"], 110);

        // 3. GOAL_CANCELLED -> clears goal.json
        let d3 = tmp.0.join(".nib/agents/g3");
        fs::create_dir_all(d3.join("inbox")).unwrap();
        fs::create_dir_all(d3.join("out")).unwrap();
        write_goal(&d3, &new_goal_record("cancel gracefully", None));
        let mut a3 = test_agent(d3.clone(), base_cfg(), vec![]);
        assert_eq!(run_goal_loop(&mut a3, &tmp.0, "g3", Some("cancel now")), 0);
        assert!(read_goal(&d3).is_none());

        handle.join().unwrap();
    }

    #[test]
    fn test_init_root_targets_cwd_ignoring_ancestor_nib() {
        let tmp = TempDir::new("init-cwd");
        let parent = &tmp.0;
        let child = parent.join("child");
        fs::create_dir_all(parent.join(".nib")).unwrap();
        fs::create_dir_all(&child).unwrap();

        let target = init_root_from(&child, None);
        assert_eq!(target, child);
        cmd_init(&target);
        assert!(child.join(".nib/config.json").is_file());
        assert!(child.join(".nib/bin/run").is_file());

        let override_target = init_root_from(&child, Some("/custom-root"));
        assert_eq!(override_target, PathBuf::from("/custom-root"));
    }

    #[test]
    fn test_detached_spawn_per_agent_model_preserves_parent() {
        let tmp = TempDir::new("per-agent-model");
        let root = &tmp.0;
        cmd_init(root);
        let mut init_cfg = defaults();
        init_cfg["model"] = json!("parent-model");
        fs::write(root.join(".nib/config.json"), serde_json::to_string_pretty(&init_cfg).unwrap()).unwrap();

        let parsed = parse_run_args(
            &["-d", "-n", "worker", "-m", "worker-model", "child task"]
                .iter()
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>(),
            true,
        )
        .unwrap();
        assert_eq!(parsed.name, "worker");
        assert!(parsed.name_explicit);
        assert!(parsed.detach);
        assert_eq!(parsed.over, vec![("model".into(), "worker-model".into())]);
        let argv = build_detached_run_args(&parsed.name, &parsed.over, parsed.goal.as_deref().unwrap());
        assert_eq!(
            argv,
            vec!["_run", "-n", "worker", "model=worker-model", "--", "child task"]
        );

        let child_parsed = parse_run_args(&argv[1..], true).unwrap();
        let child_cfg = load_config_env(root, None, &child_parsed.over, &|k| {
            (k == "NIB_MODEL").then(|| "env-parent-model".into())
        });
        assert_eq!(child_cfg["model"], "worker-model");

        let (base, rx, handle) = spawn_mock_http(vec![
            (200, json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "parent done"}}], "usage": {"prompt_tokens": 10, "completion_tokens": 2}})),
            (200, json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "worker done"}}], "usage": {"prompt_tokens": 12, "completion_tokens": 3}})),
        ]);

        let parent_dir = root.join(".nib/agents/main");
        fs::create_dir_all(parent_dir.join("inbox")).unwrap();
        fs::create_dir_all(parent_dir.join("out")).unwrap();
        let mut p_cfg = load_config_env(root, None, &[], &|_| None);
        p_cfg["api_base"] = json!(base);
        p_cfg["api_format"] = json!("openai");
        let mut p_agent = test_agent(parent_dir.clone(), p_cfg, vec![json!({"role": "user", "content": "parent task"})]);
        assert_eq!(p_agent.run(), 0);

        let worker_dir = root.join(".nib/agents/worker");
        fs::create_dir_all(worker_dir.join("inbox")).unwrap();
        fs::create_dir_all(worker_dir.join("out")).unwrap();
        let mut w_cfg = child_cfg;
        w_cfg["api_base"] = json!(base);
        w_cfg["api_format"] = json!("openai");
        let mut w_agent = test_agent(worker_dir.clone(), w_cfg, vec![json!({"role": "user", "content": "child task"})]);
        assert_eq!(w_agent.run(), 0);
        handle.join().unwrap();

        let p_req = rx.recv().unwrap();
        let w_req = rx.recv().unwrap();
        assert_eq!(p_req.1["model"], "parent-model");
        assert_eq!(w_req.1["model"], "worker-model");
        assert_eq!(read_meta(&parent_dir)["model"], "parent-model");
        assert_eq!(read_meta(&worker_dir)["model"], "worker-model");
        let saved_root_cfg: Value = serde_json::from_str(&fs::read_to_string(root.join(".nib/config.json")).unwrap()).unwrap();
        assert_eq!(saved_root_cfg["model"], "parent-model");
    }

    #[test]
    fn test_concurrent_peer_edit_during_inflight_call_and_nib_edit() {
        let tmp = TempDir::new("concurrent-edit");
        let root = &tmp.0;
        let dir = root.join(".nib/agents/main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_tx, req_rx) = std::sync::mpsc::channel::<Value>();
        let handle = thread::spawn(move || {
            for turn in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_len = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut buf = vec![0u8; content_len];
                reader.read_exact(&mut buf).unwrap();
                let req_json: Value = serde_json::from_slice(&buf).unwrap();
                let _ = req_tx.send(req_json);
                if turn == 0 {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                }
                let body = if turn == 0 {
                    json!({
                        "choices": [{"finish_reason": "tool_calls", "message": {
                            "role": "assistant", "content": "",
                            "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo hi\"}"}}]
                        }}],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 4}
                    })
                } else {
                    json!({
                        "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "merged ok"}}],
                        "usage": {"prompt_tokens": 20, "completion_tokens": 4}
                    })
                }
                .to_string();
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(format!("http://{addr}/v1"));
        cfg["api_format"] = json!("openai");
        let dir_peer = dir.clone();
        let root_peer = root.to_path_buf();
        let cfg_peer = cfg.clone();
        let peer = thread::spawn(move || {
            entered_rx.recv().unwrap();
            let res = edit_transcript(
                &root_peer,
                &dir_peer,
                "main",
                &cfg_peer,
                &["append".into(), "user".into(), "peer steer during flight".into()],
                &mut io::empty(),
            )
            .unwrap();
            assert!(res.contains("appended user to main"));
            let py = test_python();
            let cmd = format!(
                "{py} -c \"import json,sys; d=json.load(sys.stdin); d.append({{'role':'user','content':'second steer'}}); print(json.dumps(d))\""
            );
            let res2 = edit_transcript(
                &root_peer,
                &dir_peer,
                "main",
                &cfg_peer,
                &["--cmd".into(), cmd],
                &mut io::empty(),
            )
            .unwrap();
            assert!(res2.contains("edited main via --cmd"));
            // Invalid JSON edit must leave transcript.json untouched.
            let bad = edit_transcript(
                &root_peer,
                &dir_peer,
                "main",
                &cfg_peer,
                &["--cmd".into(), "echo not-json".into()],
                &mut io::empty(),
            );
            assert!(bad.is_err());
            release_tx.send(()).unwrap();
        });

        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "start"})],
        );
        assert_eq!(agent.run(), 0);
        peer.join().unwrap();
        handle.join().unwrap();

        let _r1 = req_rx.recv().unwrap();
        let r2 = req_rx.recv().unwrap();
        let msgs2 = r2["messages"].as_array().unwrap();
        assert!(msgs2.iter().any(|m| m["content"] == "peer steer during flight"));
        assert!(msgs2.iter().any(|m| m["content"] == "second steer"));
        assert!(msgs2.iter().any(|m| m["role"] == "tool" && m["content"].as_str().unwrap().contains("hi")));
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(evs.contains("\"reconciled\":true"));
    }

    #[test]
    fn test_no_tools_openai_and_anthropic_single_reply() {
        let parsed = parse_run_args(
            &["-p", "--no-tools", "-m", "writer-model", "write summary"]
                .iter()
                .filter(|&&s| s != "-p")
                .map(|s| (*s).to_string())
                .collect::<Vec<_>>(),
            true,
        )
        .unwrap();
        assert_eq!(parsed.goal.as_deref(), Some("write summary"));
        assert!(parsed.over.contains(&("no_tools".into(), "true".into())));
        assert!(!parsed.name_explicit);

        let msgs = build_initial_messages(
            Path::new("."),
            &json!({"no_tools": true}),
            "main",
            Path::new(".nib/agents/main/transcript.json"),
            "summarize status",
        );
        assert_eq!(msgs[0]["content"], NO_TOOLS_PROMPT);
        assert_eq!(msgs[1]["content"], "summarize status");

        let ant_no_tools = openai_to_anthropic_req("claude-sonnet-5-5", 1024, &msgs, true, true);
        assert!(ant_no_tools.get("tools").is_none());

        let (base, rx, handle) = spawn_mock_http(vec![
            (200, json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "Clean update."}}], "usage": {"prompt_tokens": 15, "completion_tokens": 3}})),
            (200, json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": "Anthropic clean update."}], "usage": {"input_tokens": 14, "output_tokens": 4}})),
        ]);

        let tmp = TempDir::new("no-tools");
        let dir = tmp.0.join(".nib/agents/main");
        let mut oai_cfg = defaults();
        oai_cfg["model"] = json!("writer-model");
        oai_cfg["api_base"] = json!(base);
        oai_cfg["api_format"] = json!("openai");
        oai_cfg["no_tools"] = json!(true);
        let mut a1 = open_ephemeral_agent(dir.clone(), oai_cfg);
        a1.msgs = msgs.clone();
        assert_eq!(a1.run(), 0);
        assert!(!dir.join("transcript.json").exists());

        let mut ant_cfg = defaults();
        ant_cfg["model"] = json!("claude-sonnet-5-5");
        ant_cfg["api_base"] = json!(base);
        ant_cfg["api_format"] = json!("anthropic");
        ant_cfg["no_tools"] = json!(true);
        let mut a2 = open_ephemeral_agent(dir.clone(), ant_cfg);
        a2.msgs = msgs;
        assert_eq!(a2.run(), 0);
        handle.join().unwrap();

        let oai_req = rx.recv().unwrap();
        let ant_req = rx.recv().unwrap();
        assert!(oai_req.1.get("tools").is_none());
        assert!(ant_req.1.get("tools").is_none());
    }

    #[test]
    fn test_detect_providers_setup_and_smart_routing() {
        let tmp = TempDir::new("detect-setup");
        let home = tmp.0.join("home");
        let bin_dir = tmp.0.join("bin");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(home.join(".gemini/antigravity-cli")).unwrap();
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        for name in ["claude", "agy", "codex"] {
            let p = bin_dir.join(name);
            fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
            #[cfg(unix)]
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(home.join(".claude/.credentials.json"), r#"{"claudeAiOauth":{"accessToken":"t"}}"#).unwrap();
        fs::write(home.join(".gemini/antigravity-cli/antigravity-oauth-token"), r#"{"token":"t"}"#).unwrap();
        fs::write(home.join(".codex/auth.json"), r#"{"tokens":{"access_token":"t"}}"#).unwrap();

        let providers = detect_providers_with(
            &|k| match k {
                "OPENROUTER_API_KEY" => Some("sk-or-test".into()),
                "OPENAI_API_KEY" => Some("sk-oai-test".into()),
                "ANTHROPIC_API_KEY" => Some("sk-ant-test".into()),
                "ZAI_API_KEY" => Some("sk-zai-test".into()),
                _ => None,
            },
            Some(&home),
            Some(&bin_dir.to_string_lossy()),
            &|_, _| false,
            &|_| vec!["qwen3:8b".into()],
        );
        let ready: Vec<&str> = providers.iter().filter(|p| p.ready).map(|p| p.id.as_str()).collect();
        assert_eq!(ready, vec!["claude", "agy", "codex", "openrouter", "anthropic", "openai", "zai", "ollama"]);

        // Two-keystroke picker selects [2] -> claude/claude-sonnet-5-5 and persists cleanly without stale api_base.
        let mut out_buf = Vec::new();
        let mut cursor = io::Cursor::new(b"2\n".as_slice());
        let picked = interactive_pick_model(&providers, false, &mut cursor, &mut out_buf).unwrap();
        assert_eq!(picked.id, "claude/claude-sonnet-5-5");

        let cfg_path = home.join(".config/nib/config.json");
        let or_choice = providers
            .iter()
            .find(|p| p.id == "openrouter")
            .unwrap()
            .models[0]
            .clone();
        save_model_config(&cfg_path, &or_choice).unwrap();
        let raw_or: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(raw_or["api_key_env"], "OPENROUTER_API_KEY");
        save_model_config(&cfg_path, &picked).unwrap();
        let raw_sub: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(raw_sub["model"], "claude/claude-sonnet-5-5");
        assert!(raw_sub.get("api_base").is_none());
        assert!(raw_sub.get("api_key_env").is_none());

        // Smart routing selects exact matching provider when multiple API keys are exported.
        let env_multi = |k: &str| match k {
            "ANTHROPIC_API_KEY" | "OPENAI_API_KEY" | "OPENROUTER_API_KEY" | "ZAI_API_KEY" => Some("1".into()),
            _ => None,
        };
        let cfg_gpt = load_config_env(&tmp.0, None, &[("model".into(), "gpt-6.2-astra".into())], &env_multi);
        assert_eq!(cfg_gpt["api_key_env"], "OPENAI_API_KEY");
        let cfg_or_m = load_config_env(&tmp.0, None, &[("model".into(), "google/gemini-4-carbon".into())], &env_multi);
        assert_eq!(cfg_or_m["api_key_env"], "OPENROUTER_API_KEY");
        let cfg_glm = load_config_env(&tmp.0, None, &[("model".into(), "glm-5.4".into())], &env_multi);
        assert_eq!(cfg_glm["api_key_env"], "ZAI_API_KEY");
    }

    #[test]
    fn test_subscription_cli_routes_and_strips_api_keys() {
        assert_eq!(parse_subscription_model("claude/claude-opus-5-5"), Some((SubBackend::Claude, "claude-opus-5-5".into())));
        assert_eq!(parse_subscription_model("agy/gemini-4-carbon"), Some((SubBackend::Agy, "gemini-4-carbon".into())));
        assert_eq!(parse_subscription_model("codex/gpt-6.2-astra"), Some((SubBackend::Codex, "gpt-6.2-astra".into())));
        assert_eq!(normalize_agy_model("gemini-4-carbon", ""), "gemini-4-carbon-high");
        assert_eq!(normalize_agy_model("gemini-4-neon", "low"), "gemini-4-neon-low");
        assert_eq!(normalize_agy_model("gemini-4-carbon-medium", "high"), "gemini-4-carbon-medium");

        let tmp = TempDir::new("sub-cli");
        let py = test_python();

        let claude_script = tmp.0.join("mock_claude.py");
        let agy_script = tmp.0.join("mock_agy.py");
        let codex_script = tmp.0.join("mock_codex.py");
        let log_file = tmp.0.join("env_audit.jsonl");

        fs::write(
            &claude_script,
            format!(
                r#"import json, os, sys
stdin_s = sys.stdin.read()
with open({:?}, "a") as f:
    f.write(json.dumps({{"bin": "claude", "argv": sys.argv[1:], "api_key": os.environ.get("ANTHROPIC_API_KEY"), "auth_tok": os.environ.get("ANTHROPIC_AUTH_TOKEN")}}) + "\n")
has_schema = "--json-schema" in sys.argv
if has_schema and "[TOOL_RESULT" not in stdin_s:
    out = {{"structured_output": {{"content": "", "tool_calls": [{{"name": "bash", "command": "printf sub_claude_ok"}}]}}, "result": "", "usage": {{"input_tokens": 12, "cache_read_input_tokens": 30, "output_tokens": 6}}}}
else:
    out = {{"result": "claude plain ok" if not has_schema else "", "structured_output": None if not has_schema else {{"content": "claude tool loop ok", "tool_calls": []}}, "usage": {{"input_tokens": 20, "cache_read_input_tokens": 40, "output_tokens": 5}}}}
print(json.dumps(out))
"#,
                log_file.display()
            ),
        )
        .unwrap();
        fs::write(
            &agy_script,
            format!(
                r#"import json, os, sys
stdin_s = sys.stdin.read().strip()
has_stream = "--input-format" in sys.argv and "stream-json" in sys.argv
msg = None
if has_stream:
    assert "--output-format" in sys.argv and "stream-json" in sys.argv, sys.argv
    msg = json.loads(stdin_s.splitlines()[0])
    assert msg.get("event") == "user" and isinstance(msg.get("message", {{}}).get("content"), str), msg
with open({:?}, "a") as f:
    f.write(json.dumps({{"bin": "agy", "argv": sys.argv[1:], "gemini_key": os.environ.get("GEMINI_API_KEY"), "anthropic_key": os.environ.get("ANTHROPIC_API_KEY")}}) + "\n")
has_schema = "--json-schema" in sys.argv
if has_stream:
    assert "--agent" in sys.argv and "--settings" in sys.argv, sys.argv
    agent_val = sys.argv[sys.argv.index("--agent") + 1]
    assert agent_val == ("nib-bridge" if has_schema else "nib-plain"), (agent_val, has_schema)
    settings_val = sys.argv[sys.argv.index("--settings") + 1]
    with open(settings_val, "r") as sf:
        sc = json.load(sf)
    assert sc["toolPermission"] == "strict", sc
    assert sc["allowNonWorkspaceAccess"] is False, sc
    assert sc["permissions"]["deny"] == ["command(*)", "read_file(*)", "write_file(*)", "read_url(*)", "execute_url(*)", "mcp(*)"], sc
    with open(os.path.join(".agents", "agents", "nib-bridge.md"), "r") as bf:
        assert "  - finish" in bf.read()
    with open(os.path.join(".agents", "agents", "nib-plain.md"), "r") as pf:
        assert "tools: []" in pf.read()
if has_stream and has_schema:
    sp = sys.argv[sys.argv.index("--json-schema") + 1]
    assert os.path.isfile(sp), sp
    content = msg["message"]["content"]
    if "[TOOL_RESULT" not in content:
        out = {{"event": "result", "result": {{"status": "SUCCESS", "structured_output": {{"content": "", "tool_calls": [{{"name": "bash", "command": "printf sub_agy_ok"}}]}}, "usage": {{"input_tokens": 33, "cache_read_tokens": 10, "output_tokens": 4}}}}}}
    else:
        assert "sub_agy_ok" in content, content
        out = {{"event": "result", "result": {{"status": "SUCCESS", "structured_output": {{"content": "agy tool loop ok", "tool_calls": []}}, "usage": {{"input_tokens": 40, "cache_read_tokens": 15, "output_tokens": 5}}}}}}
elif has_stream:
    out = {{"event": "result", "result": {{"status": "SUCCESS", "response": "agy no-tools ok", "usage": {{"input_tokens": 33, "cache_read_tokens": 10, "output_tokens": 4}}}}}}
else:
    out = {{"status": "SUCCESS", "response": "agy no-tools ok", "usage": {{"input_tokens": 33, "cache_read_tokens": 10, "output_tokens": 4}}}}
print(json.dumps(out))
"#,
                log_file.display()
            ),
        )
        .unwrap();
        fs::write(
            &codex_script,
            format!(
                r#"import json, os, sys
_ = sys.stdin.read()
with open({:?}, "a") as f:
    f.write(json.dumps({{"bin": "codex", "argv": sys.argv[1:], "openai_key": os.environ.get("OPENAI_API_KEY")}}) + "\n")
print(json.dumps({{"type": "item.completed", "item": {{"type": "agent_message", "text": "codex plain ok"}}}}))
print(json.dumps({{"type": "turn.completed", "usage": {{"input_tokens": 45, "cached_input_tokens": 15, "output_tokens": 7}}}}))
"#,
                log_file.display()
            ),
        )
        .unwrap();

        let dir = tmp.0.join(".nib/agents/sub1");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        for (script_path, args_extra, check_env) in [
            (&claude_script, vec!["ANTHROPIC_API_KEY=sk-paid", "ANTHROPIC_AUTH_TOKEN=tok-paid"], "claude"),
            (&agy_script, vec!["GEMINI_API_KEY=gk-paid", "ANTHROPIC_API_KEY=sk-paid"], "agy"),
            (&codex_script, vec!["OPENAI_API_KEY=ok-paid"], "codex"),
        ] {
            let mut cmd = Command::new(py);
            cmd.arg(script_path);
            let dummy = test_agent(dir.clone(), defaults(), vec![json!({"role": "user", "content": "hi"})]);
            for kv in &args_extra {
                let (k, v) = kv.split_once('=').unwrap();
                cmd.env(k, v);
            }
            match check_env {
                "claude" => {
                    cmd.env_remove("ANTHROPIC_API_KEY").env_remove("ANTHROPIC_AUTH_TOKEN").env_remove("ANTHROPIC_BASE_URL");
                    cmd.args(["-p", "--model", "claude-opus-5-5", "--output-format", "json", "--json-schema", BASH_TOOL_SCHEMA_JSON]);
                }
                "agy" => {
                    cmd.env_remove("GEMINI_API_KEY").env_remove("GOOGLE_API_KEY").env_remove("ANTHROPIC_API_KEY");
                    cmd.args(["-p", "--model", &normalize_agy_model("gemini-4-carbon", "high"), "--output-format", "json"]);
                }
                _ => {
                    cmd.env_remove("OPENAI_API_KEY").env_remove("OPENAI_BASE_URL");
                    cmd.args(["exec", "--json", "-m", "gpt-6.2-astra", "-"]);
                }
            }
            let CmdOut { stdout: out_b, .. } = dummy.run_command_with_timeout(&mut cmd, b"go", Duration::from_secs(5)).unwrap();
            let out_s = String::from_utf8_lossy(&out_b);
            let backend = match check_env {
                "claude" => SubBackend::Claude,
                "agy" => SubBackend::Agy,
                _ => SubBackend::Codex,
            };
            let parsed = parse_subscription_output(backend, &out_s, check_env != "claude").unwrap();
            if check_env == "claude" {
                assert_eq!(parsed["choices"][0]["finish_reason"], "tool_calls");
                assert_eq!(parsed["usage"]["prompt_tokens"], 42);
            } else if check_env == "agy" {
                assert_eq!(parsed["choices"][0]["message"]["content"], "agy no-tools ok");
            } else {
                assert_eq!(parsed["choices"][0]["message"]["content"], "codex plain ok");
                assert_eq!(parsed["usage"]["prompt_tokens_details"]["cached_tokens"], 15);
            }
        }

        let logged = fs::read_to_string(&log_file).unwrap();
        let rows: Vec<Value> = logged.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(rows.len(), 3);
        assert!(rows[0]["api_key"].is_null());
        assert!(rows[0]["auth_tok"].is_null());
        assert!(rows[1]["gemini_key"].is_null());
        assert!(rows[1]["anthropic_key"].is_null());
        assert!(rows[1]["argv"].as_array().unwrap().contains(&json!("gemini-4-carbon-high")));
        assert!(rows[2]["openai_key"].is_null());

        let py_s = py.to_string();
        let cl_cmd = [py_s.clone(), claude_script.to_string_lossy().into_owned()];
        let ag_cmd = [py_s.clone(), agy_script.to_string_lossy().into_owned()];
        let cx_cmd = [py_s, codex_script.to_string_lossy().into_owned()];

        let mut ag_cl = test_agent(
            dir.clone(),
            defaults(),
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "hi"})],
        );
        let (cl1, _) = ag_cl.call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd)).unwrap();
        assert_eq!(cl1["choices"][0]["finish_reason"], "tool_calls");
        ag_cl.msgs.push(cl1["choices"][0]["message"].clone());
        ag_cl.msgs.push(json!({"role": "tool", "tool_call_id": "t1", "content": "sub_claude_ok"}));
        let (cl2, _) = ag_cl.call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd)).unwrap();
        assert_eq!(cl2["choices"][0]["message"]["content"], "claude tool loop ok");

        let mut ag_agy = test_agent(dir.clone(), json!({"request_timeout_s": 5, "no_tools": true, "reasoning_effort": "high"}), vec![json!({"role": "user", "content": "hi"})]);
        let (ag1, _) = ag_agy.call_subscription_cli_with(SubBackend::Agy, "gemini-4-carbon", Some(&ag_cmd)).unwrap();
        assert_eq!(ag1["choices"][0]["message"]["content"], "agy no-tools ok");

        let mut ag_agy_tools = test_agent(
            dir.clone(),
            json!({"request_timeout_s": 5, "no_tools": false, "reasoning_effort": "high"}),
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "hi"})],
        );
        let (agt1, _) = ag_agy_tools.call_subscription_cli_with(SubBackend::Agy, "gemini-4-carbon", Some(&ag_cmd)).unwrap();
        assert_eq!(agt1["choices"][0]["finish_reason"], "tool_calls");
        assert!(ag_agy_tools.dir.join("cli-schema.json").is_file());
        ag_agy_tools.msgs.push(agt1["choices"][0]["message"].clone());
        ag_agy_tools.msgs.push(json!({"role": "tool", "tool_call_id": "t1", "content": "sub_agy_ok"}));
        let (agt2, _) = ag_agy_tools.call_subscription_cli_with(SubBackend::Agy, "gemini-4-carbon", Some(&ag_cmd)).unwrap();
        assert_eq!(agt2["choices"][0]["message"]["content"], "agy tool loop ok");

        let mut ag_cdx = test_agent(dir, json!({"request_timeout_s": 5, "no_tools": false, "reasoning_effort": "medium"}), vec![json!({"role": "user", "content": "hi"})]);
        let (cx1, _) = ag_cdx.call_subscription_cli_with(SubBackend::Codex, "gpt-6.2-astra", Some(&cx_cmd)).unwrap();
        assert_eq!(cx1["choices"][0]["message"]["content"], "codex plain ok");
        assert!(ag_cdx.dir.join("cli-schema.json").is_file());
    }

    #[test]
    fn test_acp_stdio_jsonrpc_roundtrip() {
        let tmp = TempDir::new("acp-roundtrip");
        let (base, req_rx, handle) = spawn_mock_http(vec![
            (200, json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{"id": "call_acp_1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo acp_hi\"}"}}]
                    }
                }],
                "usage": {"prompt_tokens": 12, "completion_tokens": 4}
            })),
            (200, json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "ACP finished cleanly."}
                }],
                "usage": {"prompt_tokens": 22, "completion_tokens": 5}
            })),
        ]);

        fs::create_dir_all(tmp.0.join(".nib")).unwrap();
        fs::write(
            tmp.0.join(".nib/config.json"),
            serde_json::to_string_pretty(&json!({
                "model": "gpt-6.2-astra",
                "api_base": base,
                "api_format": "openai"
            }))
            .unwrap(),
        )
        .unwrap();

        struct SharedBuf(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let cwd_s = tmp.0.to_string_lossy().into_owned();
        let input = format!(
            "{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": &cwd_s, "mcpServers": []}})
        );

        // Step 1: initialize + session/new to obtain real sessionId, then drive set_model + prompt.
        let out_bytes = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(run_acp_loop(&tmp.0, io::Cursor::new(input.as_bytes()), SharedBuf(out_bytes.clone())), 0);
        let init_lines: Vec<Value> = String::from_utf8(out_bytes.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(init_lines[0]["id"], 1);
        assert_eq!(init_lines[0]["result"]["protocolVersion"], 1);
        assert_eq!(init_lines[0]["result"]["agentInfo"]["name"], "nib");
        let sid = init_lines[1]["result"]["sessionId"].as_str().unwrap().to_string();
        assert!(sid.starts_with("acp-"));

        let session_msgs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/load", "params": {"sessionId": &sid, "cwd": &cwd_s}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "session/set_model", "params": {"sessionId": &sid, "modelId": "custom-acp-model"}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "session/prompt", "params": {"sessionId": &sid, "prompt": [{"type": "text", "text": "run echo acp_hi"}]}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "unknown/method", "params": {}})
        );
        let out2 = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(run_acp_loop(&tmp.0, io::Cursor::new(session_msgs.as_bytes()), SharedBuf(out2.clone())), 0);
        handle.join().unwrap();

        let _r1 = req_rx.recv().unwrap();
        let r2 = req_rx.recv().unwrap();
        assert_eq!(r2.1["model"], "custom-acp-model");

        let rpc_lines: Vec<Value> = String::from_utf8(out2.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(rpc_lines.iter().any(|v| v["method"] == "session/update" && v["params"]["update"]["sessionUpdate"] == "tool_call"));
        assert!(rpc_lines.iter().any(|v| v["method"] == "session/update"
            && v["params"]["update"]["sessionUpdate"] == "tool_call_update"
            && v["params"]["update"]["status"] == "completed"
            && v["params"]["update"]["rawOutput"]["output"].as_str().unwrap().contains("acp_hi")));
        assert!(rpc_lines.iter().any(|v| v["method"] == "session/update"
            && v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            && v["params"]["update"]["content"]["text"] == "ACP finished cleanly."));
        let prompt_resp = rpc_lines.iter().find(|v| v["id"] == 5).unwrap();
        assert_eq!(prompt_resp["result"]["stopReason"], "end_turn");
        let unknown_resp = rpc_lines.iter().find(|v| v["id"] == 6).unwrap();
        assert_eq!(unknown_resp["error"]["code"], -32601);
    }

    #[test]
    fn test_canonicalize_transcript_strips_provider_fields_and_sanitizes_tool_ids() {
        let mut msgs = vec![
            json!({
                "role": "assistant",
                "content": [{"type": "text", "text": "Checking files"}],
                "reasoning_content": "private model thought",
                "reasoning": "another provider field",
                "tool_calls": [{
                    "id": "call.ds:0/bad",
                    "type": "function",
                    "index": 0,
                    "function": {"name": "bash", "arguments": {"command": "ls"}}
                }]
            }),
            json!({
                "role": "tool",
                "tool_call_id": "call.ds:0/bad",
                "name": "bash",
                "content": "file.py"
            }),
            json!({
                "role": "assistant",
                "content": "clean",
                "tool_calls": []
            }),
        ];
        canonicalize_transcript_msgs(&mut msgs);
        assert_eq!(msgs.len(), 3);
        let a0 = &msgs[0];
        assert!(a0.get("reasoning_content").is_none());
        assert!(a0.get("reasoning").is_none());
        assert_eq!(a0["content"], "Checking files");
        let mapped_id = a0["tool_calls"][0]["id"].as_str().unwrap();
        assert!(mapped_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        assert_eq!(a0["tool_calls"][0]["function"]["arguments"], "{\"command\":\"ls\"}");

        let t1 = &msgs[1];
        assert!(t1.get("name").is_none());
        assert_eq!(t1["tool_call_id"], mapped_id);
        assert_eq!(t1["content"], "file.py");

        assert!(msgs[2].get("tool_calls").is_none());

        // Cross-provider Anthropic payload must also preserve the mapped ID and zero private keys.
        let ant = openai_to_anthropic_req("claude-sonnet-5-5", 1024, &msgs, false, false);
        assert_eq!(ant["messages"][0]["content"][1]["id"], mapped_id);
        assert_eq!(ant["messages"][1]["content"][0]["tool_use_id"], mapped_id);
    }

    #[test]
    fn test_copy_chat_json_parent_id_continue_and_per_model_cost() {
        let tmp = TempDir::new("copy-chat-cost");
        let root = &tmp.0;
        let (base, req_rx, handle) = spawn_mock_http(vec![
            (200, json!({
                "choices": [{"finish_reason": "tool_calls", "message": {
                    "role": "assistant", "content": "", "reasoning_content": "ds thought",
                    "tool_calls": [{"id": "ds:call.0", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo step1 > out.txt\"}"}}]
                }}],
                "usage": {"prompt_tokens": 1000, "completion_tokens": 200, "cost_usd": 0.0001}
            })),
            (200, json!({
                "choices": [{"finish_reason": "tool_calls", "message": {
                    "role": "assistant", "content": "",
                    "tool_calls": [{"id": "call_carb_1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo step2 >> out.txt\"}"}}]
                }}],
                "usage": {"prompt_tokens": 2000, "completion_tokens": 300, "cost_usd": 0.0}
            })),
            (200, json!({
                "choices": [{"finish_reason": "stop", "message": {
                    "role": "assistant", "content": "ROUTED_DONE", "reasoning": "qwen thought"
                }}],
                "usage": {"prompt_tokens": 1500, "completion_tokens": 100}
            })),
        ]);

        // Step 1: Chat `ds` on DeepSeek for 1 turn (step_turns=1).
        let ds_dir = agents_dir(root).join("ds");
        fs::create_dir_all(ds_dir.join("inbox")).unwrap();
        fs::create_dir_all(ds_dir.join("out")).unwrap();
        let mut ds_cfg = defaults();
        ds_cfg["model"] = json!("deepseek-v4.1");
        ds_cfg["api_base"] = json!(base.clone());
        ds_cfg["api_format"] = json!("openai");
        ds_cfg["step_turns"] = json!(1);
        let mut ds_agent = open_agent(ds_dir.clone(), ds_cfg, false, false);
        ds_agent.work_dir = Some(root.to_path_buf());
        let ds_tpath = ds_dir.join("transcript.json");
        ds_agent.msgs = build_initial_messages(root, &ds_agent.cfg, "ds", &ds_tpath, "write step1 & step2");
        assert_eq!(ds_agent.run(), 0);
        let ds_meta = read_meta(&ds_dir);
        assert!((ds_meta["cost_usd"].as_f64().unwrap() - 0.0001).abs() < 1e-9);
        assert_eq!(ds_meta["by_model"]["deepseek-v4.1"]["turns"], 1);

        // Step 2: Copy `ds/transcript.json` -> `carb/transcript.json` and run 1 step on Carbon.
        let carb_dir = agents_dir(root).join("carb");
        fs::create_dir_all(carb_dir.join("inbox")).unwrap();
        fs::create_dir_all(carb_dir.join("out")).unwrap();
        fs::copy(ds_dir.join("transcript.json"), carb_dir.join("transcript.json")).unwrap();
        let mut carb_cfg = defaults();
        carb_cfg["model"] = json!("gemini-4-carbon");
        carb_cfg["api_base"] = json!(base.clone());
        carb_cfg["api_format"] = json!("openai");
        carb_cfg["step_turns"] = json!(1);
        let mut carb_agent = open_agent(carb_dir.clone(), carb_cfg, false, false);
        carb_agent.work_dir = Some(root.to_path_buf());
        assert_eq!(carb_agent.parent_chat.as_deref(), Some("ds"));
        assert!(carb_agent.msgs[0]["content"].as_str().unwrap().contains(&carb_dir.join("transcript.json").to_string_lossy().into_owned()));
        assert!(!carb_agent.msgs[0]["content"].as_str().unwrap().contains(&ds_dir.join("transcript.json").to_string_lossy().into_owned()));
        assert_eq!(carb_agent.run(), 0);
        let carb_meta = read_meta(&carb_dir);
        assert_eq!(carb_meta["parent_chat"], "ds");
        assert_eq!(carb_meta["by_model"]["gemini-4-carbon"]["turns"], 1);

        // Step 3: Copy `carb/transcript.json` -> `qw/transcript.json` and finish on Qwen with model_prices fallback.
        let qw_dir = agents_dir(root).join("qw");
        fs::create_dir_all(qw_dir.join("inbox")).unwrap();
        fs::create_dir_all(qw_dir.join("out")).unwrap();
        fs::copy(carb_dir.join("transcript.json"), qw_dir.join("transcript.json")).unwrap();
        let mut qw_cfg = defaults();
        qw_cfg["model"] = json!("qwen3.5");
        qw_cfg["api_base"] = json!(base);
        qw_cfg["api_format"] = json!("openai");
        qw_cfg["model_prices"] = json!({"qwen3.5": {"in": 1.0, "out": 2.0}});
        let mut qw_agent = open_agent(qw_dir.clone(), qw_cfg, false, false);
        qw_agent.work_dir = Some(root.to_path_buf());
        assert_eq!(qw_agent.parent_chat.as_deref(), Some("carb"));
        assert_eq!(qw_agent.run(), 0);
        let out_txt = fs::read_to_string(root.join("out.txt")).unwrap();
        assert!(out_txt.contains("step1") && out_txt.contains("step2"), "unexpected out.txt: {out_txt}");
        let qw_meta = read_meta(&qw_dir);
        assert_eq!(qw_meta["parent_chat"], "carb");
        let expected_qw_cost = 1500.0 * 1.0 / 1e6 + 100.0 * 2.0 / 1e6;
        assert!((qw_meta["cost_usd"].as_f64().unwrap() - expected_qw_cost).abs() < 1e-9);
        assert_eq!(qw_meta["by_model"]["qwen3.5"]["turns"], 1);

        // Verify sanitized tool call ID in outgoing requests across providers & final output on disk.
        let (_u1, b1, _h1) = req_rx.recv().unwrap();
        assert_eq!(b1["model"], "deepseek-v4.1");
        let (_u2, b2, _h2) = req_rx.recv().unwrap();
        assert_eq!(b2["model"], "gemini-4-carbon");
        let ds_id_sent = b2["messages"][2]["tool_calls"][0]["id"].as_str().unwrap();
        assert!(ds_id_sent.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        assert_eq!(b2["messages"][3]["tool_call_id"], ds_id_sent);
        let (_u3, b3, _h3) = req_rx.recv().unwrap();
        assert_eq!(b3["model"], "qwen3.5");
        handle.join().unwrap();

        let total_routed_cost = ds_meta["cost_usd"].as_f64().unwrap()
            + carb_meta["cost_usd"].as_f64().unwrap()
            + qw_meta["cost_usd"].as_f64().unwrap();
        assert!((total_routed_cost - (0.0001 + expected_qw_cost)).abs() < 1e-9);
    }

    fn spawn_mock_sse(sse_responses: Vec<String>) -> (String, std::sync::mpsc::Receiver<Value>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            for sse in sse_responses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let mut content_len = 0usize;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut buf = vec![0u8; content_len];
                reader.read_exact(&mut buf).unwrap();
                let req_json: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
                let _ = tx.send(req_json);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });
        (format!("http://{addr}/v1"), rx, handle)
    }

    #[test]
    fn test_interactive_model_switch_per_model_cost_and_copy_chat() {
        let tmp = TempDir::new("repl-switch-copy");
        let root = &tmp.0;
        let main_dir = agents_dir(root).join("main");
        fs::create_dir_all(main_dir.join("inbox")).unwrap();
        fs::create_dir_all(main_dir.join("out")).unwrap();
        fs::write(
            root.join("copy_chat.py"),
            "import os, shutil\nos.makedirs('.nib/agents/child', exist_ok=True)\nshutil.copy2('.nib/agents/main/transcript.json', '.nib/agents/child/transcript.json')\n",
        )
        .unwrap();

        let (base, req_rx, handle) = spawn_mock_sse(vec![
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Reply from model-a.\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":20,\"cost_usd\":0.0001}}\n\n",
                "data: [DONE]\n\n"
            )
            .to_string(),
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Reply from model-b.\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":150,\"completion_tokens\":30,\"cost_usd\":0.0003}}\n\n",
                "data: [DONE]\n\n"
            )
            .to_string(),
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Reply from child model-c.\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":180,\"completion_tokens\":25,\"cost_usd\":0.00005}}\n\n",
                "data: [DONE]\n\n"
            )
            .to_string(),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("model-a");
        cfg["api_base"] = json!(base.clone());
        cfg["api_format"] = json!("openai");
        let mut main_agent = open_agent(main_dir.clone(), cfg, true, false);
        main_agent.work_dir = Some(root.to_path_buf());
        main_agent.retry_base_ms = 1;

        let script = format!(
            "hello model-a\n/model model-b\nhello model-b\n/cost\n!{} copy_chat.py\n/exit\n",
            test_python()
        );
        let mut cursor = io::Cursor::new(script.as_bytes());
        assert_eq!(run_interactive_loop(&mut main_agent, root, "main", None, &mut cursor), 0);

        let main_meta = read_meta(&main_dir);
        assert_eq!(main_meta["model"], "model-b");
        assert!((main_meta["cost_usd"].as_f64().unwrap() - 0.0004).abs() < 1e-9);
        assert!((main_meta["by_model"]["model-a"]["cost_usd"].as_f64().unwrap() - 0.0001).abs() < 1e-9);
        assert!((main_meta["by_model"]["model-b"]["cost_usd"].as_f64().unwrap() - 0.0003).abs() < 1e-9);
        let switches = main_meta["model_switches"].as_array().unwrap();
        assert_eq!(switches.len(), 1);
        assert_eq!(switches[0]["from"], "model-a");
        assert_eq!(switches[0]["to"], "model-b");
        assert_eq!(switches[0]["source"], "interactive");
        let evs = fs::read_to_string(main_dir.join("events.jsonl")).unwrap();
        assert!(evs.contains("\"kind\":\"model_switch\""));

        let child_dir = agents_dir(root).join("child");
        fs::create_dir_all(child_dir.join("inbox")).unwrap();
        fs::create_dir_all(child_dir.join("out")).unwrap();
        let mut child_cfg = defaults();
        child_cfg["model"] = json!("model-c");
        child_cfg["api_base"] = json!(base);
        child_cfg["api_format"] = json!("openai");
        let mut child_agent = open_agent(child_dir.clone(), child_cfg, true, false);
        child_agent.work_dir = Some(root.to_path_buf());
        child_agent.retry_base_ms = 1;
        assert_eq!(child_agent.parent_chat.as_deref(), Some("main"));
        assert!(child_agent.msgs[0]["content"].as_str().unwrap().contains(&child_dir.join("transcript.json").to_string_lossy().into_owned()));
        assert!(child_agent.msgs[1]["content"].as_str().unwrap().contains("You are agent \"child\""));

        let mut child_cursor = io::Cursor::new(b"continue as child\n/exit\n".as_slice());
        assert_eq!(run_interactive_loop(&mut child_agent, root, "child", None, &mut child_cursor), 0);
        handle.join().unwrap();

        let r1 = req_rx.recv().unwrap();
        let r2 = req_rx.recv().unwrap();
        let r3 = req_rx.recv().unwrap();
        assert_eq!(r1["model"], "model-a");
        assert_eq!(r2["model"], "model-b");
        assert_eq!(r3["model"], "model-c");

        let child_meta = read_meta(&child_dir);
        assert_eq!(child_meta["parent_chat"], "main");
        assert!((child_meta["cost_usd"].as_f64().unwrap() - 0.00005).abs() < 1e-9);
        assert_eq!(child_meta["by_model"]["model-c"]["turns"], 1);
    }

    #[test]
    fn test_interactive_slash_msg_goal_compact_clear_and_ls_skills() {
        let tmp = TempDir::new("repl-parity");
        let root = &tmp.0;
        let main_dir = agents_dir(root).join("main");
        let worker_dir = agents_dir(root).join("worker");
        fs::create_dir_all(main_dir.join("inbox")).unwrap();
        fs::create_dir_all(main_dir.join("out")).unwrap();
        fs::create_dir_all(worker_dir.join("inbox")).unwrap();
        fs::create_dir_all(worker_dir.join("out")).unwrap();
        fs::create_dir_all(root.join(".nib/skills/demo")).unwrap();
        fs::write(root.join(".nib/skills/demo/SKILL.md"), "---\nname: demo\ndescription: Demo skill.\n---\nBody\n").unwrap();

        let (base, req_rx, handle) = spawn_mock_sse(vec![
            format!(
                "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\",\"content\":\"All checks passed. {GOAL_COMPLETE_MARKER}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":60,\"completion_tokens\":10,\"cost_usd\":0.00002}}}}\n\ndata: [DONE]\n\n"
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("parity-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let big_out = "O".repeat(800);
        let initial_msgs = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "initial task"}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo big\"}"}}]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": big_out}),
            json!({"role": "assistant", "content": "done step 1"}),
            json!({"role": "user", "content": "step 2"}),
            json!({"role": "assistant", "content": "done step 2"}),
        ];
        let mut agent = test_agent(main_dir.clone(), cfg, initial_msgs);
        agent.interactive = true;
        agent.work_dir = Some(root.to_path_buf());
        agent.retry_base_ms = 1;
        agent.ctx = 1234;

        let script = "/skills\n/ls\n/diff\n/msg worker hello from repl\n/compact 2\n/goal status\n/goal Finish check\n/exit\n";
        let mut cursor = io::Cursor::new(script.as_bytes());
        assert_eq!(run_interactive_loop(&mut agent, root, "main", None, &mut cursor), 0);
        let req = req_rx.recv().unwrap();
        handle.join().unwrap();

        // Compact truncated stale tool output before sending to model and logged compacted event
        assert!(req["messages"][3]["content"].as_str().unwrap().contains("older output cut to save context"));
        let evs = fs::read_to_string(main_dir.join("events.jsonl")).unwrap();
        assert!(evs.contains("\"kind\":\"compacted\""));
        assert!(evs.contains("\"elided\":1"));
        assert!(evs.contains("\"kind\":\"goal_complete\""));

        // /msg delivered inbox file to sibling worker
        let inbox_files: Vec<_> = fs::read_dir(worker_dir.join("inbox")).unwrap().filter_map(Result::ok).collect();
        assert_eq!(inbox_files.len(), 1);
        let msg_txt = fs::read_to_string(inbox_files[0].path()).unwrap();
        assert!(msg_txt.contains("hello from repl"));

        // /goal completed, now verify /goal pause and /goal clear lifecycle via handle_slash
        assert_eq!(read_goal(&main_dir).unwrap()["status"], "complete");
        assert!(matches!(handle_slash(&mut agent, root, "main", "/goal clear"), SlashAction::Continue));
        assert!(read_goal(&main_dir).is_none());

        write_goal(&main_dir, &new_goal_record("Pause lifecycle", None));
        assert!(matches!(handle_slash(&mut agent, root, "main", "/goal pause"), SlashAction::Continue));
        assert_eq!(read_goal(&main_dir).unwrap()["status"], "paused");

        // /clear resets transcript to empty array, ctx, and active goal
        assert!(main_dir.join("transcript.json").is_file());
        assert!(matches!(handle_slash(&mut agent, root, "main", "/clear"), SlashAction::Continue));
        let cleared_msgs: Vec<Value> = serde_json::from_str(&fs::read_to_string(main_dir.join("transcript.json")).unwrap()).unwrap();
        assert!(cleared_msgs.is_empty());
        assert!(read_goal(&main_dir).is_none());
        assert!(agent.msgs.is_empty());
        assert_eq!(agent.ctx, 0);
    }

    #[test]
    fn test_interleaved_reasoning_preserved_for_deepseek_and_stripped_otherwise() {
        assert_eq!(
            reasoning_history_policy(&json!({"model": "vendor/deepseek-ai/DeepSeek-V4.1-Flash-1017", "api_base": "http://127.0.0.1:4000/v1"})),
            (true, true)
        );
        assert_eq!(
            reasoning_history_policy(&json!({"model": "deepseek-v4.1-flash-1017", "api_base": "https://api.deepseek.com/v1"})),
            (true, true)
        );
        assert_eq!(
            reasoning_history_policy(&json!({"model": "z-ai/glm-5.3", "api_base": "http://127.0.0.1:4000/v1"})),
            (true, true)
        );
        assert_eq!(
            reasoning_history_policy(&json!({"model": "qwen/qwen3.6-35b-a3b", "api_base": "http://127.0.0.1:4000/v1"})),
            (true, false)
        );
        assert_eq!(
            reasoning_history_policy(&json!({"model": "gpt-5", "api_base": "https://api.openai.com/v1"})),
            (false, false)
        );
        assert_eq!(
            reasoning_history_policy(&json!({"model": "deepseek-v4.1-flash-1017", "send_reasoning": false})),
            (false, false)
        );

        let tmp = TempDir::new("reasoning-roundtrip");
        let root = &tmp.0;
        let ds_dir = agents_dir(root).join("ds_sse");
        fs::create_dir_all(ds_dir.join("inbox")).unwrap();
        fs::create_dir_all(ds_dir.join("out")).unwrap();

        let (sse_base, sse_rx, sse_handle) = spawn_mock_sse(vec![
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"check \"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"files\"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"ds.0/call\",\"type\":\"function\",\"function\":{\"name\":\"bash\",\"arguments\":\"{\\\"command\\\":\\\"echo r_ok\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":6}}\n\n",
                "data: [DONE]\n\n"
            ).to_string(),
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"verified\"}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"SSE_REASONING_DONE\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":8}}\n\n",
                "data: [DONE]\n\n"
            ).to_string(),
        ]);

        let mut ds_cfg = defaults();
        ds_cfg["model"] = json!("deepseek-v4.1-flash-1017");
        ds_cfg["api_base"] = json!(sse_base);
        ds_cfg["api_format"] = json!("openai");
        ds_cfg["stream"] = json!(true);
        let mut ds_agent = open_agent(ds_dir.clone(), ds_cfg.clone(), false, false);
        ds_agent.work_dir = Some(root.to_path_buf());
        let ds_tpath = ds_dir.join("transcript.json");
        ds_agent.msgs = build_initial_messages(root, &ds_agent.cfg, "ds_sse", &ds_tpath, "check reasoning retention");
        assert_eq!(ds_agent.run(), 0);
        let _r1 = sse_rx.recv().unwrap();
        let r2 = sse_rx.recv().unwrap();
        sse_handle.join().unwrap();
        assert_eq!(r2["messages"][2]["reasoning_content"], "check files");
        assert_eq!(ds_agent.msgs[2]["reasoning_content"], "check files");
        assert_eq!(ds_agent.msgs[4]["reasoning_content"], "verified");

        // Re-opening same DeepSeek agent preserves reasoning_content; cross-chat copy strips it, and fill_empty supplies "".
        let resumed = open_agent(ds_dir.clone(), ds_cfg.clone(), false, false);
        assert_eq!(resumed.msgs[2]["reasoning_content"], "check files");

        let copy_dir = agents_dir(root).join("ds_copy");
        fs::create_dir_all(copy_dir.join("inbox")).unwrap();
        fs::create_dir_all(copy_dir.join("out")).unwrap();
        fs::copy(ds_dir.join("transcript.json"), copy_dir.join("transcript.json")).unwrap();
        let copied = open_agent(copy_dir, ds_cfg.clone(), false, false);
        assert!(copied.msgs[2].get("reasoning_content").is_none());
        let copied_req = copied.openai_req_body();
        assert_eq!(copied_req["messages"][2]["reasoning_content"], "");

        // elide_old clears older assistant reasoning_content without changing elided tool count; fill_empty restores "" on send.
        let big = "y".repeat(900);
        let mut elide_msgs = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "task"}),
            json!({"role": "assistant", "content": "", "reasoning_content": "old thought", "tool_calls": [{"id": "c0", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo 0\"}"}}]}),
            json!({"role": "tool", "tool_call_id": "c0", "content": big}),
            json!({"role": "assistant", "content": "recent"}),
        ];
        assert_eq!(elide_old(&mut elide_msgs, 1), 1);
        assert!(elide_msgs[2].get("reasoning_content").is_none());
        let mut elide_ag = test_agent(ds_dir.clone(), ds_cfg, elide_msgs);
        assert_eq!(elide_ag.openai_req_body()["messages"][2]["reasoning_content"], "");

        // Switching to a non-reasoning model strips reasoning_content from transcript and request body.
        elide_ag.msgs[2]["reasoning_content"] = json!("before switch");
        elide_ag.record_model_switch("deepseek-v4.1-flash-1017", "gpt-5", "interactive");
        assert!(elide_ag.msgs[2].get("reasoning_content").is_none());

        // Non-reasoning model (gpt-5) strips stray/returned reasoning across turns.
        let gpt_dir = agents_dir(root).join("gpt5");
        fs::create_dir_all(gpt_dir.join("inbox")).unwrap();
        fs::create_dir_all(gpt_dir.join("out")).unwrap();
        let (http_base, http_rx, http_handle) = spawn_mock_http(vec![
            (200, json!({
                "choices": [{"finish_reason": "tool_calls", "message": {
                    "role": "assistant", "content": "", "reasoning_content": "should strip",
                    "tool_calls": [{"id": "call_g1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo g\"}"}}]
                }}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5}
            })),
            (200, json!({
                "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "GPT_DONE"}}],
                "usage": {"prompt_tokens": 20, "completion_tokens": 4}
            })),
        ]);
        let mut gpt_cfg = defaults();
        gpt_cfg["model"] = json!("gpt-5");
        gpt_cfg["api_base"] = json!(http_base);
        gpt_cfg["api_format"] = json!("openai");
        let mut gpt_ag = test_agent(
            gpt_dir,
            gpt_cfg,
            vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "hi"})],
        );
        gpt_ag.work_dir = Some(root.to_path_buf());
        assert_eq!(gpt_ag.run(), 0);
        let (_u1, _b1, _h1) = http_rx.recv().unwrap();
        let (_u2, b2, _h2) = http_rx.recv().unwrap();
        http_handle.join().unwrap();
        assert!(b2["messages"][2].get("reasoning_content").is_none());
    }

    #[test]
    fn test_subscription_cli_retries_transient_429_and_succeeds() {
        let py = test_python();
        let tmp = TempDir::new("sub-429-retry");
        let dir = tmp.0.join("agent");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        let count_file = tmp.0.join("count.txt");
        let mock_cli = tmp.0.join("mock_claude_429.py");
        fs::write(
            &mock_cli,
            format!(
                r#"import json, sys
from pathlib import Path
sys.stdin.read()
cf = Path({:?})
n = int(cf.read_text()) + 1 if cf.exists() else 1
cf.write_text(str(n))
if n <= 3:
    sys.stderr.write("API Error: 429 rate_limit exceeded\n")
    sys.exit(1)
print(json.dumps({{"result": "429 recovered ok", "usage": {{"input_tokens": 10, "output_tokens": 5}}}}))
"#,
                count_file.to_string_lossy().into_owned()
            ),
        )
        .unwrap();
        let mut ag = test_agent(
            dir.clone(),
            json!({"request_timeout_s": 5, "no_tools": true}),
            vec![json!({"role": "user", "content": "hi"})],
        );
        ag.retry_base_ms = 1;
        let cmd = [py.to_string(), mock_cli.to_string_lossy().into_owned()];
        let (resp, streamed) = ag.call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cmd)).unwrap();
        assert!(!streamed);
        assert_eq!(resp["choices"][0]["message"]["content"], "429 recovered ok");
        assert_eq!(fs::read_to_string(&count_file).unwrap().trim(), "4");
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert_eq!(evs.lines().filter(|l| l.contains("\"kind\":\"model_error\"")).count(), 3);
    }
}
