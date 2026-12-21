#![forbid(unsafe_code)]
// nib: a minimal agent loop. One tool (bash), a transcript the model can edit,
// a meter line after every turn. State lives in ./.nib/.
use command_group::CommandGroup;
#[cfg(windows)]
use command_group::GroupChild;
use fs4::fs_std::FileExt;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(windows)]
use std::sync::OnceLock;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    process, thread,
};

mod mcp;
mod tls;

/// Print a line to stdout, ignoring a closed pipe (`nib -p ... | head`, `nib goal | head`).
/// `println!` panics on EPIPE, which is fatal for a CLI piped into `head`.
macro_rules! outln {
    () => {{
        let _ = writeln!(io::stdout().lock());
    }};
    ($($arg:tt)*) => {{
        let _ = writeln!(io::stdout().lock(), $($arg)*);
    }};
}

/// Every HTTP client: ureq with the default roots plus an extra CA bundle when one is set
/// (`NIB_CA_FILE` / `SSL_CERT_FILE`), so nib works behind TLS-re-signing egress proxies.
pub(crate) fn http_agent() -> ureq::AgentBuilder {
    let b = ureq::AgentBuilder::new();
    if tls::extra_ca_file().is_some() {
        b.tls_config(tls::http_tls_config())
    } else {
        b
    }
}

static CANCELLED: AtomicBool = AtomicBool::new(false);

fn is_global_cancelled() -> bool {
    CANCELLED.load(Ordering::SeqCst)
}

fn clear_cancelled() {
    CANCELLED.store(false, Ordering::SeqCst);
}

fn install_sigint_handler() {
    // ctrlc registers SIGINT on Unix and a console CTRL_C_EVENT handler on
    // Windows, setting the global cancel flag for the active turn.
    let _ = ctrlc::set_handler(|| {
        CANCELLED.store(true, Ordering::SeqCst);
    });
}

#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(unix)]
type SpawnedChild = process::Child;
#[cfg(windows)]
type SpawnedChild = GroupChild;

/// True for the Unix `ETXTBSY` ("Text file busy", os error 26) spawn failure.
/// A concurrent fork in another thread can inherit a write fd to a script that
/// was just written, so exec fails until that child exits.
#[cfg_attr(not(unix), allow(dead_code))]
fn is_text_file_busy(e: &io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(26)
    }
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

/// Spawn `c`, briefly retrying only on ETXTBSY (up to 5 retries, 10-50ms backoff).
#[cfg_attr(not(unix), allow(dead_code))]
fn spawn_retry_text_busy(c: &mut Command) -> io::Result<process::Child> {
    let mut attempt = 0u64;
    loop {
        match c.spawn() {
            Err(e) if is_text_file_busy(&e) && attempt < 5 => {
                attempt += 1;
                thread::sleep(Duration::from_millis(10 * attempt));
            }
            other => return other,
        }
    }
}

#[cfg(unix)]
fn spawn_grouped(c: &mut Command) -> io::Result<SpawnedChild> {
    c.process_group(0);
    spawn_retry_text_busy(c)
}

#[cfg(windows)]
fn spawn_grouped(c: &mut Command) -> io::Result<SpawnedChild> {
    c.group().creation_flags(CREATE_NEW_PROCESS_GROUP).spawn()
}

#[cfg(unix)]
fn child_try_wait(c: &mut SpawnedChild) -> io::Result<Option<process::ExitStatus>> {
    c.try_wait()
}

#[cfg(windows)]
fn child_try_wait(c: &mut SpawnedChild) -> io::Result<Option<process::ExitStatus>> {
    c.inner().try_wait()
}

#[cfg(unix)]
fn child_wait(c: &mut SpawnedChild) -> io::Result<process::ExitStatus> {
    c.wait()
}

#[cfg(windows)]
fn child_wait(c: &mut SpawnedChild) -> io::Result<process::ExitStatus> {
    c.inner().wait()
}

#[cfg(unix)]
fn child_kill_group(c: &mut SpawnedChild) {
    if let Some(p) = rustix::process::Pid::from_raw(c.id() as i32) {
        let _ = rustix::process::kill_process_group(p, rustix::process::Signal::Kill);
    }
}

#[cfg(windows)]
fn child_kill_group(c: &mut SpawnedChild) {
    let _ = c.kill();
}

#[cfg(unix)]
fn child_take_stdio(
    c: &mut SpawnedChild,
) -> (
    Option<process::ChildStdin>,
    Option<process::ChildStdout>,
    Option<process::ChildStderr>,
) {
    (c.stdin.take(), c.stdout.take(), c.stderr.take())
}

#[cfg(windows)]
fn child_take_stdio(
    c: &mut SpawnedChild,
) -> (
    Option<process::ChildStdin>,
    Option<process::ChildStdout>,
    Option<process::ChildStderr>,
) {
    (
        c.inner().stdin.take(),
        c.inner().stdout.take(),
        c.inner().stderr.take(),
    )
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
            vec![
                "cmd".to_string(),
                "/D".to_string(),
                "/S".to_string(),
                "/C".to_string(),
            ]
        }
    }
}

// `.nib/AGENTS.md`: the intro nib writes into a project for the agents it runs.
const NIB_AGENTS_MD: &str = include_str!("../docs/default-agents.md");

const PROMPT: &str = "You are an agent running in nib, a minimal loop: it sends this conversation to you, runs the tool calls you make, and appends the results. Do the task accurately, efficiently, and completely. Verify your work with real checks before finishing.

Tool: bash(command, timeout_s?, background?). Each call starts a fresh shell in the working directory; default timeout is {timeout_s}s (pass timeout_s up to {max_timeout_s} or background=true for builds, installs, or long runs). background=true returns at once with a pid and a log file.

Your context is the file {transcript}, one message per line. nib reads it again before every turn and appends what you say. You may edit it to drop or shorten anything, under its lock (`flock` on `transcript.lock` beside it); the file as it stands is what gets sent next. When context reaches the warning threshold (default 80%, `context_warn_pct`), nib appends a `[nib WARNING]` (or `[nib CRITICAL]` at 92%) — compact old completed turns promptly to avoid `context_overflow`.

After each turn nib appends one line: turn, context size, tokens, cost, elapsed time. Messages from other agents and the user arrive as user messages. Start another agent with `nib -n <name> \"task\" &` and message it with `nib -n <name> \"msg\"`; `.nib/agents.jsonl` lists the agents and `.nib/agents/<name>/meta.json` is its meter. Exit when your turn is done: a stopped agent costs nothing, and a message wakes it. Everything nib stores is under {nibdir}.

Before stopping (replying without a tool call), check whether you can still make concrete progress toward your goal right now — if so, keep working instead of stopping early. Whenever you stop, you MUST decide when to wake up next and end your final reply with a single visible line so the user can see it in chat:
- `next wake: <ISO-8601 UTC or in <dur>> (reason: <short reason>)` to arm a one-shot self-wake (e.g. `next wake: in 30m (reason: check build)` or `next wake: 2026-12-15T04:00Z (reason: review results)`), or run `nib wake --in <dur> --reason \"...\"`, OR
- `next wake: none (reason: <short reason>)` if you intentionally decide not to schedule a follow-up wake (e.g. task complete or waiting on human input).
Say what was produced and where before that final line.
If you have a goal (`nib goal` prints it) and it is fully achieved, put `<!-- GOAL_COMPLETE -->` on its own line in that final reply and nib marks the goal done; `<!-- GOAL_CANCELLED -->` on its own line clears a goal that no longer applies. Goals marked `<!-- nib:ongoing -->` stay open.";

const SINGLE_SHOT_PROMPT: &str = "You are an agent running in nib, a minimal loop: it sends this conversation to you, runs the tool calls you make, and appends the results. Do the task accurately, efficiently, and completely. Verify your work with real checks before finishing.

Tool: bash(command, timeout_s?, background?). Each call starts a fresh shell in the working directory; default timeout is {timeout_s}s (pass timeout_s up to {max_timeout_s} or background=true for builds, installs, or long runs). background=true returns at once with a pid and a log file.

Your context is the file {transcript}, one message per line. nib reads it again before every turn and appends what you say. You may edit it to drop or shorten anything, under its lock (`flock` on `transcript.lock` beside it); the file as it stands is what gets sent next. When context reaches the warning threshold (default 80%, `context_warn_pct`), nib appends a `[nib WARNING]` (or `[nib CRITICAL]` at 92%) — compact old completed turns promptly to avoid `context_overflow`.

After each turn nib appends one line: turn, context size, tokens, cost, elapsed time. Everything nib stores is under {nibdir}.

This is a single-shot run: once you reply without a tool call, nib exits immediately and nothing will wake you later. Finish all work, wait for any in-flight or background jobs to complete, and verify your results before returning your final answer. Do not stop early or emit a `next wake:` line. Say what was produced and where in your final reply.";

const NO_TOOLS_PROMPT: &str =
    "You are a helpful assistant. Reply directly in clear plain text. Do not call tools.";

const HELP: &str = r#"nib - a minimal agent loop

  nib                                          interactive session (in a terminal)
  nib -i [-n NAME] [-m MODEL] [--fresh]        start the interactive session explicitly
  nib [-n NAME] [-m MODEL] [--fresh] [--no-tools] <task|@file|->
                                               run one task and exit when it ends; `-` reads the task from stdin
  nib -p ...                                   the same, explicitly
  nib -n <name> "task" &                       start an agent in the background
  nib goal [-n NAME] [--status S|--clear] [text|@file|-]
                                               read or set chat-scoped goal.md (+ registry)
  nib wake [-n NAME] [--at ISO|--in DUR|--clear] [--reason TEXT] [--no-timer] [--json]
                                               one-shot self-wake only (no repeatable crons; external messages auto-cancel)
  nib eta set TITLE --eta 16:30 --cost 3 [--why TEXT] [--org ORG] [--id ID] [--chat THR] [--agent NAME]
  nib eta close ID [--cost ACTUAL] | nib eta list [--org ORG] | nib eta
                                               ETA + predicted cost per work item (delegates to nib-eta on PATH)
  nib scaffold [--org ORG] [--print|--snapshot]
                                               print/snapshot the current scaffold (delegates to nib-scaffold on PATH)
  nib --acp                                    Agent Client Protocol server (JSON-RPC over stdio)

  -n, --name NAME    the agent, kept in .nib/agents/NAME (default: main)
  -m, --model MODEL  API model ID (or opencode-go/*). Subscription prefixes claude/*, agy/*,
                     codex/* were removed: advisors run as their own CLI sessions, not nib agents
      --fresh        drop the agent's transcript and meter before it starts
      --no-tools     omit the bash tool and answer in one turn
  key=value           override a setting (max_turns=0, api_base=..., ...)

A task sent to a running agent is a message: it arrives before the agent's
next step and the command returns at once. A stopped agent wakes and continues
from its transcript.

Interactive commands: /help /diff /cost /model /goal /wake /clear /exit · !<sh> · \ multiline
Subscription backends (claude/*, agy/*, codex/*) are REMOVED: advisors are their own CLI sessions.
OpenCode Go: opencode-go/*
API providers: ANTHROPIC_API_KEY, OPENAI_API_KEY, OPENROUTER_API_KEY,
DEEPSEEK_API_KEY, GEMINI_API_KEY, ZAI_API_KEY, or NIB_API_BASE / model_cmd.
Settings: .nib/config.json (then ~/.config/nib/config.json).
Rules: AGENTS.md files load into the system message. Skills are folders with a
SKILL.md; each one's name and description go into the system message and the
agent reads the file when the work matches. skills=off disables them.
State: NIB_STATE_DIR (default: <root>/.nib)/agents/NAME/{transcript.jsonl,goal.md,wake.json,events.jsonl,meta.json,inbox/,out/}
Registry: NIB_STATE_DIR/agents.jsonl, one line per agent: name, pid, parent, task, status.
Env: NIB_ROOT overrides project root; NIB_STATE_DIR overrides state/transcripts only.
Stop an agent with: kill <pid>. Edit a transcript under its lock:
  flock .nib/agents/NAME/transcript.lock <command>"#;

const DEFAULT_API_BASE: &str = "https://api.openai.com/v1";
const DEFAULT_API_KEY_ENV: &str = "NIB_API_KEY";
const PROVIDER_ENVS: &[(&str, &str, &str)] = &[
    (
        "OPENROUTER_API_KEY",
        "https://openrouter.ai/api/v1",
        "openai",
    ),
    (
        "ANTHROPIC_API_KEY",
        "https://api.anthropic.com/v1",
        "anthropic",
    ),
    ("OPENAI_API_KEY", "https://api.openai.com/v1", "openai"),
    ("DEEPSEEK_API_KEY", "https://api.deepseek.com/v1", "openai"),
    (
        "GEMINI_API_KEY",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "openai",
    ),
    (
        "ZAI_API_KEY",
        "https://api.z.ai/api/coding/paas/v4",
        "openai",
    ),
];

const BASH_TOOL_SCHEMA_JSON: &str = r#"{"type":"object","properties":{"content":{"type":"string","description":"Final plain-text answer to the user ONLY when the task is completely finished and tool_calls is []. Must be empty string \"\" whenever tool_calls is non-empty. Never put a bash or python command here to run it."},"tool_calls":{"type":"array","description":"Shell commands (bash) or image views (view_image) to execute next in the workspace. Every bash/python command or image view you want to run must go here with content \"\". Leave empty [] ONLY when the entire task is done.","items":{"type":"object","properties":{"name":{"type":"string","enum":["bash","view_image"]},"command":{"type":"string","description":"Exact shell command to execute when name is \"bash\"."},"timeout_s":{"type":"integer"},"background":{"type":"boolean"},"path":{"type":"string","description":"Image file path (png, jpg, gif, webp) to inspect visually when name is \"view_image\"."}},"required":["name"],"additionalProperties":false}}},"required":["content","tool_calls"],"additionalProperties":false}"#;

/// The same schema in the strict form `codex exec --output-schema` enforces: every
/// property is required and allows no others, so the optional ones are nullable.
const CODEX_BASH_TOOL_SCHEMA_JSON: &str = r#"{"type":"object","properties":{"content":{"type":"string","description":"Final plain-text answer to the user ONLY when the task is completely finished and tool_calls is []. Must be empty string \"\" whenever tool_calls is non-empty. Never put a bash or python command here to run it."},"tool_calls":{"type":"array","description":"Shell commands (bash) or image views (view_image) to execute next in the workspace. Every bash/python command or image view you want to run must go here with content \"\". Leave empty [] ONLY when the entire task is done.","items":{"type":"object","properties":{"name":{"type":"string","enum":["bash","view_image"]},"command":{"type":["string","null"],"description":"Exact shell command to execute when name is \"bash\"; null for view_image."},"timeout_s":{"type":["integer","null"]},"background":{"type":["boolean","null"]},"path":{"type":["string","null"],"description":"Image file path (png, jpg, gif, webp) to inspect visually when name is \"view_image\"; null for bash."}},"required":["name","command","timeout_s","background","path"],"additionalProperties":false}}},"required":["content","tool_calls"],"additionalProperties":false}"#;

static AGY_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static CLI_IMG_SEQ: AtomicU64 = AtomicU64::new(0);
static UUID_SEQ: AtomicU64 = AtomicU64::new(0);

const DEFAULT_CODEX_RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
const DEFAULT_OPENCODE_GO_API_BASE: &str = "https://opencode.ai/inference/go/openai/v1";
const DEFAULT_OPENCODE_GO_MODEL: &str = "deepseek-v4.1-flash";
// Sail Research: flex tier runs only as background /v1/responses jobs that we poll.
const DEFAULT_SAIL_API_BASE: &str = "https://api.sailresearch.com/v1";
const SAIL_API_KEY_ENV: &str = "SAIL_API_KEY";
const SAIL_DEFAULT_MODEL: &str = "deepseek-ai/DeepSeek-V4.1-Flash-1214";
/// Fallback flex prices ($ per 1M: input, cache read, output) used only when
/// Sail's /v1/models price table cannot be read. Live prices come from
/// `pricing_usd_per_million_tokens` and are cached for an hour.
const SAIL_FLEX_PRICES: (f64, f64, f64) = (0.05, 0.0, 0.15);
const SAIL_PRICE_TTL: Duration = Duration::from_secs(3600);
static SAIL_MODELS_CACHE: std::sync::Mutex<BTreeMap<String, (Instant, Value)>> =
    std::sync::Mutex::new(BTreeMap::new());

const AGY_BRIDGE_AGENT_MD: &str = "---\nname: nib-bridge\ndescription: Stateless model relay for external tool execution.\ntools:\n  - read_file\n  - finish\nmainAgent: true\nsubagent: false\n---\nYou are a stateless model relay for external tool execution. Never invoke any native shell, file-writing, or web tools, and NEVER call read_file on user project or system paths. ONLY call read_file on staged image paths explicitly listed in `[nib] staged image` lines so you can view their pixels, then call finish matching the JSON output schema. To run a shell command, call finish with tool_calls: [{\"name\":\"bash\",\"command\":\"...\"}] and content: \"\". To visually inspect an image file from the workspace, call finish with tool_calls: [{\"name\":\"view_image\",\"path\":\"...\"}] and content: \"\". Only call finish with non-empty content and tool_calls: [] when the entire task is done.\n";

const AGY_PLAIN_AGENT_MD: &str = "---\nname: nib-plain\ndescription: Stateless non-agentic model relay with zero built-in tools.\ntools: []\nmainAgent: true\nsubagent: false\n---\nYou are a stateless non-agentic model relay with zero built-in tools. Respond directly to the user prompt.\n";

const AGY_DENY_SETTINGS_JSON: &str = r#"{"toolPermission":"request-review","allowNonWorkspaceAccess":false,"permissions":{"deny":["command(*)","write_file(*)","read_url(*)","execute_url(*)","mcp(*)"]}}"#;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SubBackend {
    #[allow(dead_code)] // matched for historical routing; no longer constructed (backends removed)
    Claude,
    Agy,
    Codex,
}

/// Prefix-verified CLI session handle reused across turns for prompt caching.
#[derive(Clone, Debug, PartialEq)]
struct SubCliSession {
    backend: SubBackend,
    model_key: String,
    session_id: String,
    sys_prompt: String,
    synced_msgs: Vec<Value>,
    cli_cum_usage: (u64, u64, u64),
}

struct SubCliParsed {
    resp: Value,
    session_id: Option<String>,
    raw_usage: Value,
}

fn is_cli_auth_error(low: &str) -> bool {
    low.contains("not logged in")
        || low.contains("please login")
        || low.contains("log in")
        || low.contains("authentication required")
        || low.contains("not authenticated")
        || low.contains("unauthorized")
        || low.contains("401")
}

enum PersistentTurnErr {
    Interrupted,
    TimedOut(u64),
    Broken(String),
    Exited {
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
}

/// Long-lived `agy --input-format stream-json --output-format stream-json` worker
/// kept alive across turns to avoid per-turn CLI startup overhead.
struct PersistentAgyProc {
    key: String,
    child: process::Child,
    stdin: Option<process::ChildStdin>,
    stdout_rx: mpsc::Receiver<Option<String>>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
}

impl PersistentAgyProc {
    fn spawn(cmd: &mut Command, key: String) -> Result<Self, String> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| {
            let not_found = e.kind() == io::ErrorKind::NotFound;
            format!("spawn_err:{not_found}:{e}")
        })?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "spawn_err:false:missing stdout pipe".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "spawn_err:false:missing stderr pipe".to_string())?;
        let (tx, rx) = mpsc::channel::<Option<String>>();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        let _ = tx.send(None);
                        break;
                    }
                    Ok(_) => {
                        if tx.send(Some(line.clone())).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = tx.send(None);
                        break;
                    }
                }
            }
        });
        let stderr_tail: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = stderr_tail.clone();
        thread::spawn(move || {
            let mut r = stderr;
            let mut chunk = [0u8; 4096];
            loop {
                match r.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut b) = stderr_buf.lock() {
                            b.extend_from_slice(&chunk[..n]);
                            if b.len() > 16_384 {
                                let excess = b.len() - 16_384;
                                b.drain(..excess);
                            }
                        }
                    }
                }
            }
        });
        Ok(Self {
            key,
            child,
            stdin,
            stdout_rx: rx,
            stderr_tail,
        })
    }

    fn is_alive(&mut self) -> bool {
        self.stdin.is_some() && matches!(self.child.try_wait(), Ok(None))
    }

    fn kill_now(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn take_stderr_string(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }

    fn clear_stderr(&self) {
        if let Ok(mut b) = self.stderr_tail.lock() {
            b.clear();
        }
    }

    /// Sends one NDJSON user line and reads events until `{"event":"result",...}` or EOF.
    /// Returns `(turn_stdout, process_exited_cleanly)`.
    fn send_and_read_turn(
        &mut self,
        ndjson_line: &str,
        timeout: Duration,
        cancel: &dyn Fn() -> bool,
    ) -> Result<(String, bool), PersistentTurnErr> {
        if !self.is_alive() {
            return Err(PersistentTurnErr::Broken(
                "process exited before turn".into(),
            ));
        }
        self.clear_stderr();
        if let Some(ref mut sin) = self.stdin {
            if let Err(e) = sin
                .write_all(ndjson_line.as_bytes())
                .and_then(|()| sin.flush())
            {
                self.kill_now();
                return Err(PersistentTurnErr::Broken(format!("stdin write: {e}")));
            }
        } else {
            return Err(PersistentTurnErr::Broken("stdin closed".into()));
        }

        let deadline = Instant::now() + timeout;
        let mut turn_out = String::new();
        loop {
            if cancel() {
                self.kill_now();
                return Err(PersistentTurnErr::Interrupted);
            }
            if Instant::now() >= deadline {
                self.kill_now();
                return Err(PersistentTurnErr::TimedOut(timeout.as_secs()));
            }
            match self.stdout_rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Some(line)) => {
                    let is_result = serde_json::from_str::<Value>(line.trim())
                        .ok()
                        .and_then(|v| {
                            v.get("event")
                                .and_then(|e| e.as_str())
                                .map(|s| s == "result")
                        })
                        .unwrap_or(false);
                    turn_out.push_str(&line);
                    if is_result {
                        return Ok((turn_out, false));
                    }
                }
                Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let mut exit_code = None;
                    for _ in 0..50 {
                        match self.child.try_wait() {
                            Ok(Some(st)) => {
                                exit_code = st.code();
                                break;
                            }
                            Ok(None) => thread::sleep(Duration::from_millis(10)),
                            Err(_) => break,
                        }
                    }
                    if exit_code.is_none() {
                        let _ = self.child.kill();
                        if let Ok(st) = self.child.wait() {
                            exit_code = st.code();
                        }
                    }
                    self.stdin.take();
                    if exit_code == Some(0) && !turn_out.trim().is_empty() {
                        return Ok((turn_out, true));
                    }
                    return Err(PersistentTurnErr::Exited {
                        code: exit_code,
                        stdout: turn_out,
                        stderr: self.take_stderr_string(),
                    });
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

impl Drop for PersistentAgyProc {
    fn drop(&mut self) {
        self.stdin.take();
        for _ in 0..50 {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Subscription backends (Claude Code CLI, Antigravity CLI, Codex CLI) were REMOVED from the nib
/// harness (the owner via Claude Code 2026-12-20): an advisor is its own subscription session run by its
/// own CLI, never a nib agent riding a subscription seat. These model ids are refused everywhere.
fn removed_subscription_model(model: &str) -> Option<&'static str> {
    let m = model.trim().to_ascii_lowercase();
    for (prefix, name) in [
        ("claude", "Claude Code"),
        ("agy", "Antigravity CLI"),
        ("codex", "Codex CLI"),
    ] {
        if m == prefix || m.starts_with(&format!("{prefix}/")) {
            return Some(name);
        }
    }
    None
}

fn removed_subscription_error(model: &str, name: &str) -> String {
    format!(
        "Model '{model}' selects the {name} subscription backend. Subscription backends were removed \
         from the nib harness: advisors run as their own CLI sessions (agy, codex, claude), not as nib \
         agents. Use an API provider model (for example the DeepSeek driver) for this agent."
    )
}

fn parse_subscription_model(_model: &str) -> Option<(SubBackend, String)> {
    // Removed: see removed_subscription_model. Never return a subscription backend.
    None
}

/// Pricing bookkeeping for ids that USED to be subscription seats (claude/*, agy/*, codex/*):
/// historical ledgers and transcripts keep the `api_equivalent` cost basis and API-equivalent prices
/// even though the backends themselves are removed and the ids are refused at call time.
fn historically_subscription_model(model: &str) -> bool {
    removed_subscription_model(model).is_some()
}

fn normalize_agy_model(model: &str, effort: &str) -> String {
    let eff = match effort.trim().to_ascii_lowercase().as_str() {
        "low" | "medium" | "high" | "xhigh" => effort.trim().to_ascii_lowercase(),
        _ => "high".to_string(),
    };
    match model.trim() {
        m @ ("gemini-4-carbon" | "gemini-4-neon" | "claude-opus-5-5" | "claude-sonnet-5-5") => {
            format!("{m}-{eff}")
        }
        other => other.to_string(),
    }
}

fn parse_opencode_go_model(model: &str) -> Option<String> {
    let m = model.trim();
    if m.eq_ignore_ascii_case("opencode-go") {
        return Some(DEFAULT_OPENCODE_GO_MODEL.to_string());
    }
    if m.len() >= 12 && m[..12].eq_ignore_ascii_case("opencode-go/") {
        let rest = m[12..].trim();
        return Some(
            if rest.is_empty() {
                DEFAULT_OPENCODE_GO_MODEL
            } else {
                rest
            }
            .to_string(),
        );
    }
    None
}

/// The Sail model id for `model`: `sail/<id>` forces Sail for any id, and
/// `deepseek-ai/DeepSeek-V4.1-Flash-1214` goes to Sail by default.
fn sail_model_name(model: &str) -> Option<String> {
    let m = model.trim();
    if m.len() > 5 && m[..5].eq_ignore_ascii_case("sail/") {
        let rest = m[5..].trim();
        return Some(
            if rest.is_empty() {
                SAIL_DEFAULT_MODEL
            } else {
                rest
            }
            .to_string(),
        );
    }
    if m.eq_ignore_ascii_case(SAIL_DEFAULT_MODEL) {
        return Some(SAIL_DEFAULT_MODEL.to_string());
    }
    None
}

/// Chat-format messages (system first) to Responses input items. The order is
/// the transcript order, so every turn's input is a byte prefix of the next
/// one and Sail's prefix cache hits on all but the newest items.
fn sail_input_from_chat(msgs: &[Value], send_reasoning: bool) -> Vec<Value> {
    let text_msg = |role: &str, text: String| json!({"type": "message", "role": role, "content": [{"type": "input_text", "text": text}]});
    let mut input = Vec::with_capacity(msgs.len() + 4);
    for m in msgs {
        match m["role"].as_str().unwrap_or("") {
            "system" | "developer" => {
                let text = value_content_to_string(&m["content"]);
                if !text.is_empty() {
                    input.push(text_msg("system", text));
                }
            }
            "user" => {
                let parts = match &m["content"] {
                    Value::Array(arr) => {
                        let mut parts = Vec::with_capacity(arr.len());
                        for part in arr {
                            if part["type"].as_str() == Some("image_url") {
                                if let Some(url) = part["image_url"]["url"]
                                    .as_str()
                                    .or_else(|| part["image_url"].as_str())
                                    .filter(|u| !u.is_empty())
                                {
                                    parts.push(json!({"type": "input_image", "image_url": url}));
                                }
                            } else {
                                let t = part
                                    .as_str()
                                    .or_else(|| part["text"].as_str())
                                    .unwrap_or("");
                                if !t.is_empty() {
                                    parts.push(json!({"type": "input_text", "text": t}));
                                }
                            }
                        }
                        if parts.is_empty() {
                            parts.push(json!({"type": "input_text", "text": ""}));
                        }
                        parts
                    }
                    v => vec![json!({"type": "input_text", "text": value_content_to_string(v)})],
                };
                input.push(json!({"type": "message", "role": "user", "content": parts}));
            }
            "assistant" => {
                if send_reasoning {
                    if let Some(r) = m["reasoning_content"].as_str().filter(|s| !s.is_empty()) {
                        input.push(json!({
                            "type": "reasoning",
                            "summary": [],
                            "content": [{"type": "reasoning_text", "text": r}]
                        }));
                    }
                }
                let text = value_content_to_string(&m["content"]);
                if !text.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": text}]
                    }));
                }
                for tc in m["tool_calls"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                    let f = if tc["function"].is_object() {
                        &tc["function"]
                    } else {
                        tc
                    };
                    let name = f["name"].as_str().unwrap_or("");
                    let cid = tc["id"].as_str().unwrap_or("");
                    if name.is_empty() || cid.is_empty() {
                        continue;
                    }
                    let args = match &f["arguments"] {
                        // Sail rejects a call whose arguments are not JSON; old transcripts
                        // can hold truncated or plain-text ones, so wrap those as a string.
                        Value::String(s) if serde_json::from_str::<Value>(s).is_ok() => s.clone(),
                        Value::String(s) if s.trim().is_empty() => "{}".into(),
                        Value::String(s) => json!({"raw_arguments": s}).to_string(),
                        Value::Null => "{}".into(),
                        v => v.to_string(),
                    };
                    input.push(json!({"type": "function_call", "call_id": cid, "name": name, "arguments": args}));
                }
            }
            "tool" => {
                if let Some(cid) = m["tool_call_id"].as_str().filter(|s| !s.is_empty()) {
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": cid,
                        "output": value_content_to_string(&m["content"])
                    }));
                }
            }
            _ => {}
        }
    }
    input
}

/// `(input, cached_input, output)` $/1M for `model` on `tier` from a /v1/models listing.
fn sail_prices_from_models(models: &Value, model: &str, tier: &str) -> Option<(f64, f64, f64)> {
    let entry = models["data"].as_array()?.iter().find(|m| {
        m["id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(model))
    })?;
    let p = &entry["pricing_usd_per_million_tokens"][tier];
    let input = p["input"].as_f64()?;
    let output = p["output"].as_f64()?;
    let cached = p["cached_input"].as_f64().unwrap_or(input);
    Some((input, cached, output))
}

/// Sail's /v1/models listing for `base`, fetched at most once an hour per process.
fn sail_models_cached(base: &str, key: &str) -> Option<Value> {
    let mut guard = SAIL_MODELS_CACHE.lock().ok()?;
    if let Some((at, v)) = guard.get(base) {
        if at.elapsed() < SAIL_PRICE_TTL {
            return Some(v.clone());
        }
    }
    let agent = http_agent().timeout(Duration::from_secs(20)).build();
    let mut req = agent.get(&format!("{}/models", base.trim_end_matches('/')));
    if !key.is_empty() {
        req = req.set("Authorization", &format!("Bearer {key}"));
    }
    let v: Value = req.call().ok()?.into_json().ok()?;
    if !v["data"].is_array() {
        return None;
    }
    guard.insert(base.to_string(), (Instant::now(), v.clone()));
    Some(v)
}

/// Keep only the newest `max` images; older ones become a short text note (Sail allows 6 per request).
fn sail_limit_images(input: &mut [Value], max: usize) {
    let mut seen = 0usize;
    for item in input.iter_mut().rev() {
        for part in item["content"]
            .as_array_mut()
            .map(Vec::as_mut_slice)
            .unwrap_or(&mut [])
            .iter_mut()
            .rev()
        {
            if part["type"].as_str() == Some("input_image") {
                seen += 1;
                if seen > max {
                    *part = json!({"type": "input_text", "text": "[earlier image omitted: request image limit]"});
                }
            }
        }
    }
}

/// Exact turn cost: uncached input, cache reads and output at their own rates.
fn sail_turn_cost(prices: (f64, f64, f64), pi: u64, pc: u64, po: u64) -> f64 {
    let cached = pc.min(pi);
    let uncached = pi - cached;
    (uncached as f64) * prices.0 / 1e6
        + (cached as f64) * prices.1 / 1e6
        + (po as f64) * prices.2 / 1e6
}

/// Status codes worth another try: capacity, rate limits, in-progress replays and server errors.
fn sail_retryable_status(code: u16) -> bool {
    matches!(code, 408 | 409 | 425 | 429) || code >= 500
}

/// A terminal Sail response object (completed or incomplete) to the chat
/// completion shape the loop reads, with exact cost in `usage.cost_usd` and
/// Sail details in `usage.sail`.
fn sail_response_to_chat(
    resp: &Value,
    prices: (f64, f64, f64),
    latency_ms: u64,
) -> Result<Value, String> {
    let mut acc = ResponsesStreamAcc::default();
    let ev = json!({"type": "response.completed", "response": resp});
    acc.feed(&ev, &mut |_| {}, &mut |_| {});
    let mut v = acc.finish()?.value;
    let mut reasoning = String::new();
    for item in resp["output"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        if item["type"].as_str() != Some("reasoning") {
            continue;
        }
        for key in ["content", "summary"] {
            for p in item[key].as_array().map(Vec::as_slice).unwrap_or(&[]) {
                if let Some(t) = p["text"].as_str().filter(|s| !s.is_empty()) {
                    reasoning.push_str(t);
                }
            }
            if !reasoning.is_empty() {
                break;
            }
        }
    }
    if !reasoning.is_empty() {
        v["choices"][0]["message"]["reasoning_content"] = json!(reasoning);
    }
    let u = &v["usage"];
    let pi = u["prompt_tokens"].as_u64().unwrap_or(0);
    let pc = u["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .unwrap_or(0);
    let po = u["completion_tokens"].as_u64().unwrap_or(0);
    let cost = sail_turn_cost(prices, pi, pc, po);
    v["usage"]["cost_usd"] = json!(cost);
    v["usage"]["sail"] = json!({
        "response_id": resp["id"],
        "status": resp["status"],
        "service_tier": resp["service_tier"],
        "latency_ms": latency_ms,
        "reasoning_tokens": resp["usage"]["output_tokens_details"]["reasoning_tokens"],
        "incomplete_reason": resp["incomplete_details"]["reason"],
    });
    Ok(v)
}

const DEFAULT_OPENCODE_OAUTH_TOKEN_URL: &str = "https://opencode.ai/console/auth/device/token";

#[derive(Clone, Debug, PartialEq, Eq)]
struct OpenCodeGoAuth {
    token: String,
    refresh_token: Option<String>,
    expires_ms: Option<i64>,
    org_id: Option<String>,
    source: String,
}

fn parse_opencode_cred_json(
    raw: &str,
    now_ms_val: i64,
    source: &str,
) -> Result<OpenCodeGoAuth, String> {
    let v: Value = serde_json::from_str(raw.trim())
        .map_err(|e| format!("invalid OpenCode credential JSON ({source}): {e}"))?;
    let ctype = v["type"].as_str().unwrap_or("");
    let refresh_token = v["refresh"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let expires_ms = v["expires"].as_i64().filter(|&e| e > 0);
    let token = if ctype == "oauth" {
        if let Some(exp) = expires_ms {
            if exp < now_ms_val && refresh_token.is_none() {
                return Err(format!(
                    "OpenCode OAuth token in {source} is expired; run `opencode auth login opencode --method device` or set OPENCODE_API_KEY"
                ));
            }
        }
        v["access"].as_str().or_else(|| v["key"].as_str())
    } else {
        v["key"]
            .as_str()
            .or_else(|| v["access"].as_str())
            .or_else(|| v["apiKey"].as_str())
    }
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .ok_or_else(|| format!("OpenCode credential in {source} has no access token or key"))?
    .to_string();
    let org_id = v["metadata"]["orgID"]
        .as_str()
        .or_else(|| v["metadata"]["org_id"].as_str())
        .or_else(|| v["orgID"].as_str())
        .or_else(|| v["org_id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok(OpenCodeGoAuth {
        token,
        refresh_token,
        expires_ms,
        org_id,
        source: source.to_string(),
    })
}

fn refresh_opencode_go_token(auth: &OpenCodeGoAuth) -> Option<OpenCodeGoAuth> {
    let rt = auth.refresh_token.as_deref()?;
    let url = env::var("NIB_OPENCODE_OAUTH_TOKEN_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_OPENCODE_OAUTH_TOKEN_URL.to_string());
    let agent = http_agent().timeout(Duration::from_secs(20)).build();
    for client_id in ["opencode", "openclaw"] {
        let resp = agent
            .post(&url)
            .set("Accept", "application/json")
            .send_json(json!({
                "client_id": client_id,
                "grant_type": "refresh_token",
                "refresh_token": rt,
            }));
        let Ok(r) = resp else { continue };
        let Ok(v) = r.into_json::<Value>() else {
            continue;
        };
        let Some(access) = v["access_token"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let next_rt = v["refresh_token"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| auth.refresh_token.clone());
        let exp_s = v["expires_in"].as_i64().filter(|&n| n > 0).unwrap_or(3600);
        return Some(OpenCodeGoAuth {
            token: access.to_string(),
            refresh_token: next_rt,
            expires_ms: Some(now_ms() as i64 + exp_s * 1000 - 60_000),
            org_id: auth.org_id.clone(),
            source: format!("{} (refreshed)", auth.source),
        });
    }
    None
}

fn query_opencode_db_credential(db_path: &Path) -> Result<Option<String>, String> {
    if !db_path.is_file() {
        return Ok(None);
    }
    let sql = "SELECT value FROM credential WHERE integration_id IN ('opencode', 'opencode-go') ORDER BY COALESCE(active, 0) DESC, time_updated DESC LIMIT 1;";
    if let Ok(out) = Command::new("sqlite3")
        .arg("-readonly")
        .arg(db_path)
        .arg(sql)
        .stdin(Stdio::null())
        .output()
    {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(if s.is_empty() { None } else { Some(s) });
        }
    }
    // Fallback to python3 stdlib sqlite3 when sqlite3 CLI is unavailable.
    let py = r#"import sqlite3, sys; con = sqlite3.connect(f'file:{sys.argv[1]}?mode=ro', uri=True); row = con.execute("SELECT value FROM credential WHERE integration_id IN ('opencode', 'opencode-go') ORDER BY COALESCE(active, 0) DESC, time_updated DESC LIMIT 1").fetchone(); print(row[0] if row and row[0] else '', end='')"#;
    match Command::new("python3")
        .arg("-c")
        .arg(py)
        .arg(db_path)
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Ok(if s.is_empty() { None } else { Some(s) })
        }
        Ok(out) => Err(format!(
            "failed to read OpenCode DB {}: {}",
            db_path.display(),
            truncate(String::from_utf8_lossy(&out.stderr).trim(), 200)
        )),
        Err(e) => Err(format!(
            "failed to read OpenCode DB {} (need sqlite3 or python3): {e}",
            db_path.display()
        )),
    }
}

fn opencode_data_dir_with(get_env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(xdg) = get_env("XDG_DATA_HOME").filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(xdg).join("opencode"));
    }
    get_env("HOME")
        .filter(|s| !s.trim().is_empty())
        .map(|h| PathBuf::from(h).join(".local/share/opencode"))
}

fn resolve_opencode_go_auth_with(
    get_env: &dyn Fn(&str) -> Option<String>,
    now_ms_val: i64,
) -> Result<OpenCodeGoAuth, String> {
    let env_org = get_env("OPENCODE_ORG_ID")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(key) = get_env("OPENCODE_API_KEY")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Ok(OpenCodeGoAuth {
            token: key,
            refresh_token: None,
            expires_ms: None,
            org_id: env_org,
            source: "OPENCODE_API_KEY".into(),
        });
    }
    let data_dir = opencode_data_dir_with(get_env);
    let db_path = get_env("NIB_OPENCODE_DB")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| data_dir.as_ref().map(|d| d.join("opencode.db")));
    let mut last_err: Option<String> = None;
    if let Some(db) = db_path {
        match query_opencode_db_credential(&db) {
            Ok(Some(raw)) => {
                let mut auth =
                    parse_opencode_cred_json(&raw, now_ms_val, &db.display().to_string())?;
                if env_org.is_some() {
                    auth.org_id = env_org;
                }
                return Ok(auth);
            }
            Ok(None) => {}
            Err(e) => last_err = Some(e),
        }
    }
    let auth_json_path = get_env("NIB_OPENCODE_AUTH_JSON")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| data_dir.as_ref().map(|d| d.join("auth.json")));
    if let Some(aj) = auth_json_path {
        if let Ok(raw_file) = fs::read_to_string(&aj) {
            if let Ok(root) = serde_json::from_str::<Value>(&raw_file) {
                for key_name in ["opencode-go", "opencode"] {
                    if let Some(entry) = root.get(key_name) {
                        if !entry.is_null() {
                            let mut auth = parse_opencode_cred_json(
                                &entry.to_string(),
                                now_ms_val,
                                &format!("{}[{key_name}]", aj.display()),
                            )?;
                            if env_org.is_some() {
                                auth.org_id = env_org;
                            }
                            return Ok(auth);
                        }
                    }
                }
            }
        }
    }
    if let Some(err) = last_err {
        return Err(err);
    }
    Err("OpenCode Go auth not found: run `opencode auth login opencode --method device` or set OPENCODE_API_KEY".into())
}

#[derive(Clone, Debug, PartialEq)]
struct OpenCodeRouterConfig {
    url: String,
    token: Option<String>,
    source: String,
    from_env_url: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct OpenCodeRespMeta {
    account: Option<String>,
    pct_5h: Option<f64>,
    pct_wk: Option<f64>,
    burn_multiplier: Option<f64>,
    allowance_usd: Option<f64>,
}

fn parse_env_file_vars(raw: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let body = t.strip_prefix("export ").map(str::trim).unwrap_or(t);
        let Some((k_raw, v_raw)) = body.split_once('=') else {
            continue;
        };
        let k = k_raw.trim();
        if k.is_empty() {
            continue;
        }
        let mut v = v_raw.trim();
        if v.len() >= 2
            && ((v.starts_with('"') && v.ends_with('"'))
                || (v.starts_with('\'') && v.ends_with('\'')))
        {
            v = &v[1..v.len() - 1];
        }
        out.insert(k.to_string(), v.to_string());
    }
    out
}

fn opencode_router_env_path_with(get_env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(p) = get_env("NIB_OPENCODE_ROUTER_ENV").filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(p.trim()));
    }
    if let Some(xdg) = get_env("XDG_CONFIG_HOME").filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(xdg.trim()).join("agent-env/opencode_router.env"));
    }
    get_env("HOME")
        .filter(|s| !s.trim().is_empty())
        .map(|h| PathBuf::from(h.trim()).join(".config/agent-env/opencode_router.env"))
}

fn resolve_opencode_router_with(
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Option<OpenCodeRouterConfig> {
    if let Some(flag) = get_env("NIB_OPENCODE_ROUTER") {
        if matches!(
            flag.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off"
        ) {
            return None;
        }
    }
    let env_url = get_env("OPENCODE_ROUTER_URL")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_tok = get_env("OPENCODE_ROUTER_TOKEN")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut file_url = None;
    let mut file_tok = None;
    let mut file_source = None;
    if env_url.is_none() || env_tok.is_none() {
        if let Some(path) = opencode_router_env_path_with(get_env) {
            if let Ok(raw) = fs::read_to_string(&path) {
                let vars = parse_env_file_vars(&raw);
                file_url = vars
                    .get("OPENCODE_ROUTER_URL")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                file_tok = vars
                    .get("OPENCODE_ROUTER_TOKEN")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                file_source = Some(path.display().to_string());
            }
        }
    }
    let from_env_url = env_url.is_some();
    let url = env_url.or(file_url)?;
    let token = env_tok.or(file_tok);
    let source = if from_env_url {
        "OPENCODE_ROUTER_URL".to_string()
    } else {
        file_source.unwrap_or_else(|| "opencode_router.env".to_string())
    };
    Some(OpenCodeRouterConfig {
        url,
        token,
        source,
        from_env_url,
    })
}

fn resolve_opencode_go_target_with(
    get_env: &dyn Fn(&str) -> Option<String>,
    now_ms_val: i64,
) -> Result<(String, OpenCodeGoAuth, bool), String> {
    let explicit_go_base = get_env("NIB_OPENCODE_GO_API_BASE")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            get_env("OPENCODE_GO_BASE_URL")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    if let Some(base) = explicit_go_base {
        let auth = resolve_opencode_go_auth_with(get_env, now_ms_val)?;
        return Ok((base, auth, false));
    }
    let has_direct_api_key = get_env("OPENCODE_API_KEY")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if let Some(rc) = resolve_opencode_router_with(get_env) {
        if rc.from_env_url || !has_direct_api_key {
            let token = rc.token.ok_or_else(|| {
                format!(
                    "OPENCODE_ROUTER_TOKEN is not set for OpenCode router ({})",
                    rc.source
                )
            })?;
            let env_org = get_env("OPENCODE_ORG_ID")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let auth = OpenCodeGoAuth {
                token,
                refresh_token: None,
                expires_ms: None,
                org_id: env_org,
                source: format!("router:{}", rc.source),
            };
            return Ok((rc.url, auth, true));
        }
    }
    let auth = resolve_opencode_go_auth_with(get_env, now_ms_val)?;
    Ok((DEFAULT_OPENCODE_GO_API_BASE.to_string(), auth, false))
}

fn resolve_opencode_go_target() -> Result<(String, OpenCodeGoAuth, bool), String> {
    resolve_opencode_go_target_with(&|k| env::var(k).ok(), now_ms() as i64)
}

fn extract_opencode_resp_meta(r: &ureq::Response) -> Option<OpenCodeRespMeta> {
    let account = r
        .header("x-opencode-account")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let pct_5h = r
        .header("x-opencode-5h-pct")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let pct_wk = r
        .header("x-opencode-wk-pct")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let burn_multiplier = r
        .header("x-opencode-burn-multiplier")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);
    let allowance_usd = r
        .header("x-opencode-allowance-usd")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);
    if account.is_none()
        && pct_5h.is_none()
        && pct_wk.is_none()
        && burn_multiplier.is_none()
        && allowance_usd.is_none()
    {
        None
    } else {
        Some(OpenCodeRespMeta {
            account,
            pct_5h,
            pct_wk,
            burn_multiplier,
            allowance_usd,
        })
    }
}

fn opencode_go_session_id(root: &Path, name: &str) -> String {
    let seed = format!("nib-opencode-go:{}:{}", root.display(), name);
    format!("ses_{}", sha256_hex(seed.as_bytes()))
}

fn provider_hint_env(model: &str) -> Option<&'static str> {
    let m = model.trim();
    if m.is_empty() || parse_subscription_model(m).is_some() || parse_opencode_go_model(m).is_some()
    {
        return None;
    }
    if m.contains('/') {
        return Some("OPENROUTER_API_KEY");
    }
    let low = m.to_ascii_lowercase();
    if low.starts_with("claude-") {
        Some("ANTHROPIC_API_KEY")
    } else if low.starts_with("gpt-")
        || low.starts_with("o1")
        || low.starts_with("o3")
        || low.starts_with("o4")
    {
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

const MAX_EDIT_HISTORY: usize = 20;

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut buf = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    buf.extend_from_slice(data);
    buf.push(0x80);
    while buf.len() % 64 != 56 {
        buf.push(0);
    }
    buf.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in buf.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (word, slot) in chunk.as_chunks::<4>().0.iter().zip(w.iter_mut()) {
            *slot = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for (&k, &wi) in K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (hi, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *hi = hi.wrapping_add(delta);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(out, "{word:08x}");
    }
    out
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn die(msg: &str) -> ! {
    eprintln!("nib: {msg}");
    process::exit(1)
}

fn write_atomic(path: &Path, data: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = path.with_extension(format!("tmp{}", process::id()));
    if fs::write(&tmp, data).is_ok() {
        let _ = fs::rename(&tmp, path);
    }
}

/// An exclusive lock on a file, created if needed and released on drop.
struct Flock(fs::File);

impl Flock {
    fn acquire(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let f = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        let _ = f.lock_exclusive();
        Ok(Self(f))
    }
}

impl Drop for Flock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

const TRANSCRIPT: &str = "transcript.jsonl";
const LAST_GOOD_TRANSCRIPT: &str = "transcript.last_good.jsonl";
const GOAL_FILE: &str = "goal.md";

fn goal_summary(goal: &str) -> String {
    truncate(goal.trim(), 200).to_string()
}

fn normalize_goal_status(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "active" => Ok("active"),
        "done" | "complete" | "completed" => Ok("done"),
        "paused" | "hold" => Ok("paused"),
        _ => Err(format!(
            "invalid goal status '{raw}' (expected: active, done, paused)"
        )),
    }
}

fn read_goal_text(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join(GOAL_FILE))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum GoalMarker {
    Complete,
    Cancelled,
}

/// A goal file with this line is an ongoing north star: completion markers never close it.
const GOAL_ONGOING_LINE: &str = "<!-- nib:ongoing -->";

fn has_marker_line(text: &str, marker: &str) -> bool {
    text.lines().any(|l| l.trim() == marker)
}

/// The goal marker in an agent's final reply, if any. A marker counts only on a line of its
/// own (so quoting it mid-sentence does nothing). Cancel wins over complete.
fn goal_marker_update(text: &str) -> Option<GoalMarker> {
    if has_marker_line(text, "<!-- GOAL_CANCELLED -->") {
        Some(GoalMarker::Cancelled)
    } else if has_marker_line(text, "<!-- GOAL_COMPLETE -->") {
        Some(GoalMarker::Complete)
    } else {
        None
    }
}

fn read_goal_state(dir: &Path, name: &str) -> (Option<String>, Option<String>, Option<String>) {
    let Some(text) = read_goal_text(dir) else {
        return (None, None, None);
    };
    let meta = read_meta(dir);
    let status = meta["goal_status"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| Some("active".to_string()));
    let file = Some(format!(".nib/agents/{name}/{GOAL_FILE}"));
    (Some(text), status, file)
}

fn apply_goal_fields_to_json(
    obj: &mut Value,
    goal_text: Option<&str>,
    goal_status: Option<&str>,
    name: &str,
) {
    let Some(map) = obj.as_object_mut() else {
        return;
    };
    if let Some(g) = goal_text {
        map.insert("goal".into(), json!(goal_summary(g)));
        map.insert("goal_status".into(), json!(goal_status.unwrap_or("active")));
        map.insert(
            "goal_file".into(),
            json!(format!(".nib/agents/{name}/{GOAL_FILE}")),
        );
    } else {
        map.insert("goal".into(), Value::Null);
        map.insert("goal_status".into(), Value::Null);
        map.insert("goal_file".into(), Value::Null);
    }
}

fn acp_goal_value(dir: &Path, name: &str) -> Value {
    let (text, status, file) = read_goal_state(dir, name);
    match text {
        Some(t) => json!({"text": t, "status": status, "file": file}),
        None => Value::Null,
    }
}

fn update_goal_state_in(
    root: &Path,
    state_dir: &Path,
    name: &str,
    new_text: Option<Option<&str>>,
    new_status: Option<&str>,
    from: Option<&str>,
    notify: bool,
) -> Result<Value, String> {
    validate_agent_name(name)?;
    let norm_status = new_status.map(normalize_goal_status).transpose()?;
    let dir = agents_dir_in(state_dir).join(name);
    fs::create_dir_all(dir.join("inbox"))
        .and_then(|_| fs::create_dir_all(dir.join("out")))
        .map_err(|e| format!("cannot create agent dir: {e}"))?;

    let (prev_goal, prev_status, _) = read_goal_state(&dir, name);
    let next_goal: Option<String> = match new_text {
        Some(Some(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("empty goal text (use --clear to remove)".into());
            }
            Some(trimmed.to_string())
        }
        Some(None) => None,
        None => prev_goal.clone(),
    };
    if new_text.is_none() && norm_status.is_some() && next_goal.is_none() {
        return Err(format!("no goal set for {name}"));
    }
    let next_status: Option<String> = if next_goal.is_none() {
        None
    } else if let Some(ns) = norm_status {
        Some(ns.to_string())
    } else if prev_goal.as_deref() != next_goal.as_deref() && prev_status.as_deref() == Some("done")
    {
        Some("active".to_string())
    } else {
        prev_status.clone().or_else(|| Some("active".to_string()))
    };

    if let Some(ref g) = next_goal {
        write_atomic(&dir.join(GOAL_FILE), &format!("{g}\n"));
    } else if let Err(e) = fs::remove_file(dir.join(GOAL_FILE)) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(format!("cannot remove {GOAL_FILE}: {e}"));
        }
    }

    let now = now_ms() as u64;
    let mut meta = read_meta(&dir);
    if !meta.is_object() {
        meta = json!({
            "status": "stopped",
            "pid": process::id(),
            "parent": from,
            "started": now,
        });
    }
    let cur_wake = read_wake_state(&dir);
    apply_goal_fields_to_json(
        &mut meta,
        next_goal.as_deref(),
        next_status.as_deref(),
        name,
    );
    apply_wake_fields_to_json(&mut meta, cur_wake.as_ref());
    meta["updated_ms"] = json!(now);
    write_atomic(&dir.join("meta.json"), &meta.to_string());

    let reg = state_dir.join("agents.jsonl");
    let meter = if state_dir == root.join(".nib") {
        format!(".nib/agents/{name}/meta.json")
    } else {
        dir.join("meta.json").to_string_lossy().into_owned()
    };
    let mut reg_entry = registry_entry(&reg, name).unwrap_or_else(|| {
        json!({
            "name": name,
            "pid": Value::Null,
            "parent": from,
            "task": next_goal.as_deref().map(goal_summary).unwrap_or_default(),
            "status": "stopped",
            "reason": Value::Null,
            "started": now,
            "meter": meter,
        })
    });
    apply_goal_fields_to_json(
        &mut reg_entry,
        next_goal.as_deref(),
        next_status.as_deref(),
        name,
    );
    apply_wake_fields_to_json(&mut reg_entry, cur_wake.as_ref());
    registry_set(&reg, &reg_entry);

    if let Ok(mut ev) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("events.jsonl"))
    {
        let _ = writeln!(
            ev,
            "{}",
            json!({
                "t": now,
                "kind": "goal",
                "from": from,
                "goal": next_goal.as_deref().map(goal_summary),
                "goal_status": next_status,
                "cleared": next_goal.is_none(),
            })
        );
    }

    if notify && new_text.is_some() && next_goal != prev_goal && from != Some(name) {
        if let Some(ref g) = next_goal {
            let label = if prev_goal.is_some() {
                "Goal updated"
            } else {
                "Goal"
            };
            let msg = format!(
                "{label} (status: {}):\n\n{g}",
                next_status.as_deref().unwrap_or("active")
            );
            send_ping(&dir, from, &msg)?;
        }
    }

    let file = next_goal
        .as_ref()
        .map(|_| format!(".nib/agents/{name}/{GOAL_FILE}"));
    Ok(json!({
        "name": name,
        "goal": next_goal,
        "goalStatus": next_status,
        "goalFile": file,
        "nextWakeAt": cur_wake.as_ref().map(|w| w.wake_at.as_str()),
        "nextWakeAtMs": cur_wake.as_ref().map(|w| w.wake_at_ms),
        "nextWakeReason": cur_wake.as_ref().and_then(|w| w.reason.as_deref()),
    }))
}

const WAKE_FILE: &str = "wake.json";
const WAKE_LOCK: &str = "wake.lock";

#[derive(Debug, Clone, PartialEq, Eq)]
struct WakeState {
    wake_at: String,
    wake_at_ms: u64,
    reason: Option<String>,
    set_at_ms: u64,
    token: String,
    timer_pid: Option<u32>,
}

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Howard Hinnant's civil-from/to-days algorithms (exact proleptic Gregorian days since 1970-01-01).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = y + i64::from(m <= 2);
    (y, m, d)
}

fn format_iso_utc(ms: u64, include_seconds: bool) -> String {
    let total_secs = (ms / 1000) as i64;
    let days = total_secs.div_euclid(86_400);
    let rem = total_secs.rem_euclid(86_400) as u32;
    let (y, mo, d) = civil_from_days(days);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    if include_seconds {
        format!("{y:04}-{mo:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
    } else {
        format!("{y:04}-{mo:02}-{d:02}T{hh:02}:{mm:02}Z")
    }
}

fn format_wake_line(wake: &WakeState, now: u64) -> String {
    let include_seconds = wake.wake_at_ms.saturating_sub(now) < 120_000;
    let ts = format_iso_utc(wake.wake_at_ms, include_seconds);
    match wake
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(r) => format!("next wake: {ts} (reason: {r})"),
        None => format!("next wake: {ts}"),
    }
}

fn parse_u32_exact(s: &str, len: usize) -> Option<u32> {
    if s.len() != len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

/// Parse ISO-8601 / RFC3339 UTC or offset timestamp into epoch milliseconds.
/// Accepts `YYYY-MM-DDTHH:MMZ`, `YYYY-MM-DDTHH:MM:SSZ`, fractional seconds, and `±HH:MM` / `±HHMM` offsets.
fn parse_iso8601_utc_ms(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    if s.len() < 16 {
        return Err(format!("invalid ISO-8601 timestamp '{raw}'"));
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't' | b' ') {
        return Err(format!("invalid ISO-8601 timestamp '{raw}'"));
    }
    let year =
        parse_u32_exact(&s[0..4], 4).ok_or_else(|| format!("invalid year in '{raw}'"))? as i64;
    let month = parse_u32_exact(&s[5..7], 2).ok_or_else(|| format!("invalid month in '{raw}'"))?;
    let day = parse_u32_exact(&s[8..10], 2).ok_or_else(|| format!("invalid day in '{raw}'"))?;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return Err(format!("date out of range in '{raw}'"));
    }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return Err(format!("invalid day in '{raw}'"));
    }
    let time_tz = &s[11..];
    if time_tz.len() < 6 || time_tz.as_bytes()[2] != b':' {
        return Err(format!("invalid time in '{raw}'"));
    }
    let hour =
        parse_u32_exact(&time_tz[0..2], 2).ok_or_else(|| format!("invalid hour in '{raw}'"))?;
    let minute =
        parse_u32_exact(&time_tz[3..5], 2).ok_or_else(|| format!("invalid minute in '{raw}'"))?;
    if hour > 23 || minute > 59 {
        return Err(format!("time out of range in '{raw}'"));
    }
    let mut pos = 5usize;
    let mut second = 0u32;
    let mut frac_ms = 0u64;
    if time_tz.as_bytes().get(pos) == Some(&b':') {
        if time_tz.len() < pos + 3 {
            return Err(format!("invalid seconds in '{raw}'"));
        }
        second = parse_u32_exact(&time_tz[pos + 1..pos + 3], 2)
            .ok_or_else(|| format!("invalid seconds in '{raw}'"))?;
        if second > 59 {
            return Err(format!("seconds out of range in '{raw}'"));
        }
        pos += 3;
        if time_tz.as_bytes().get(pos) == Some(&b'.') {
            pos += 1;
            let fstart = pos;
            while pos < time_tz.len() && time_tz.as_bytes()[pos].is_ascii_digit() {
                pos += 1;
            }
            let frac = &time_tz[fstart..pos];
            if frac.is_empty() {
                return Err(format!("invalid fractional seconds in '{raw}'"));
            }
            let mut val = 0u64;
            let mut scale = 100u64;
            for b in frac.bytes().take(3) {
                val += u64::from(b - b'0') * scale;
                scale /= 10;
            }
            frac_ms = val;
        }
    }
    let tz = &time_tz[pos..];
    let offset_secs: i64 = if tz == "Z" || tz == "z" {
        0
    } else if tz.starts_with('+') || tz.starts_with('-') {
        let sign: i64 = if tz.starts_with('+') { 1 } else { -1 };
        let rest = &tz[1..];
        let (oh, om) = if rest.len() == 5 && rest.as_bytes()[2] == b':' {
            (
                parse_u32_exact(&rest[0..2], 2)
                    .ok_or_else(|| format!("invalid timezone offset in '{raw}'"))?,
                parse_u32_exact(&rest[3..5], 2)
                    .ok_or_else(|| format!("invalid timezone offset in '{raw}'"))?,
            )
        } else if rest.len() == 4 {
            (
                parse_u32_exact(&rest[0..2], 2)
                    .ok_or_else(|| format!("invalid timezone offset in '{raw}'"))?,
                parse_u32_exact(&rest[2..4], 2)
                    .ok_or_else(|| format!("invalid timezone offset in '{raw}'"))?,
            )
        } else {
            return Err(format!("invalid timezone offset in '{raw}'"));
        };
        if oh > 23 || om > 59 {
            return Err(format!("timezone offset out of range in '{raw}'"));
        }
        sign * (i64::from(oh) * 3600 + i64::from(om) * 60)
    } else {
        return Err(format!("missing UTC 'Z' or timezone offset in '{raw}'"));
    };
    let days = days_from_civil(year, month, day);
    let utc_secs = days
        .checked_mul(86_400)
        .and_then(|v| {
            v.checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))
        })
        .and_then(|v| v.checked_sub(offset_secs))
        .ok_or_else(|| format!("timestamp overflow in '{raw}'"))?;
    if utc_secs < 0 {
        return Err(format!("timestamp before Unix epoch in '{raw}'"));
    }
    (utc_secs as u64)
        .checked_mul(1000)
        .and_then(|v| v.checked_add(frac_ms))
        .ok_or_else(|| format!("timestamp overflow in '{raw}'"))
}

/// Parse a relative duration such as `30s`, `15m`, `1h30m`, `1h30m15s`, `2d`, `500ms`.
fn parse_duration_ms(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty duration".into());
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut total_ms = 0u64;
    let mut parts = 0usize;
    while i < bytes.len() {
        let num_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == num_start {
            return Err(format!(
                "invalid duration '{raw}' (expected e.g. 30s, 15m, 1h30m)"
            ));
        }
        let n: u64 = s[num_start..i]
            .parse()
            .map_err(|_| format!("duration out of range in '{raw}'"))?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if i == unit_start {
            return Err(format!(
                "missing unit in duration '{raw}' (use ms, s, m, h, or d)"
            ));
        }
        let unit = s[unit_start..i].to_ascii_lowercase();
        let mult: u64 = match unit.as_str() {
            "ms" => 1,
            "s" | "sec" | "secs" => 1_000,
            "m" | "min" | "mins" => 60_000,
            "h" | "hr" | "hrs" => 3_600_000,
            "d" | "day" | "days" => 86_400_000,
            _ => return Err(format!("unknown duration unit '{unit}' in '{raw}'")),
        };
        let part_ms = n
            .checked_mul(mult)
            .ok_or_else(|| format!("duration overflow in '{raw}'"))?;
        total_ms = total_ms
            .checked_add(part_ms)
            .ok_or_else(|| format!("duration overflow in '{raw}'"))?;
        parts += 1;
    }
    if parts == 0 || total_ms == 0 {
        return Err("duration must be greater than 0".into());
    }
    const MAX_WAKE_DELAY_MS: u64 = 365 * 86_400_000;
    if total_ms > MAX_WAKE_DELAY_MS {
        return Err("duration exceeds maximum of 365d".into());
    }
    Ok(total_ms)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WakeDecision {
    At {
        wake_at_ms: u64,
        reason: Option<String>,
        was_relative: bool,
    },
    None {
        reason: Option<String>,
    },
}

fn unwrap_footer_formatting(raw: &str) -> &str {
    let mut s = raw.trim();
    for prefix in ["- ", "* ", "• "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim();
            break;
        }
    }
    loop {
        let prev = s;
        if s.len() >= 2 && s.starts_with('`') && s.ends_with('`') {
            s = s[1..s.len() - 1].trim();
        } else if s.len() >= 4
            && ((s.starts_with("**") && s.ends_with("**"))
                || (s.starts_with("__") && s.ends_with("__")))
        {
            s = s[2..s.len() - 2].trim();
        }
        if s == prev {
            break;
        }
    }
    s
}

fn split_footer_reason(after_colon: &str) -> Option<(&str, Option<String>)> {
    let s = after_colon.trim();
    if s.is_empty() {
        return None;
    }
    if s.ends_with(')') {
        if let Some(open_idx) = s.find('(') {
            let spec = s[..open_idx].trim();
            let inner = s[open_idx + 1..s.len() - 1].trim();
            if spec.is_empty() || inner.is_empty() {
                return None;
            }
            let reason = if let Some(colon) = inner.find(':') {
                let key = inner[..colon].trim();
                if key.eq_ignore_ascii_case("reason") {
                    inner[colon + 1..].trim()
                } else {
                    inner
                }
            } else {
                inner
            };
            if reason.is_empty() {
                return None;
            }
            return Some((spec, Some(reason.to_string())));
        }
    }
    if s.contains('(') || s.contains(')') {
        return None;
    }
    Some((s, None))
}

/// Parse an explicit stop-time wake decision on the final non-empty line of an assistant message:
/// - `next wake: <ISO-8601> (reason: <text>)`
/// - `next wake: in <dur> (reason: <text>)` or `next wake: +<dur> (reason: <text>)`
/// - `next wake: none (reason: <text>)` (also accepts `off`, `never`, `no`, `stop`)
fn parse_wake_decision_at(content: &str, now: u64) -> Option<WakeDecision> {
    let last = content
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let unwrapped = unwrap_footer_formatting(last);
    let mut parts = unwrapped.splitn(2, ':');
    let head = parts.next()?.trim();
    let after_colon = parts.next()?.trim();
    let head_words: Vec<&str> = head.split_whitespace().collect();
    if head_words.len() != 2
        || !head_words[0].eq_ignore_ascii_case("next")
        || !head_words[1].eq_ignore_ascii_case("wake")
    {
        return None;
    }
    let (spec_raw, reason) = split_footer_reason(after_colon)?;
    let spec = spec_raw.trim();
    if spec.is_empty() || looks_like_cron_expr(spec) {
        return None;
    }
    let lower = spec.to_ascii_lowercase();
    if matches!(lower.as_str(), "none" | "off" | "never" | "no" | "stop") {
        return Some(WakeDecision::None { reason });
    }
    if let Ok(wake_at_ms) = parse_iso8601_utc_ms(spec) {
        return Some(WakeDecision::At {
            wake_at_ms,
            reason,
            was_relative: false,
        });
    }
    let rel_raw = if let Some(rest) = lower.strip_prefix("in ") {
        rest.trim()
    } else if let Some(rest) = lower.strip_prefix('+') {
        rest.trim()
    } else {
        lower.as_str()
    };
    let compact_rel: String = rel_raw.chars().filter(|c| !c.is_whitespace()).collect();
    if let Ok(dur_ms) = parse_duration_ms(&compact_rel) {
        if dur_ms >= 1_000 {
            return Some(WakeDecision::At {
                wake_at_ms: now.saturating_add(dur_ms),
                reason,
                was_relative: true,
            });
        }
    }
    None
}

/// Strip the final non-empty line if it parses as a wake decision footer; return remaining body.
fn strip_trailing_wake_footer(content: &str, now: u64) -> String {
    if parse_wake_decision_at(content, now).is_none() {
        return content.to_string();
    }
    let mut lines: Vec<&str> = content.lines().collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    if !lines.is_empty() {
        lines.pop();
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn replace_trailing_wake_footer(content: &str, new_footer: &str, now: u64) -> String {
    let body = strip_trailing_wake_footer(content, now);
    if body.trim().is_empty() {
        new_footer.to_string()
    } else {
        format!("{}\n\n{}", body.trim_end(), new_footer)
    }
}

fn format_wake_none_line(reason: Option<&str>) -> String {
    match reason.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => format!("next wake: none (reason: {r})"),
        None => "next wake: none".to_string(),
    }
}

/// Parse an implicit wake footer on the final non-empty line of an assistant message:
/// `^next wake:\s*<ISO-8601|in <dur>>(?:\s*\(reason:\s*(.+?)\))?$` (case-insensitive).
#[cfg(test)]
fn parse_wake_footer(content: &str) -> Option<(u64, Option<String>)> {
    match parse_wake_decision_at(content, now_ms() as u64)? {
        WakeDecision::At {
            wake_at_ms, reason, ..
        } => Some((wake_at_ms, reason)),
        WakeDecision::None { .. } => None,
    }
}

const NO_CRON_MSG: &str = "nib intentionally disables repeatable crons; use a one-shot self-wake (`nib wake --at <ISO-8601>` or `--in <dur>`) or let another agent/user ping the agent (`nib -n <name> \"msg\"`)";

fn is_repeatable_cron_flag(arg: &str) -> bool {
    let key = arg.split('=').next().unwrap_or(arg);
    matches!(key, "--cron" | "--every" | "--repeat" | "--interval")
}

fn looks_like_cron_expr(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "@yearly"
            | "@annually"
            | "@monthly"
            | "@weekly"
            | "@daily"
            | "@midnight"
            | "@hourly"
            | "@reboot"
    ) {
        return true;
    }
    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    if fields.len() != 5 {
        return false;
    }
    fields.iter().all(|f| {
        !f.is_empty()
            && f.bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'*' | b'/' | b'-' | b','))
            && f.bytes().any(|b| b.is_ascii_digit() || b == b'*')
    })
}

#[cfg(test)]
const ISOLATED_TEST_ENV_KEYS: &[&str] = &[
    "NIB_STATE_DIR",
    "NIB_ROOT",
    "AGENTS_ROOT",
    "NIB_AGENT",
    "NIB_PARENT",
    "NIB_API_BASE",
    "NIB_API_FORMAT",
    "NIB_API_KEY",
    "NIB_MODEL",
    "NIB_MODEL_CMD",
    "NIB_REASONING_EFFORT",
    "NIB_TAIL_EFFORT",
    "NIB_TAIL_EFFORT_TURN",
    "NIB_REQUIRE_WAKE_DECISION",
    "NIB_WAKE_FIRE",
    "NIB_EXTERNAL_WAKE_SCHEDULER",
    "NIB_QUIET",
    "NIB_WORKSPACE_CWD",
    "NIB_ADVISOR_BRIDGE",
    "NIB_ADVISOR_MODEL",
    "NIB_ADVISOR_SEAT",
    "NIB_ADVISOR_BUDGET_USD",
    "NIB_ADVISOR_LEARN",
    "NIB_ORG",
];

fn runtime_env_var(key: &str) -> Option<String> {
    #[cfg(test)]
    if ISOLATED_TEST_ENV_KEYS.contains(&key) {
        return None;
    }
    env::var(key).ok()
}

fn external_wake_scheduler_enabled() -> bool {
    runtime_env_var("NIB_EXTERNAL_WAKE_SCHEDULER")
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

fn kill_pid(pid: u32) {
    if pid <= 1 || pid == process::id() {
        return;
    }
    #[cfg(unix)]
    {
        if let Some(p) = rustix::process::Pid::from_raw(pid as i32) {
            let _ = rustix::process::kill_process(p, rustix::process::Signal::Term);
        }
    }
    #[cfg(windows)]
    {
        let pid_s = pid.to_string();
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", pid_s.as_str()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

fn read_wake_state(dir: &Path) -> Option<WakeState> {
    let raw = fs::read_to_string(dir.join(WAKE_FILE)).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let wake_at = v["wake_at"].as_str()?.trim().to_string();
    let wake_at_ms = v["wake_at_ms"].as_u64()?;
    if wake_at.is_empty() || wake_at_ms == 0 {
        return None;
    }
    let reason = v["reason"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let set_at_ms = v["set_at_ms"].as_u64().unwrap_or(0);
    let token = v["token"].as_str().unwrap_or("").to_string();
    let timer_pid = v["timer_pid"].as_u64().and_then(|p| u32::try_from(p).ok());
    Some(WakeState {
        wake_at,
        wake_at_ms,
        reason,
        set_at_ms,
        token,
        timer_pid,
    })
}

fn wake_to_json_file(w: &WakeState) -> Value {
    json!({
        "wake_at": w.wake_at,
        "wake_at_ms": w.wake_at_ms,
        "reason": w.reason,
        "set_at_ms": w.set_at_ms,
        "token": w.token,
        "timer_pid": w.timer_pid,
    })
}

fn apply_wake_fields_to_json(obj: &mut Value, wake: Option<&WakeState>) {
    let Some(map) = obj.as_object_mut() else {
        return;
    };
    if let Some(w) = wake {
        map.insert("next_wake_at".into(), json!(w.wake_at));
        map.insert("next_wake_at_ms".into(), json!(w.wake_at_ms));
        map.insert(
            "next_wake_reason".into(),
            w.reason.as_deref().map(|r| json!(r)).unwrap_or(Value::Null),
        );
    } else {
        map.insert("next_wake_at".into(), Value::Null);
        map.insert("next_wake_at_ms".into(), Value::Null);
        map.insert("next_wake_reason".into(), Value::Null);
    }
}

fn wake_rpc_payload(name: &str, wake: Option<&WakeState>) -> Value {
    json!({
        "name": name,
        "nextWakeAt": wake.map(|w| w.wake_at.as_str()),
        "nextWakeAtMs": wake.map(|w| w.wake_at_ms),
        "nextWakeReason": wake.and_then(|w| w.reason.as_deref()),
    })
}

fn resolve_wake_timer_exe() -> Option<PathBuf> {
    if let Some(p) = env::var_os("NIB_WAKE_BIN").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        env::current_exe()
            .ok()
            .or_else(|| Some(PathBuf::from("nib")))
    }
}

fn spawn_wake_timer(
    root: &Path,
    state_dir: &Path,
    name: &str,
    wake_at_ms: u64,
    token: &str,
) -> Result<Option<u32>, String> {
    let Some(exe) = resolve_wake_timer_exe() else {
        return Ok(None);
    };
    let mut cmd = Command::new(&exe);
    cmd.arg("__wake-wait")
        .arg("--dir")
        .arg(state_dir)
        .arg("--root")
        .arg(root)
        .arg("-n")
        .arg(name)
        .arg("--at-ms")
        .arg(wake_at_ms.to_string())
        .arg("--token")
        .arg(token)
        .current_dir(root)
        .env("NIB_ROOT", root)
        .env_remove("NIB_AGENT")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if state_dir != root.join(".nib") {
        cmd.env("NIB_STATE_DIR", state_dir);
    } else {
        cmd.env_remove("NIB_STATE_DIR");
    }
    #[cfg(unix)]
    let child = cmd
        .group()
        .spawn()
        .map_err(|e| format!("cannot spawn wake timer: {e}"))?;
    #[cfg(windows)]
    let child = cmd
        .group()
        .creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS)
        .spawn()
        .map_err(|e| format!("cannot spawn wake timer: {e}"))?;
    Ok(Some(child.id()))
}

fn sync_wake_to_meta_and_registry(
    root: &Path,
    state_dir: &Path,
    dir: &Path,
    name: &str,
    wake: Option<&WakeState>,
    now: u64,
) {
    let (goal, goal_status, _) = read_goal_state(dir, name);
    let mut meta = read_meta(dir);
    if !meta.is_object() {
        meta = json!({
            "status": "stopped",
            "pid": process::id(),
            "parent": Value::Null,
            "started": now,
        });
    }
    apply_goal_fields_to_json(&mut meta, goal.as_deref(), goal_status.as_deref(), name);
    apply_wake_fields_to_json(&mut meta, wake);
    meta["updated_ms"] = json!(now);
    write_atomic(&dir.join("meta.json"), &meta.to_string());

    let reg = state_dir.join("agents.jsonl");
    let meter = if state_dir == root.join(".nib") {
        format!(".nib/agents/{name}/meta.json")
    } else {
        dir.join("meta.json").to_string_lossy().into_owned()
    };
    let mut reg_entry = registry_entry(&reg, name).unwrap_or_else(|| {
        json!({
            "name": name,
            "pid": Value::Null,
            "parent": Value::Null,
            "task": goal.as_deref().map(goal_summary).unwrap_or_default(),
            "status": "stopped",
            "reason": Value::Null,
            "started": now,
            "meter": meter,
        })
    });
    apply_goal_fields_to_json(
        &mut reg_entry,
        goal.as_deref(),
        goal_status.as_deref(),
        name,
    );
    apply_wake_fields_to_json(&mut reg_entry, wake);
    registry_set(&reg, &reg_entry);
}

fn set_wake_state_in(
    root: &Path,
    state_dir: &Path,
    name: &str,
    wake_at_ms: u64,
    reason: Option<&str>,
    allow_timer: bool,
    source: &str,
) -> Result<WakeState, String> {
    validate_agent_name(name)?;
    let dir = agents_dir_in(state_dir).join(name);
    fs::create_dir_all(dir.join("inbox"))
        .and_then(|_| fs::create_dir_all(dir.join("out")))
        .map_err(|e| format!("cannot create agent dir: {e}"))?;

    let _lock = Flock::acquire(&dir.join(WAKE_LOCK))
        .map_err(|e| format!("cannot lock {}: {e}", dir.display()))?;
    if let Some(prev) = read_wake_state(&dir) {
        if let Some(pid) = prev.timer_pid {
            kill_pid(pid);
        }
    }
    let now = now_ms() as u64;
    let wake_at = format_iso_utc(wake_at_ms, true);
    let clean_reason = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate(s, 300).to_string());
    let token = new_uuid_v4(&dir);
    let mut state = WakeState {
        wake_at,
        wake_at_ms,
        reason: clean_reason,
        set_at_ms: now,
        token: token.clone(),
        timer_pid: None,
    };
    write_atomic(&dir.join(WAKE_FILE), &wake_to_json_file(&state).to_string());

    if allow_timer && !external_wake_scheduler_enabled() {
        match spawn_wake_timer(root, state_dir, name, wake_at_ms, &token) {
            Ok(Some(pid)) => {
                state.timer_pid = Some(pid);
                write_atomic(&dir.join(WAKE_FILE), &wake_to_json_file(&state).to_string());
            }
            Ok(None) => {}
            Err(e) => return Err(e),
        }
    }

    sync_wake_to_meta_and_registry(root, state_dir, &dir, name, Some(&state), now);

    if let Ok(mut ev) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("events.jsonl"))
    {
        let _ = writeln!(
            ev,
            "{}",
            json!({
                "t": now,
                "kind": "wake",
                "source": source,
                "wake_at": state.wake_at,
                "wake_at_ms": state.wake_at_ms,
                "reason": state.reason,
                "timer_pid": state.timer_pid,
                "cleared": false,
            })
        );
    }

    Ok(state)
}

/// Clear any pending wake for `name`, killing its detached timer process if alive.
/// Returns `Ok(true)` if a pending wake existed and was cleared, `Ok(false)` if none was set.
fn clear_wake_state_in(
    root: &Path,
    state_dir: &Path,
    name: &str,
    source: &str,
) -> Result<bool, String> {
    validate_agent_name(name)?;
    let dir = agents_dir_in(state_dir).join(name);
    let wake_path = dir.join(WAKE_FILE);
    let has_file = wake_path.is_file();
    let meta_has_wake = !read_meta(&dir)["next_wake_at"].is_null();
    if !has_file && !meta_has_wake {
        return Ok(false);
    }
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create agent dir: {e}"))?;
    let _lock = Flock::acquire(&dir.join(WAKE_LOCK))
        .map_err(|e| format!("cannot lock {}: {e}", dir.display()))?;
    let prev = read_wake_state(&dir);
    if let Some(ref w) = prev {
        if let Some(pid) = w.timer_pid {
            kill_pid(pid);
        }
    }
    let existed =
        prev.is_some() || wake_path.is_file() || !read_meta(&dir)["next_wake_at"].is_null();
    if let Err(e) = fs::remove_file(&wake_path) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(format!("cannot remove {WAKE_FILE}: {e}"));
        }
    }
    let now = now_ms() as u64;
    if existed {
        sync_wake_to_meta_and_registry(root, state_dir, &dir, name, None, now);
        if let Ok(mut ev) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("events.jsonl"))
        {
            let _ = writeln!(
                ev,
                "{}",
                json!({
                    "t": now,
                    "kind": "wake",
                    "source": source,
                    "wake_at": Value::Null,
                    "wake_at_ms": Value::Null,
                    "reason": Value::Null,
                    "cleared": true,
                })
            );
        }
    }
    Ok(existed)
}

/// True if an explicit wake action (`nib wake`, `--clear`, ACP, or REPL) ran after `offset_bytes`.
fn wake_touched_explicitly_since(dir: &Path, offset_bytes: u64) -> bool {
    let Ok(mut f) = fs::File::open(dir.join("events.jsonl")) else {
        return false;
    };
    use std::io::Seek;
    if f.seek(io::SeekFrom::Start(offset_bytes)).is_err() {
        return false;
    }
    let mut tail = String::new();
    if f.read_to_string(&mut tail).is_err() {
        return false;
    }
    let mut touched = false;
    for line in tail.lines() {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            match v["kind"].as_str() {
                Some("wake") => {
                    touched = !matches!(
                        v["source"].as_str(),
                        Some("incoming_message") | Some("wake_fire")
                    );
                }
                Some("wake_fire") => {
                    touched = false;
                }
                _ => {}
            }
        }
    }
    touched
}

fn new_uuid_v4(seed: &Path) -> String {
    let seq = UUID_SEQ.fetch_add(1, Ordering::Relaxed);
    let hex =
        sha256_hex(format!("{}:{}:{seq}:{}", now_ms(), process::id(), seed.display()).as_bytes());
    let mut bytes = [0u8; 16];
    for (i, slot) in bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap_or(0);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn transcript_to_jsonl(msgs: &[Value]) -> String {
    let mut s = String::new();
    for m in msgs {
        s.push_str(&serde_json::to_string(m).unwrap_or_default());
        s.push('\n');
    }
    s
}

/// Parse the transcript: one JSON message with a role per line. Blank lines are skipped.
fn parse_transcript(s: &str) -> Result<Vec<Value>, String> {
    let mut msgs = Vec::new();
    for (idx, line) in s.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let m: Value = serde_json::from_str(line).map_err(|e| format!("line {}: {e}", idx + 1))?;
        if m["role"].as_str().is_none_or(|r| r.trim().is_empty()) {
            return Err(format!("line {}: missing a non-empty 'role'", idx + 1));
        }
        msgs.push(m);
    }
    if msgs.is_empty() {
        return Err("no messages".into());
    }
    Ok(msgs)
}

/// Read the transcript file under a lock held by the caller. `Ok(None)` means it
/// still matches `expected`. A file that does not parse is read once more after
/// 50 ms, because an editor may be mid-write.
fn read_transcript(path: &Path, expected: &str) -> Result<Option<(String, Vec<Value>)>, String> {
    let s = fs::read_to_string(path).unwrap_or_default();
    if s == expected {
        return Ok(None);
    }
    match parse_transcript(&s) {
        Ok(msgs) => Ok(Some((s, msgs))),
        Err(why) => {
            thread::sleep(Duration::from_millis(50));
            let s = fs::read_to_string(path).unwrap_or_default();
            if s == expected {
                return Ok(None);
            }
            parse_transcript(&s)
                .map(|msgs| Some((s, msgs)))
                .map_err(|_| why)
        }
    }
}

fn find_root_with(cwd: &Path, get_env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    if let Some(r) = get_env("NIB_ROOT").filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(r);
    }
    if let Some(r) = get_env("AGENTS_ROOT").filter(|s| !s.trim().is_empty()) {
        return PathBuf::from(r);
    }
    let mut d = cwd;
    loop {
        if d.join(".nib").is_dir() {
            return d.to_path_buf();
        }
        match d.parent() {
            Some(p) => d = p,
            None => return cwd.to_path_buf(),
        }
    }
}

fn find_root() -> PathBuf {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    find_root_with(&cwd, &runtime_env_var)
}

fn find_state_dir_with(
    root: &Path,
    launch_cwd: &Path,
    get_env: &dyn Fn(&str) -> Option<String>,
) -> PathBuf {
    if let Some(raw) = get_env("NIB_STATE_DIR").filter(|s| !s.trim().is_empty()) {
        let p = PathBuf::from(raw.trim());
        return if p.is_relative() {
            launch_cwd.join(p)
        } else {
            p
        };
    }
    root.join(".nib")
}

fn find_state_dir(root: &Path, launch_cwd: &Path) -> PathBuf {
    find_state_dir_with(root, launch_cwd, &runtime_env_var)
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
            if t.is_empty() {
                None
            } else {
                Some(vec![t.to_string()])
            }
        }
        Value::Array(arr) => {
            let v: Vec<String> = arr
                .iter()
                .filter_map(|x| {
                    x.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                })
                .collect();
            if v.is_empty() {
                None
            } else {
                Some(v)
            }
        }
        _ => None,
    }
}

fn normalize_model_slug(model: &str) -> (String, String) {
    let raw = model.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return (String::new(), String::new());
    }
    let top_prefix = raw.split('/').next().unwrap_or("").to_string();
    let after_slash = raw.rsplit('/').next().unwrap_or(&raw);
    let no_tag = after_slash.split('@').next().unwrap_or(after_slash);
    let no_auto = no_tag.strip_prefix("auto:").unwrap_or(no_tag);
    let mut slug = no_auto.split(':').next().unwrap_or(no_auto).to_string();
    loop {
        let trimmed = slug
            .strip_suffix("-xhigh")
            .or_else(|| slug.strip_suffix("-high"))
            .or_else(|| slug.strip_suffix("-medium"))
            .or_else(|| slug.strip_suffix("-low"))
            .or_else(|| slug.strip_suffix("-thinking"));
        match trimmed {
            Some(next) if !next.is_empty() => slug = next.to_string(),
            _ => break,
        }
    }
    (top_prefix, slug)
}

fn inferred_context_window(model: &str) -> u64 {
    let (_top, slug) = normalize_model_slug(model);
    if slug.is_empty() {
        return 200_000;
    }
    if slug.starts_with("gpt-6")
        || slug.starts_with("gpt-5")
        || slug.contains("astra")
        || slug.contains("sol")
        || slug == "codex"
        || slug.starts_with("codex-")
    {
        1_050_000
    } else if slug.contains("fable")
        || slug.contains("opus-5")
        || slug.contains("sonnet-5")
        || slug.contains("haiku-5")
        || (slug.starts_with("deepseek-v4") && !slug.ends_with("-free"))
        || slug.starts_with("glm-5")
        || slug.contains("4-6")
        || slug.contains("4.6")
        || slug.contains("4-7")
        || slug.contains("4.7")
    {
        1_000_000
    } else if slug.starts_with("gemini-4")
        || slug.starts_with("gemini-3")
        || slug.starts_with("gemini-2.5")
        || slug.contains("neon")
        || slug.contains("carbon")
        || slug.contains("argon")
    {
        1_048_576
    } else {
        200_000
    }
}

fn defaults_with(get_env: &dyn Fn(&str) -> Option<String>) -> Value {
    json!({
        "model": get_env("NIB_MODEL").unwrap_or_default(),
        "api_base": get_env("NIB_API_BASE").unwrap_or_else(|| DEFAULT_API_BASE.into()),
        "api_key_env": DEFAULT_API_KEY_ENV,
        "api_format": get_env("NIB_API_FORMAT").unwrap_or_default(),
        "reasoning_effort": get_env("NIB_REASONING_EFFORT").unwrap_or_default(),
        "tail_effort_turn": get_env("NIB_TAIL_EFFORT_TURN")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0),
        "tail_effort": get_env("NIB_TAIL_EFFORT").unwrap_or_default(),
        "model_cmd": env_model_cmd(get_env("NIB_MODEL_CMD")),
        "prompt_cache": true,
        "no_tools": false,
        "context_window": 150000,
        "context_warn_pct": 67,
        "require_wake_decision": get_env("NIB_REQUIRE_WAKE_DECISION")
            .and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
                "0" | "false" | "no" | "off" => Some(false),
                "1" | "true" | "yes" | "on" => Some(true),
                _ => None,
            })
            .unwrap_or(true),
        "max_output_tokens": 16384,
        // Audit RP-09: after an abnormal stop (max_turns / budget / model_error) arm a one-shot
        // wake when none is armed, so an agent never ends stopped without a wake.
        "auto_rearm": true,
        // Per-turn task heartbeat: after each turn, call `nib-task heartbeat --from-harness`
        // so the task this agent is working on gets last_update_heartbeat + last_update=now.
        "task_heartbeat": true,
        "task_heartbeat_bin": "nib-task",
        "auto_rearm_delay_s": 120,
        "auto_rearm_overflow_s": 1800,
        "max_turns": 200,
        "max_cost_usd": 0.0,
        "max_minutes": 0.0,
        "timeout_s": 120,
        "max_timeout_s": 3600,
        "output_max_chars": 32000,
        "price_in_per_m": 0.0,
        "price_out_per_m": 0.0,
        "request_timeout_s": 600
    })
}

#[cfg(test)]
fn defaults() -> Value {
    let mut c = defaults_with(&runtime_env_var);
    c["require_wake_decision"] = json!(false);
    c
}

fn merge_config(base: &mut Value, over: &Value, defs: &Value) {
    if let (Some(b), Some(o)) = (base.as_object_mut(), over.as_object()) {
        let is_init_template = defs
            .as_object()
            .is_some_and(|d| o.keys().filter(|k| d.contains_key(*k)).count() >= 12);
        for (k, v) in o {
            if matches!(
                k.as_str(),
                "model" | "api_format" | "reasoning_effort" | "tail_effort"
            ) && v.as_str() == Some("")
                && b.get(k)
                    .and_then(|x| x.as_str())
                    .is_some_and(|s| !s.is_empty())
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct CustomProvider {
    name: String,
    base_url: String,
    api_key_env: String,
    api_format: String,
}

fn parse_providers_txt(text: &str) -> Vec<CustomProvider> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let stripped = match raw.find('#') {
            Some(0) => continue,
            Some(idx) if raw[..idx].chars().last().is_some_and(char::is_whitespace) => &raw[..idx],
            _ => raw,
        };
        let line = stripped.trim();
        if line.is_empty() {
            continue;
        }
        let tokens: Vec<String> = line
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | '|'))
            .filter(|s| !s.is_empty())
            .flat_map(|tok| {
                if let Some((k, v)) = tok.split_once('=') {
                    if !k.is_empty() && (v.starts_with("http://") || v.starts_with("https://")) {
                        return vec![k.to_string(), v.to_string()];
                    }
                }
                vec![tok.to_string()]
            })
            .collect();
        if tokens.len() < 2 {
            continue;
        }
        let name = tokens[0].trim().to_string();
        let base_url = tokens[1].trim().trim_end_matches('/').to_string();
        if name.is_empty() || !(base_url.starts_with("http://") || base_url.starts_with("https://"))
        {
            continue;
        }
        let api_key_env = tokens
            .get(2)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && *s != "-" && !s.eq_ignore_ascii_case("none"))
            .unwrap_or("")
            .to_string();
        let api_format = tokens
            .get(3)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| matches!(s.as_str(), "openai" | "anthropic"))
            .unwrap_or_else(|| {
                if base_url.to_ascii_lowercase().contains("anthropic") {
                    "anthropic".to_string()
                } else {
                    "openai".to_string()
                }
            });
        out.push(CustomProvider {
            name,
            base_url,
            api_key_env,
            api_format,
        });
    }
    out
}

fn load_providers_txt(home: Option<&Path>) -> Vec<CustomProvider> {
    let Some(h) = home else {
        return Vec::new();
    };
    fs::read_to_string(h.join(".agents").join("providers.txt"))
        .map(|s| parse_providers_txt(&s))
        .unwrap_or_default()
}

/// Auto-detect provider endpoint and wire format from standard API key env vars
/// or `~/.agents/providers.txt` when explicit NIB_API_BASE / NIB_API_KEY configuration is absent.
fn resolve_provider_with(
    cfg: &mut Value,
    has_env: &dyn Fn(&str) -> bool,
    custom: &[CustomProvider],
) {
    let base = cfg["api_base"].as_str().unwrap_or("");
    let key_env = cfg["api_key_env"].as_str().unwrap_or("");
    let model = cfg["model"].as_str().unwrap_or("").to_string();
    if parse_subscription_model(&model).is_some() {
        return;
    }
    if parse_opencode_go_model(&model).is_some() {
        if cfg["api_format"].as_str().unwrap_or("").is_empty() {
            cfg["api_format"] = json!("openai");
        }
        return;
    }
    let is_sail_model = sail_model_name(&model).is_some();
    // Leaving the Sail model (e.g. `/model`) drops the Sail endpoint so the new model resolves normally.
    if !is_sail_model && cfg["api_format"].as_str() == Some("sail") && base == DEFAULT_SAIL_API_BASE
    {
        cfg["api_base"] = json!(DEFAULT_API_BASE);
        cfg["api_key_env"] = json!(DEFAULT_API_KEY_ENV);
        cfg["api_format"] = json!("");
        return resolve_provider_with(cfg, has_env, custom);
    }
    // The Sail model goes straight to Sail flex unless an API base was set explicitly.
    let forced_sail = model.trim().len() > 5 && model.trim()[..5].eq_ignore_ascii_case("sail/");
    let explicit_base = !matches!(base, DEFAULT_API_BASE | DEFAULT_SAIL_API_BASE)
        || cfg["_explicit_api_base"].as_bool() == Some(true)
        || has_env("NIB_API_BASE");
    if is_sail_model && (forced_sail || !explicit_base) {
        let keep_key_env = !matches!(key_env, "" | DEFAULT_API_KEY_ENV) && has_env(key_env);
        if !explicit_base {
            cfg["api_base"] = json!(DEFAULT_SAIL_API_BASE);
        }
        if !keep_key_env {
            cfg["api_key_env"] = json!(SAIL_API_KEY_ENV);
        }
        cfg["api_format"] = json!("sail");
        return;
    }
    if base == DEFAULT_API_BASE
        && key_env == DEFAULT_API_KEY_ENV
        && !has_env("NIB_API_BASE")
        && !has_env(DEFAULT_API_KEY_ENV)
    {
        let mut matched = false;
        let model_prefix = model.split_once('/').map(|(p, _)| p);
        if let Some(p) = custom.iter().find(|p| {
            let matches_model = model_prefix.is_some_and(|pref| pref.eq_ignore_ascii_case(&p.name))
                || model.eq_ignore_ascii_case(&p.name);
            matches_model && (p.api_key_env.is_empty() || has_env(&p.api_key_env))
        }) {
            cfg["api_base"] = json!(p.base_url);
            cfg["api_key_env"] = json!(p.api_key_env);
            if cfg["api_format"].as_str().unwrap_or("").is_empty() {
                cfg["api_format"] = json!(p.api_format);
            }
            matched = true;
        }
        if !matched {
            if let Some(hint) = provider_hint_env(&model) {
                if has_env(hint) {
                    if let Some((env_name, provider_base, fmt)) =
                        PROVIDER_ENVS.iter().find(|(e, _, _)| *e == hint)
                    {
                        cfg["api_base"] = json!(provider_base);
                        cfg["api_key_env"] = json!(env_name);
                        if cfg["api_format"].as_str().unwrap_or("").is_empty() {
                            cfg["api_format"] = json!(fmt);
                        }
                        matched = true;
                    }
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
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            if let Some(p) = custom
                .iter()
                .find(|p| !p.api_key_env.is_empty() && has_env(&p.api_key_env))
            {
                cfg["api_base"] = json!(p.base_url);
                cfg["api_key_env"] = json!(p.api_key_env);
                if cfg["api_format"].as_str().unwrap_or("").is_empty() {
                    cfg["api_format"] = json!(p.api_format);
                }
            }
        }
    }
    if cfg["api_format"].as_str().unwrap_or("").is_empty() {
        let resolved_base = cfg["api_base"].as_str().unwrap_or("").to_ascii_lowercase();
        let fmt = if resolved_base.contains("api.anthropic.com") {
            "anthropic"
        } else {
            "openai"
        };
        cfg["api_format"] = json!(fmt);
    }
}

fn load_config_env_in(
    root: &Path,
    state_dir: &Path,
    home: Option<&Path>,
    overrides: &[(String, String)],
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Value {
    let defs = defaults_with(&|_| None);
    let mut c = defs.clone();
    let mut files = vec![];
    if let Some(h) = home {
        files.push(h.join(".config/nib/config.json"));
    }
    let default_state = root.join(".nib");
    files.push(default_state.join("config.json"));
    if state_dir != default_state {
        files.push(state_dir.join("config.json"));
    }
    let mut ctx_win_explicit = false;
    for f in files {
        if let Ok(s) = fs::read_to_string(&f) {
            match serde_json::from_str::<Value>(&s) {
                Ok(v) => {
                    if let Some(o) = v.as_object() {
                        let is_init = defs
                            .as_object()
                            .is_some_and(|d| o.keys().filter(|k| d.contains_key(*k)).count() >= 12);
                        if o.contains_key("context_window")
                            && !(is_init && defs.get("context_window") == o.get("context_window"))
                        {
                            ctx_win_explicit = true;
                        }
                    }
                    merge_config(&mut c, &v, &defs);
                }
                Err(e) => eprintln!("nib: ignoring {}: {e}", f.display()),
            }
        }
    }
    for (env_k, cfg_k) in [
        ("NIB_MODEL", "model"),
        ("NIB_API_BASE", "api_base"),
        ("NIB_API_FORMAT", "api_format"),
        ("NIB_REASONING_EFFORT", "reasoning_effort"),
        ("NIB_TAIL_EFFORT", "tail_effort"),
    ] {
        if let Some(val) = get_env(env_k).filter(|s| !s.is_empty()) {
            c[cfg_k] = json!(val);
            if cfg_k == "api_base" {
                c["_explicit_api_base"] = json!(true);
            }
        }
    }
    if let Some(raw) = get_env("NIB_TAIL_EFFORT_TURN") {
        if let Ok(n) = raw.trim().parse::<u64>() {
            c["tail_effort_turn"] = json!(n);
        }
    }
    let mc = env_model_cmd(get_env("NIB_MODEL_CMD"));
    if !mc.is_null() {
        c["model_cmd"] = mc;
    }
    if let Some(raw) = get_env("NIB_AUTO_REARM") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "no" | "off" => c["auto_rearm"] = json!(false),
            "1" | "true" | "yes" | "on" => c["auto_rearm"] = json!(true),
            _ => {}
        }
    }
    if let Some(raw) = get_env("NIB_AUTO_REARM_DELAY_S") {
        if let Ok(n) = raw.trim().parse::<u64>() {
            c["auto_rearm_delay_s"] = json!(n);
        }
    }
    if let Some(raw) = get_env("NIB_REQUIRE_WAKE_DECISION") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "false" | "no" | "off" => c["require_wake_decision"] = json!(false),
            "1" | "true" | "yes" | "on" => c["require_wake_decision"] = json!(true),
            _ => {}
        }
    }
    for (k, v) in overrides {
        if k == "context_window" {
            ctx_win_explicit = true;
        }
        if k == "api_base" && !v.trim().is_empty() {
            c["_explicit_api_base"] = json!(true);
        }
        let val = serde_json::from_str::<Value>(v).unwrap_or_else(|_| Value::String(v.clone()));
        c[k.as_str()] = val;
    }
    let custom_providers = load_providers_txt(home);
    resolve_provider_with(
        &mut c,
        &|k| get_env(k).is_some_and(|v| !v.is_empty()),
        &custom_providers,
    );
    if !ctx_win_explicit {
        let model_s = c["model"].as_str().unwrap_or("");
        c["context_window"] = json!(inferred_context_window(model_s));
    }
    c
}

fn home_dir() -> Option<PathBuf> {
    env::var("HOME")
        .or_else(|_| env::var("USERPROFILE"))
        .ok()
        .map(PathBuf::from)
}

#[allow(dead_code)]
fn load_config_env(
    root: &Path,
    home: Option<&Path>,
    overrides: &[(String, String)],
    get_env: &dyn Fn(&str) -> Option<String>,
) -> Value {
    let state_dir = find_state_dir_with(root, root, get_env);
    load_config_env_in(root, &state_dir, home, overrides, get_env)
}

fn load_config_in(root: &Path, state_dir: &Path, overrides: &[(String, String)]) -> Value {
    let home = home_dir();
    load_config_env_in(root, state_dir, home.as_deref(), overrides, &|k| {
        runtime_env_var(k).filter(|v| !v.is_empty())
    })
}

#[allow(dead_code)]
fn load_config(root: &Path, overrides: &[(String, String)]) -> Value {
    load_config_in(root, &find_state_dir(root, root), overrides)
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

fn strip_nul_bytes(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\0') {
        std::borrow::Cow::Owned(s.replace('\0', ""))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// Hint appended to a bash result when a foreground call blocked the turn for a long time.
/// Purely advisory: nudges toward background=true or shorter timeouts so polling loops don't stall a turn.
fn slow_tool_hint(elapsed_ms: u64, background: bool) -> Option<String> {
    if background || elapsed_ms < 45_000 {
        return None;
    }
    Some(format!(
        "[hint] This bash call ran {}s in the foreground and blocked the turn. For waits/polls use background=true (or a shorter timeout + self-wake); keep foreground commands short.",
        elapsed_ms / 1000
    ))
}

fn format_truncated_tool_output(raw_bytes: &[u8], max: usize, out_path: &Path) -> String {
    let lossy = String::from_utf8_lossy(raw_bytes);
    let text = strip_nul_bytes(&lossy);
    let mut out = truncate(&text, max);
    if text.len() > max {
        out.push_str(&format!(
            "\n[full output: {} ({max}/{} bytes shown)]",
            out_path.display(),
            raw_bytes.len()
        ));
    } else if raw_bytes.len() > max {
        out.push_str(&format!(
            "\n[full output: {} ({}/{} bytes shown)]",
            out_path.display(),
            text.len(),
            raw_bytes.len()
        ));
    }
    out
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
    format!(
        "{}\n[... {} bytes cut by nib ...]\n{}",
        &s[..a],
        b - a,
        &s[b..]
    )
}

/// Pull a bash command out of a tool call the model wrote as text.
fn text_call(content: &str) -> Option<String> {
    let i = content.find("<parameter=command")? + "<parameter=command".len();
    let rest = &content[i..];
    let rest = rest.strip_prefix('>').unwrap_or(rest);
    let end = rest
        .find("</parameter>")
        .or_else(|| rest.find("</function>"))
        .unwrap_or(rest.len());
    let cmd = rest[..end].trim();
    if cmd.is_empty() {
        None
    } else {
        Some(cmd.to_string())
    }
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
    tok_cache_write: u64,
    tok_out: u64,
    cost_usd: f64,
    api_cost_usd: f64,
    opencode_allowance_usd: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ModelPricing {
    input: f64,
    cached: f64,
    write_5m: f64,
    write_1h: f64,
    output: f64,
    long_threshold: u64,
    long_input: f64,
    long_cached: f64,
    long_output: f64,
}

impl ModelPricing {
    const fn flat(input: f64, cached: f64, write_5m: f64, write_1h: f64, output: f64) -> Self {
        Self {
            input,
            cached,
            write_5m,
            write_1h,
            output,
            long_threshold: 0,
            long_input: input,
            long_cached: cached,
            long_output: output,
        }
    }

    const fn tiered(
        input: f64,
        cached: f64,
        output: f64,
        long_threshold: u64,
        long_input: f64,
        long_cached: f64,
        long_output: f64,
    ) -> Self {
        Self {
            input,
            cached,
            write_5m: input,
            write_1h: input,
            output,
            long_threshold,
            long_input,
            long_cached,
            long_output,
        }
    }
}

/// Public list prices (`$ / 1M tokens`) verified against `docs/pricing-and-caching.md`.
fn builtin_api_pricing(model: &str) -> Option<ModelPricing> {
    let (top_prefix, slug) = normalize_model_slug(model);
    if slug.is_empty() {
        return None;
    }
    if slug.contains("fable") {
        Some(ModelPricing::flat(8.0, 0.20, 10.0, 16.0, 40.0))
    } else if slug.contains("opus-5-5") || slug.contains("opus-5.5") {
        Some(ModelPricing::flat(4.0, 0.20, 5.0, 8.0, 20.0))
    } else if slug.contains("opus") {
        Some(ModelPricing::flat(5.0, 0.50, 6.25, 10.0, 25.0))
    } else if slug.contains("sonnet-5") {
        Some(ModelPricing::flat(2.0, 0.20, 2.50, 4.0, 10.0))
    } else if slug.contains("sonnet") {
        Some(ModelPricing::flat(3.0, 0.30, 3.75, 6.0, 15.0))
    } else if slug.contains("haiku") {
        Some(ModelPricing::flat(1.0, 0.10, 1.25, 2.0, 5.0))
    } else if slug == "gpt-6-astra" || slug.starts_with("gpt-6-astra-") {
        Some(ModelPricing::tiered(
            10.0, 1.0, 50.0, 272_000, 20.0, 2.0, 75.0,
        ))
    } else if slug.starts_with("gpt-6")
        || slug.contains("astra")
        || slug.contains("sol")
        || slug == "codex"
        || slug.starts_with("codex-")
    {
        Some(ModelPricing::tiered(
            8.0, 0.40, 40.0, 272_000, 16.0, 0.80, 60.0,
        ))
    } else if slug.starts_with("gpt-5") {
        Some(ModelPricing::flat(2.50, 0.25, 2.50, 2.50, 15.0))
    } else if slug.contains("neon") {
        Some(ModelPricing::flat(3.0, 0.15, 3.0, 3.0, 15.0))
    } else if slug.contains("carbon") || slug.contains("argon") {
        Some(ModelPricing::flat(2.0, 0.10, 2.0, 2.0, 10.0))
    } else if slug.starts_with("gemini-2.5-pro") {
        Some(ModelPricing::tiered(
            1.25, 0.125, 10.0, 200_000, 2.50, 0.25, 15.0,
        ))
    } else if slug.starts_with("gemini-4") || slug.starts_with("gemini-3") {
        Some(ModelPricing::flat(1.25, 0.125, 1.25, 1.25, 10.0))
    } else if slug.starts_with("deepseek-v4.1-flash") || slug.starts_with("deepseek-flash") {
        Some(ModelPricing::flat(0.15, 0.003, 0.15, 0.15, 0.60))
    } else if slug.starts_with("deepseek-v4-pro") {
        Some(ModelPricing::flat(0.66, 0.022, 0.66, 0.66, 1.98))
    } else if slug.contains("deepseek") {
        Some(ModelPricing::flat(0.28, 0.028, 0.28, 0.28, 0.42))
    } else if slug.starts_with("glm") || top_prefix == "glm" {
        Some(ModelPricing::flat(0.50, 0.05, 0.50, 0.50, 2.0))
    } else {
        None
    }
}

fn usage_cache_write_breakdown(u: &Value) -> (u64, u64, u64) {
    let ptd = &u["prompt_tokens_details"];
    let d_cw = ptd["cache_write_tokens"].as_u64().unwrap_or(0);
    let d_5m = ptd["cache_write_5m_tokens"].as_u64().unwrap_or(0);
    let d_1h = ptd["cache_write_1h_tokens"].as_u64().unwrap_or(0);
    if d_cw > 0 || d_5m > 0 || d_1h > 0 {
        let total = d_cw.max(d_5m + d_1h);
        let w1h = d_1h.min(total);
        let w5m = if d_5m > 0 || d_1h > 0 {
            d_5m.min(total.saturating_sub(w1h))
        } else {
            total
        };
        return (total, w5m, w1h);
    }
    let cc = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    let w5 = u["cache_creation"]["ephemeral_5m_input_tokens"]
        .as_u64()
        .unwrap_or(0);
    let w1h = u["cache_creation"]["ephemeral_1h_input_tokens"]
        .as_u64()
        .unwrap_or(0);
    let total = cc.max(w5 + w1h);
    if total == 0 {
        return (0, 0, 0);
    }
    let eff_1h = w1h.min(total);
    let eff_5m = if w5 > 0 || w1h > 0 {
        total.saturating_sub(eff_1h)
    } else {
        total
    };
    (total, eff_5m, eff_1h)
}

fn compute_api_list_cost_detailed(
    model: &str,
    pi: u64,
    pc: u64,
    cw: u64,
    cw5: u64,
    cw1h: u64,
    po: u64,
) -> Option<f64> {
    let p = builtin_api_pricing(model)?;
    let is_long = p.long_threshold > 0 && pi > p.long_threshold;
    let (r_in, r_cached, r_w5, r_w1h, r_out) = if is_long {
        (
            p.long_input,
            p.long_cached,
            p.long_input,
            p.long_input,
            p.long_output,
        )
    } else {
        (p.input, p.cached, p.write_5m, p.write_1h, p.output)
    };
    let cached = pc.min(pi);
    let rem_after_cached = pi.saturating_sub(cached);
    let w1h = cw1h.min(rem_after_cached);
    let rem_after_1h = rem_after_cached.saturating_sub(w1h);
    let w5 = if cw5 > 0 || cw1h > 0 {
        cw5.min(rem_after_1h)
    } else {
        cw.min(rem_after_1h)
    };
    let uncached = rem_after_1h.saturating_sub(w5);
    Some(
        (uncached as f64) * r_in / 1e6
            + (cached as f64) * r_cached / 1e6
            + (w5 as f64) * r_w5 / 1e6
            + (w1h as f64) * r_w1h / 1e6
            + (po as f64) * r_out / 1e6,
    )
}

#[cfg(test)]
fn compute_api_list_cost(model: &str, pi: u64, pc: u64, po: u64) -> Option<f64> {
    compute_api_list_cost_detailed(model, pi, pc, 0, 0, 0, po)
}

fn model_price_triple(cfg: &Value, model: &str) -> Option<(f64, f64, f64)> {
    let read_triple = |entry: &Value| -> Option<(f64, f64, f64)> {
        let pin = entry["in"]
            .as_f64()
            .or_else(|| entry["price_in_per_m"].as_f64());
        let pout = entry["out"]
            .as_f64()
            .or_else(|| entry["price_out_per_m"].as_f64());
        let pcached = entry["cached"]
            .as_f64()
            .or_else(|| entry["price_cached_per_m"].as_f64());
        if pin.is_none() && pout.is_none() && pcached.is_none() {
            return None;
        }
        let pin_v = pin.unwrap_or(0.0);
        let pout_v = pout.unwrap_or(0.0);
        Some((pin_v, pcached.unwrap_or(pin_v), pout_v))
    };
    if let Some(prices) = cfg["model_prices"].as_object() {
        for key in [
            Some(model),
            model.split('/').next_back(),
            model.split('/').next(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(v) = prices.get(key) {
                if let Some(triple) = read_triple(v) {
                    return Some(triple);
                }
            }
        }
    }
    let pin = cfg["price_in_per_m"].as_f64().unwrap_or(0.0);
    let pout = cfg["price_out_per_m"].as_f64().unwrap_or(0.0);
    let pcached = cfg.get("price_cached_per_m").and_then(Value::as_f64);
    if pin > 0.0 || pout > 0.0 || pcached.is_some_and(|v| v > 0.0) {
        Some((pin, pcached.unwrap_or(pin), pout))
    } else {
        None
    }
}

fn extract_opencode_allowance(usage: &Value, header_allowance: Option<f64>) -> f64 {
    usage["opencode"]["allowance"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .or_else(|| header_allowance.filter(|v| v.is_finite() && *v >= 0.0))
        .unwrap_or(0.0)
}

fn compute_turn_cost_full(
    cfg: &Value,
    model: &str,
    usage: &Value,
    pi: u64,
    pc: u64,
    po: u64,
    header_allowance: Option<f64>,
) -> (f64, f64, f64, &'static str) {
    let (cw, cw5, cw1h) = usage_cache_write_breakdown(usage);
    let opencode_list = usage["opencode"]["list_cost"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0);
    let opencode_allowance = extract_opencode_allowance(usage, header_allowance);
    if usage["sail"].is_object() {
        if let Some(c) = usage["cost_usd"]
            .as_f64()
            .filter(|c| c.is_finite() && *c >= 0.0)
        {
            return (c, c, 0.0, "sail_flex");
        }
    }
    let api_list =
        opencode_list.or_else(|| compute_api_list_cost_detailed(model, pi, pc, cw, cw5, cw1h, po));
    if let Some(c) = usage["cost_usd"]
        .as_f64()
        .or_else(|| usage["cost"].as_f64())
    {
        if c.is_finite() && c >= 0.0 {
            return (c, api_list.unwrap_or(c), opencode_allowance, "provider");
        }
    }
    if let Some((pin, pcached, pout)) = model_price_triple(cfg, model) {
        let cached = pc.min(pi);
        let uncached = pi.saturating_sub(cached);
        let cfg_cost = (uncached as f64) * pin / 1e6
            + (cached as f64) * pcached / 1e6
            + (po as f64) * pout / 1e6;
        return (
            cfg_cost,
            api_list.unwrap_or(cfg_cost),
            opencode_allowance,
            "config",
        );
    }
    if let Some(list_cost) = api_list {
        let basis = if historically_subscription_model(model) {
            "api_equivalent"
        } else {
            "api_list"
        };
        return (list_cost, list_cost, opencode_allowance, basis);
    }
    (0.0, 0.0, opencode_allowance, "unknown")
}

#[allow(dead_code)]
fn compute_turn_cost_with_basis(
    cfg: &Value,
    model: &str,
    usage: &Value,
    pi: u64,
    pc: u64,
    po: u64,
) -> (f64, f64, &'static str) {
    let (cost, api_cost, _, basis) = compute_turn_cost_full(cfg, model, usage, pi, pc, po, None);
    (cost, api_cost, basis)
}

fn sanitize_tool_call_id(raw: &str, idx: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(56)
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && raw == trimmed
        && raw.len() <= 64
    {
        raw.to_string()
    } else if trimmed.is_empty() {
        format!("call_{idx}")
    } else {
        format!("call_{trimmed}_{idx}")
    }
}

fn value_content_to_string(v: &Value) -> String {
    let raw = match v {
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
    };
    strip_nul_bytes(&raw).into_owned()
}

/// Preserve multimodal user parts (text + valid `image_url` items) while flattening text-only arrays.
fn canonicalize_user_content(v: &Value) -> Value {
    let Value::Array(arr) = v else {
        return Value::String(value_content_to_string(v));
    };
    let mut parts = Vec::with_capacity(arr.len());
    let mut has_image = false;
    for item in arr {
        if item["type"].as_str() == Some("image_url") {
            if let Some(url) = item["image_url"]["url"].as_str().filter(|u| !u.is_empty()) {
                has_image = true;
                parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
                continue;
            }
        }
        let raw_text = item
            .as_str()
            .map(String::from)
            .or_else(|| item["text"].as_str().map(String::from))
            .or_else(|| item["content"].as_str().map(String::from))
            .unwrap_or_default();
        let text = strip_nul_bytes(&raw_text);
        if !text.is_empty() {
            parts.push(json!({"type": "text", "text": text.as_ref()}));
        }
    }
    if has_image {
        Value::Array(parts)
    } else {
        Value::String(value_content_to_string(v))
    }
}

fn api_base_host(api_base: &str) -> String {
    let s = api_base.trim();
    let after_scheme = s.split_once("://").map(|(_, rest)| rest).unwrap_or(s);
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if let Some(bracketed) = host_port
        .strip_prefix('[')
        .and_then(|r| r.split(']').next())
    {
        bracketed.to_ascii_lowercase()
    } else {
        host_port
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    }
}

fn host_matches_any(host: &str, domains: &[&str]) -> bool {
    !host.is_empty()
        && domains
            .iter()
            .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Return `(send_reasoning, fill_empty_on_tool_calls)` for the configured OpenAI-compatible target.
fn reasoning_history_policy(cfg: &Value) -> (bool, bool) {
    let host = api_base_host(cfg["api_base"].as_str().unwrap_or(""));
    let raw_model = cfg["model"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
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
        || slug
            .strip_prefix("deepseek-r")
            .is_some_and(|r| r.as_bytes().first().is_some_and(u8::is_ascii_digit))
        || slug.starts_with("deepseek-v3.2")
        || slug
            .strip_prefix("deepseek-v")
            .is_some_and(|r| matches!(r.as_bytes().first(), Some(b'4'..=b'9')))
        || slug.starts_with("deepseek-flash")
        || slug
            .strip_prefix("kimi-k")
            .is_some_and(|r| matches!(r.as_bytes().first(), Some(b'2'..=b'9')))
        || slug
            .strip_prefix("glm-4.")
            .is_some_and(|r| matches!(r.as_bytes().first(), Some(b'5'..=b'9')))
        || slug
            .strip_prefix("glm-")
            .is_some_and(|r| matches!(r.as_bytes().first(), Some(b'5'..=b'9')))
        || slug
            .strip_prefix("minimax-m")
            .is_some_and(|r| matches!(r.as_bytes().first(), Some(b'2'..=b'9')))
        || slug
            .strip_prefix("qwen")
            .is_some_and(|r| matches!(r.as_bytes().first(), Some(b'3'..=b'9')))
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
        || slug
            .strip_prefix("deepseek-r")
            .is_some_and(|r| r.as_bytes().first().is_some_and(u8::is_ascii_digit))
        || slug.starts_with("deepseek-v3.2")
        || slug
            .strip_prefix("deepseek-v")
            .is_some_and(|r| matches!(r.as_bytes().first(), Some(b'4'..=b'9')))
        || slug.starts_with("deepseek-flash")
        || slug
            .strip_prefix("kimi-k")
            .is_some_and(|r| matches!(r.as_bytes().first(), Some(b'2'..=b'9')))
        || slug.starts_with("glm-");

    let default_send =
        interleaved_host || interleaved_slug || host_matches_any(&host, &["openrouter.ai"]);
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

/// Normalize transcript messages and optionally retain assistant `reasoning_content` for interleaved-reasoning models.
fn canonicalize_transcript_msgs_with(msgs: &mut Vec<Value>, keep_reasoning: bool) {
    canonicalize_transcript_msgs_impl(msgs, keep_reasoning, true);
}

fn canonicalize_transcript_msgs_impl(
    msgs: &mut Vec<Value>,
    keep_reasoning: bool,
    close_trailing_open: bool,
) {
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut seq = 0usize;
    let mut out = Vec::with_capacity(msgs.len());
    for m in msgs.drain(..) {
        let Some(role_raw) = m["role"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let role = role_raw.to_ascii_lowercase();
        match role.as_str() {
            "tool" => {
                let content = value_content_to_string(&m["content"]);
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
                let content = value_content_to_string(&m["content"]);
                let mut msg = json!({"role": "assistant", "content": content});
                if keep_reasoning {
                    let rc = m["reasoning_content"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| m["reasoning"].as_str().filter(|s| !s.is_empty()));
                    if let Some(r) = rc {
                        let clean_r = strip_nul_bytes(r);
                        if !clean_r.is_empty() {
                            msg["reasoning_content"] = json!(clean_r.as_ref());
                        }
                    }
                    if let Some(rr) = m["responses_reasoning"].as_array() {
                        let valid: Vec<Value> = rr
                            .iter()
                            .filter(|item| {
                                item["type"].as_str() == Some("reasoning")
                                    && item["encrypted_content"]
                                        .as_str()
                                        .is_some_and(|s| !s.is_empty())
                            })
                            .cloned()
                            .collect();
                        if !valid.is_empty() {
                            msg["responses_reasoning"] = json!(valid);
                        }
                    }
                }
                if let Some(arr) = m["tool_calls"].as_array() {
                    let mut clean_tcs = Vec::new();
                    for tc in arr {
                        let f = if tc["function"].is_object() {
                            &tc["function"]
                        } else {
                            tc
                        };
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
                        let raw_args_str = match &f["arguments"] {
                            Value::String(s) => s.clone(),
                            Value::Null => "{}".into(),
                            v => serde_json::to_string(v).unwrap_or_else(|_| "{}".into()),
                        };
                        let args_str = strip_nul_bytes(&raw_args_str).into_owned();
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
            "user" => {
                out.push(
                    json!({"role": "user", "content": canonicalize_user_content(&m["content"])}),
                );
            }
            _ => {
                out.push(json!({"role": role, "content": value_content_to_string(&m["content"])}));
            }
        }
    }
    repair_pairs_with(&mut out, close_trailing_open);
    *msgs = out;
}

/// Short reason for a failed model call, as the meter and registry record it.
fn failure_reason(err: &str) -> &'static str {
    const MARKERS: [&str; 9] = [
        "context_length_exceeded",
        "context length",
        "context window",
        "context limit",
        "maximum context",
        "too many tokens",
        "prompt is too long",
        "input length and",
        "exceeds the model",
    ];
    let e = err.to_ascii_lowercase();
    if MARKERS.iter().any(|m| e.contains(m)) {
        "context_overflow"
    } else {
        "model_error"
    }
}

/// Make every tool result follow the assistant call that asked for it, and every call have a result.
/// An interrupted run can leave either side alone, and providers then reject the whole history.
/// Drop tool results that have no call and close calls that have no result.
#[cfg(test)]
fn repair_pairs(msgs: &mut Vec<Value>) {
    repair_pairs_with(msgs, true);
}

fn repair_pairs_with(msgs: &mut Vec<Value>, close_trailing_open: bool) {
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
        if m.get("tool_calls")
            .and_then(|v| v.as_array())
            .is_some_and(|a| a.is_empty())
        {
            if let Some(obj) = m.as_object_mut() {
                obj.remove("tool_calls");
            }
        }
        if let Some(calls) = m["tool_calls"].as_array() {
            open = calls
                .iter()
                .filter_map(|c| c["id"].as_str().map(String::from))
                .collect();
        }
        out.push(m);
    }
    if close_trailing_open {
        close(&mut out, &mut open);
    }
    *msgs = out;
}

/// Translate OpenAI-style conversation history into an Anthropic Messages API payload.
fn openai_to_anthropic_req_with_mcp(
    model: &str,
    max_tokens: u64,
    msgs: &[Value],
    prompt_cache: bool,
    no_tools: bool,
    extra_tools: &[mcp::McpToolSpec],
) -> Value {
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
                                if let Some((head, data)) = url
                                    .strip_prefix("data:")
                                    .and_then(|r| r.split_once(";base64,"))
                                {
                                    push_anthropic_user_block(
                                        &mut converted,
                                        json!({"type": "image", "source": {"type": "base64", "media_type": head, "data": data}}),
                                    );
                                }
                            }
                            _ => {
                                let text = part["text"].as_str().unwrap_or("");
                                push_anthropic_user_block(
                                    &mut converted,
                                    json!({"type": "text", "text": text}),
                                );
                            }
                        }
                    }
                } else {
                    let text = m["content"].as_str().unwrap_or("");
                    push_anthropic_user_block(
                        &mut converted,
                        json!({"type": "text", "text": text}),
                    );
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
                            Value::String(s) => {
                                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                            }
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
    let used_non_msg = (!systems.is_empty() as usize) + ((!no_tools) as usize);
    if prompt_cache {
        let max_msg_bps = 4usize.saturating_sub(used_non_msg);
        let cacheable_users: Vec<usize> = converted
            .iter()
            .enumerate()
            .filter_map(|(idx, m)| {
                if m["role"].as_str() != Some("user") {
                    return None;
                }
                let arr = m["content"].as_array()?;
                let last = arr.last()?;
                let bt = last["type"].as_str().unwrap_or("");
                let empty_text = bt == "text" && last["text"].as_str().unwrap_or("").is_empty();
                let skip = bt == "thinking"
                    || bt == "redacted_thinking"
                    || empty_text
                    || last.get("cache_control").is_some();
                (!skip).then_some(idx)
            })
            .collect();
        if let Some(&last_idx) = cacheable_users.last() {
            let mut chosen = Vec::new();
            let extra_cap = max_msg_bps.saturating_sub(1);
            if extra_cap > 0 && cacheable_users.len() > 1 {
                let earlier = &cacheable_users[..cacheable_users.len() - 1];
                let stride_pos = ((earlier.len() - 1) / 4) * 4;
                if extra_cap >= 2 && stride_pos > 0 {
                    chosen.push(earlier[0]);
                }
                chosen.push(earlier[stride_pos]);
            }
            chosen.push(last_idx);
            for idx in chosen {
                if let Some(last_block) = converted[idx]["content"]
                    .as_array_mut()
                    .and_then(|arr| arr.last_mut())
                {
                    last_block["cache_control"] = json!({"type": "ephemeral"});
                }
            }
        }
    }
    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens,
        "messages": converted
    });
    if !no_tools {
        let mut tools = vec![
            json!({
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
            }),
            json!({
                "name": "view_image",
                "description": "Look at an image file (png, jpg, gif, webp) so you can read it yourself. The path is resolved in the same shell as bash. Prefer this over OCR.",
                "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
            }),
        ];
        for m in extra_tools {
            tools.push(json!({
                "name": m.exposed_name,
                "description": if m.description.is_empty() {
                    format!("MCP tool {} from server {}", m.tool_name, m.server)
                } else {
                    m.description.clone()
                },
                "input_schema": m.input_schema
            }));
        }
        if prompt_cache {
            if let Some(last_tool) = tools.last_mut() {
                last_tool["cache_control"] = json!({"type": "ephemeral"});
            }
        }
        body["tools"] = Value::Array(tools);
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

#[cfg(test)]
fn openai_to_anthropic_req(
    model: &str,
    max_tokens: u64,
    msgs: &[Value],
    prompt_cache: bool,
    no_tools: bool,
) -> Value {
    openai_to_anthropic_req_with_mcp(model, max_tokens, msgs, prompt_cache, no_tools, &[])
}

fn nonempty_model(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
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
    let (cache_write, cw5, cw1h) = usage_cache_write_breakdown(u);
    let pi = u["input_tokens"].as_u64().unwrap_or(0) + cache_write + cache_read;
    let po = u["output_tokens"].as_u64().unwrap_or(0);
    let mut out = json!({
        "choices": [{"finish_reason": finish, "message": message}],
        "usage": {
            "prompt_tokens": pi,
            "completion_tokens": po,
            "prompt_tokens_details": {
                "cached_tokens": cache_read,
                "cache_write_tokens": cache_write,
                "cache_write_5m_tokens": cw5,
                "cache_write_1h_tokens": cw1h
            }
        }
    });
    if let Some(m) = nonempty_model(&resp["model"]) {
        out["model"] = json!(m);
    }
    out
}

fn shell_command(cfg: &Value, cmd: &str) -> Command {
    // "shell" setting: argv prefix that receives the command, e.g. a docker exec wrapper.
    let sh: Vec<String> = cfg["shell"]
        .as_array()
        .map(|v| {
            v.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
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
    val.and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| s.clamp(1, 300))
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
        let msg = err["message"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| err.to_string());
        return Err(format!("model error: {}", truncate(&msg, 600)));
    }
    if v["choices"].as_array().is_none_or(|c| c.is_empty()) {
        return Err(format!(
            "missing choices in response: {}",
            truncate(&v.to_string(), 400)
        ));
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
    child: &mut SpawnedChild,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    mut on_tick: impl FnMut(),
) -> WaitOutcome {
    let deadline = Instant::now() + timeout;
    let mut nap = 2u64;
    let kill_child = |child: &mut SpawnedChild| {
        child_kill_group(child);
        let _ = child_wait(child);
    };
    loop {
        match child_try_wait(child) {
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
    let mut model_served: Option<String> = None;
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
            let msg = err["message"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| err.to_string());
            return Err(format!("model error: {}", truncate(&msg, 600)));
        }
        if v.get("usage").is_some_and(|u| !u.is_null()) {
            usage = v["usage"].clone();
        }
        if let Some(m) = nonempty_model(&v["model"]) {
            model_served = Some(m);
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
        finish = if has_calls {
            "tool_calls".into()
        } else {
            "stop".into()
        };
    }
    let mut resp = json!({"choices": [{"finish_reason": finish, "message": msg}], "usage": usage});
    if let Some(m) = model_served {
        resp["model"] = json!(m);
    }
    Ok((resp, was_cancelled))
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
    let mut model_served: Option<String> = None;
    let (mut in_tok, mut cache_create, mut cw5, mut cw1h, mut cache_read, mut out_tok) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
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
                let msg = v["error"]["message"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string());
                return Err(format!("model error: {}", truncate(&msg, 600)));
            }
            "message_start" => {
                if let Some(m) =
                    nonempty_model(&v["message"]["model"]).or_else(|| nonempty_model(&v["model"]))
                {
                    model_served = Some(m);
                }
                let u = &v["message"]["usage"];
                in_tok = u["input_tokens"].as_u64().unwrap_or(in_tok);
                cache_read = u["cache_read_input_tokens"].as_u64().unwrap_or(cache_read);
                let (cwt, w5, w1h) = usage_cache_write_breakdown(u);
                if cwt > 0 {
                    cache_create = cwt;
                    cw5 = w5;
                    cw1h = w1h;
                }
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
                    let init = if cb["input"].is_object()
                        && !cb["input"].as_object().is_some_and(|m| m.is_empty())
                    {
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
                let u = &v["usage"];
                if let Some(it) = u["input_tokens"].as_u64() {
                    in_tok = it;
                }
                if let Some(cr) = u["cache_read_input_tokens"].as_u64() {
                    cache_read = cr;
                }
                let (cwt, w5, w1h) = usage_cache_write_breakdown(u);
                if cwt > 0 {
                    cache_create = cwt;
                    cw5 = w5;
                    cw1h = w1h;
                }
                if let Some(ot) = u["output_tokens"].as_u64() {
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
        _ => {
            if has_calls {
                "tool_calls"
            } else {
                "stop"
            }
        }
    };
    let mut msg = json!({"role": "assistant", "content": text});
    if has_calls {
        msg["tool_calls"] = json!(tool_calls);
    }
    let pi = in_tok + cache_create + cache_read;
    let mut resp = json!({
        "choices": [{"finish_reason": finish, "message": msg}],
        "usage": {
            "prompt_tokens": pi,
            "completion_tokens": out_tok,
            "prompt_tokens_details": {
                "cached_tokens": cache_read,
                "cache_write_tokens": cache_create,
                "cache_write_5m_tokens": cw5,
                "cache_write_1h_tokens": cw1h
            }
        }
    });
    if let Some(m) = model_served {
        resp["model"] = json!(m);
    }
    Ok((resp, was_cancelled))
}

enum ResponsesEventOutcome {
    Continue,
    Completed,
    Error { message: String },
}

struct ResponsesParsed {
    value: Value,
}

#[derive(Default)]
struct ResponsesStreamAcc {
    items_by_idx: BTreeMap<usize, Value>,
    fallback_text: String,
    completed: Option<Value>,
    turn_state: Option<String>,
}

fn header_lookup_ci<'a>(headers: &'a Value, name: &str) -> Option<&'a Value> {
    let obj = headers.as_object()?;
    for (k, v) in obj {
        if k.eq_ignore_ascii_case(name) {
            return Some(v);
        }
    }
    None
}

impl ResponsesStreamAcc {
    fn feed(
        &mut self,
        v: &Value,
        on_text: &mut dyn FnMut(&str),
        on_thinking: &mut dyn FnMut(&str),
    ) -> ResponsesEventOutcome {
        match v["type"].as_str().unwrap_or("") {
            "codex.response.metadata" => {
                if let Some(ts) = header_lookup_ci(&v["headers"], "x-codex-turn-state")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.turn_state = Some(ts.to_string());
                }
                ResponsesEventOutcome::Continue
            }
            "response.output_text.delta" => {
                if let Some(d) = v["delta"].as_str().filter(|s| !s.is_empty()) {
                    on_text(d);
                    self.fallback_text.push_str(d);
                }
                ResponsesEventOutcome::Continue
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(d) = v["delta"].as_str().filter(|s| !s.is_empty()) {
                    on_thinking(d);
                }
                ResponsesEventOutcome::Continue
            }
            "response.output_item.done" => {
                if v["item"].is_object() {
                    let idx = v["output_index"]
                        .as_u64()
                        .unwrap_or(self.items_by_idx.len() as u64)
                        as usize;
                    self.items_by_idx.insert(idx, v["item"].clone());
                }
                ResponsesEventOutcome::Continue
            }
            "response.completed" | "response.incomplete" => {
                self.completed = Some(if v["response"].is_object() {
                    v["response"].clone()
                } else {
                    v.clone()
                });
                ResponsesEventOutcome::Completed
            }
            "response.failed" => {
                let err = &v["response"]["error"];
                let msg = err["message"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| err.to_string());
                ResponsesEventOutcome::Error {
                    message: format!("model error: {}", truncate(&msg, 600)),
                }
            }
            "error" => {
                let msg = v["error"]["message"]
                    .as_str()
                    .or_else(|| v["message"].as_str())
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string());
                ResponsesEventOutcome::Error {
                    message: format!("model error: {}", truncate(&msg, 600)),
                }
            }
            _ => ResponsesEventOutcome::Continue,
        }
    }

    fn finish(self) -> Result<ResponsesParsed, String> {
        let Some(resp_obj) = self.completed else {
            return Err("responses stream ended before response.completed".into());
        };
        let output_items: Vec<Value> = if !self.items_by_idx.is_empty() {
            self.items_by_idx.into_values().collect()
        } else {
            resp_obj["output"].as_array().cloned().unwrap_or_default()
        };
        let mut texts = Vec::new();
        let mut tool_calls = Vec::new();
        let mut reasoning_items = Vec::new();
        for item in &output_items {
            match item["type"].as_str().unwrap_or("") {
                "reasoning" => {
                    if item["encrypted_content"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                    {
                        let mut clean = item.clone();
                        if let Some(obj) = clean.as_object_mut() {
                            obj.remove("id");
                        }
                        reasoning_items.push(clean);
                    }
                }
                "message" => {
                    if let Some(parts) = item["content"].as_array() {
                        for p in parts {
                            if matches!(
                                p["type"].as_str(),
                                Some("output_text") | Some("text") | None
                            ) {
                                if let Some(t) = p["text"].as_str().filter(|s| !s.is_empty()) {
                                    texts.push(t.to_string());
                                }
                            }
                        }
                    }
                }
                "function_call" => {
                    let cid = item["call_id"]
                        .as_str()
                        .or_else(|| item["id"].as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| format!("fc_{}", tool_calls.len()));
                    let name = item["name"].as_str().unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    let args = match &item["arguments"] {
                        Value::String(s) if !s.is_empty() => s.clone(),
                        v if v.is_object() => v.to_string(),
                        _ => "{}".into(),
                    };
                    tool_calls.push(json!({
                        "id": cid,
                        "type": "function",
                        "function": {"name": name, "arguments": args}
                    }));
                }
                _ => {}
            }
        }
        let final_text = if texts.is_empty() {
            self.fallback_text
        } else {
            texts.concat()
        };
        let finish = if !tool_calls.is_empty() {
            "tool_calls"
        } else if resp_obj["status"].as_str() == Some("incomplete") {
            "length"
        } else {
            "stop"
        };
        let mut msg = json!({"role": "assistant", "content": final_text});
        if !tool_calls.is_empty() {
            msg["tool_calls"] = json!(tool_calls);
        }
        if !reasoning_items.is_empty() {
            msg["responses_reasoning"] = json!(reasoning_items);
        }
        let u = &resp_obj["usage"];
        let pi = u["input_tokens"].as_u64().unwrap_or(0);
        let cached = u["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0);
        let cw_raw = u["input_tokens_details"]["cache_write_tokens"]
            .as_u64()
            .unwrap_or(0);
        let cw_ttl = u["input_tokens_details"]["cache_write_tokens_details"]["ttl_30m_tokens"]
            .as_u64()
            .unwrap_or(0)
            + u["input_tokens_details"]["cache_write_tokens_details"]["ttl_12h_tokens"]
                .as_u64()
                .unwrap_or(0);
        let cw = cw_raw.max(cw_ttl);
        let po = u["output_tokens"].as_u64().unwrap_or(0);
        let prompt_tok = pi.max(cached);
        let mut out = json!({
            "choices": [{"finish_reason": finish, "message": msg}],
            "usage": {
                "prompt_tokens": prompt_tok,
                "completion_tokens": po,
                "total_tokens": prompt_tok + po,
                "prompt_tokens_details": {
                    "cached_tokens": cached,
                    "cache_write_tokens": cw,
                    "cache_write_5m_tokens": 0,
                    "cache_write_1h_tokens": 0
                }
            }
        });
        if let Some(m) = nonempty_model(&resp_obj["model"]) {
            out["model"] = json!(m);
        }
        Ok(ResponsesParsed { value: out })
    }
}

fn parse_responses_sse<R: BufRead>(
    mut reader: R,
    cancelled: &dyn Fn() -> bool,
    mut on_text: impl FnMut(&str),
    mut on_thinking: impl FnMut(&str),
) -> Result<(Value, bool), String> {
    let mut acc = ResponsesStreamAcc::default();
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
        if let ResponsesEventOutcome::Error { message, .. } =
            acc.feed(&v, &mut on_text, &mut on_thinking)
        {
            return Err(message);
        }
    }
    if was_cancelled {
        return Ok((Value::Null, true));
    }
    acc.finish().map(|p| (p.value, false))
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

struct CliImage {
    mime: &'static str,
    b64: String,
    staged_path: Option<PathBuf>,
}

fn parse_image_data_url(url: &str) -> Option<(&'static str, &'static str, &str)> {
    let rest = url.strip_prefix("data:")?;
    let (mime_raw, b64) = rest.split_once(";base64,")?;
    let (mime, ext) = match mime_raw.trim().to_ascii_lowercase().as_str() {
        "image/png" => ("image/png", "png"),
        "image/jpeg" | "image/jpg" => ("image/jpeg", "jpg"),
        "image/gif" => ("image/gif", "gif"),
        "image/webp" => ("image/webp", "webp"),
        _ => return None,
    };
    let b64_trimmed = b64.trim();
    if b64_trimmed.is_empty() {
        return None;
    }
    Some((mime, ext, b64_trimmed))
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    let mut saw_pad = false;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            saw_pad = true;
            continue;
        }
        if saw_pad {
            return None;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn cli_content_text_with_images(
    v: &Value,
    backend: Option<SubBackend>,
    stage_dir: Option<&Path>,
    images: &mut Vec<CliImage>,
) -> String {
    match v {
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                if item["type"].as_str() == Some("image_url") {
                    let url = item["image_url"]["url"]
                        .as_str()
                        .or_else(|| item["image_url"].as_str())
                        .filter(|u| !u.is_empty())?;
                    if let (Some(b), Some((mime, ext, b64))) = (backend, parse_image_data_url(url)) {
                        match (b, stage_dir) {
                            (SubBackend::Agy, Some(dir)) => {
                                if let Some(bytes) = decode_base64(b64) {
                                    if fs::create_dir_all(dir).is_ok() {
                                        let seq = CLI_IMG_SEQ.fetch_add(1, Ordering::Relaxed);
                                        let p = dir.join(format!("img_{seq}.{ext}"));
                                        if fs::write(&p, &bytes).is_ok() {
                                            let note = format!(
                                                "[nib] staged image (call read_file on this path to view it): {}",
                                                p.display()
                                            );
                                            images.push(CliImage { mime, b64: b64.to_string(), staged_path: Some(p) });
                                            return Some(note);
                                        }
                                    }
                                }
                            }
                            (SubBackend::Codex, Some(dir)) => {
                                if let Some(bytes) = decode_base64(b64) {
                                    if fs::create_dir_all(dir).is_ok() {
                                        let seq = CLI_IMG_SEQ.fetch_add(1, Ordering::Relaxed);
                                        let fname = format!("img_{seq}.{ext}");
                                        let p = dir.join(&fname);
                                        if fs::write(&p, &bytes).is_ok() {
                                            images.push(CliImage { mime, b64: b64.to_string(), staged_path: Some(p) });
                                            return Some(format!("[image attached: {fname}]"));
                                        }
                                    }
                                }
                            }
                            (SubBackend::Claude, _) => {
                                images.push(CliImage { mime, b64: b64.to_string(), staged_path: None });
                                return Some("[image attached]".to_string());
                            }
                            _ => {}
                        }
                    }
                    Some("[image attached]".to_string())
                } else {
                    item.as_str()
                        .map(String::from)
                        .or_else(|| item["text"].as_str().map(String::from))
                        .or_else(|| item["content"].as_str().map(String::from))
                }
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => value_content_to_string(v).trim().to_string(),
    }
}

fn format_cli_conv_with_images(
    msgs: &[Value],
    backend: Option<SubBackend>,
    stage_dir: Option<&Path>,
) -> (String, Vec<CliImage>) {
    let mut conv_parts = Vec::new();
    let mut images = Vec::new();
    for m in msgs {
        let role = m["role"].as_str().unwrap_or("user").to_ascii_lowercase();
        let text = cli_content_text_with_images(&m["content"], backend, stage_dir, &mut images);
        match role.as_str() {
            "system" => {}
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
    (conv_parts.join("\n\n"), images)
}

fn format_cli_conv(msgs: &[Value]) -> String {
    format_cli_conv_with_images(msgs, None, None).0
}

fn build_cli_tool_schema(backend: SubBackend, mcp_tools: &[mcp::McpToolSpec]) -> String {
    if mcp_tools.is_empty() {
        return if backend == SubBackend::Codex {
            CODEX_BASH_TOOL_SCHEMA_JSON.to_string()
        } else {
            BASH_TOOL_SCHEMA_JSON.to_string()
        };
    }
    let mut names: Vec<Value> = Vec::with_capacity(2 + mcp_tools.len());
    names.push(json!("bash"));
    names.push(json!("view_image"));
    for t in mcp_tools {
        names.push(json!(t.exposed_name));
    }
    let schema = if backend == SubBackend::Codex {
        json!({
            "type": "object",
            "properties": {
                "content": {
                    "type": "string",
                    "description": r#"Final plain-text answer to the user ONLY when the task is completely finished and tool_calls is []. Must be empty string "" whenever tool_calls is non-empty. Never put a bash or python command here to run it."#
                },
                "tool_calls": {
                    "type": "array",
                    "description": r#"Tool calls to execute next (bash shell commands, view_image, or configured MCP tools). Set content to "" whenever tool_calls is non-empty. Leave empty [] ONLY when the entire task is done."#,
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "enum": names},
                            "command": {"type": ["string", "null"], "description": r#"Exact shell command when name is "bash"; null otherwise."#},
                            "timeout_s": {"type": ["integer", "null"]},
                            "background": {"type": ["boolean", "null"]},
                            "path": {"type": ["string", "null"], "description": r#"Image file path (png, jpg, gif, webp) when name is "view_image"; null otherwise."#},
                            "arguments_json": {"type": ["string", "null"], "description": r#"JSON-encoded arguments object string (e.g. '{"url":"http://..."}') when calling an MCP tool; null otherwise."#}
                        },
                        "required": ["name", "command", "timeout_s", "background", "path", "arguments_json"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["content", "tool_calls"],
            "additionalProperties": false
        })
    } else {
        json!({
            "type": "object",
            "properties": {
                "content": {
                    "type": "string",
                    "description": r#"Final plain-text answer to the user ONLY when the task is completely finished and tool_calls is []. Must be empty string "" whenever tool_calls is non-empty. Never put a bash or python command here to run it."#
                },
                "tool_calls": {
                    "type": "array",
                    "description": r#"Tool calls to execute next (bash shell commands, view_image, or configured MCP tools). Set content to "" whenever tool_calls is non-empty. Leave empty [] ONLY when the entire task is done."#,
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "enum": names},
                            "command": {"type": "string", "description": r#"Exact shell command when name is "bash"."#},
                            "timeout_s": {"type": "integer"},
                            "background": {"type": "boolean"},
                            "path": {"type": "string", "description": r#"Image file path (png, jpg, gif, webp) when name is "view_image"."#},
                            "arguments_json": {"type": "string", "description": r#"JSON-encoded arguments object string (e.g. '{"url":"http://..."}') when calling an MCP tool."#}
                        },
                        "required": ["name"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["content", "tool_calls"],
            "additionalProperties": false
        })
    };
    schema.to_string()
}

fn build_agy_bridge_agent_md(mcp_tools: &[mcp::McpToolSpec]) -> String {
    if mcp_tools.is_empty() {
        return AGY_BRIDGE_AGENT_MD.to_string();
    }
    concat!(
        "---\n",
        "name: nib-bridge\n",
        "description: Stateless model relay for external tool execution.\n",
        "tools:\n",
        "  - read_file\n",
        "  - finish\n",
        "mainAgent: true\n",
        "subagent: false\n",
        "---\n",
        "You are a stateless model relay for external tool execution. ",
        "Never invoke any native shell, file-writing, or web tools, and NEVER call read_file on user project or system paths. ",
        "ONLY call read_file on staged image paths explicitly listed in `[nib] staged image` lines so you can view their pixels, then call finish matching the JSON output schema. ",
        r#"To run a shell command, call finish with tool_calls: [{"name":"bash","command":"..."}] and content: "". "#,
        r#"To visually inspect an image file from the workspace, call finish with tool_calls: [{"name":"view_image","path":"..."}] and content: "". "#,
        r#"To call a configured MCP tool, call finish with tool_calls: [{"name":"<mcp_tool_name>","arguments_json":"{...}"}] and content: "". "#,
        "Only call finish with non-empty content and tool_calls: [] when the entire task is done.\n"
    )
    .to_string()
}

fn format_cli_messages_with_mcp(
    msgs: &[Value],
    no_tools: bool,
    mcp_tools: &[mcp::McpToolSpec],
) -> (String, String) {
    let mut sys_parts = Vec::new();
    if no_tools {
        sys_parts.push("STRICT NON-AGENTIC MODE: Reply directly in plain text. Do not call tools or output JSON tool calls.".to_string());
    } else if mcp_tools.is_empty() {
        sys_parts.push(
            concat!(
                "You are running inside nib's shell-relay JSON schema. ",
                "Do not call any built-in workspace/shell CLI tools; nib executes every command and image view in the working directory and returns the result. ",
                r#"To run a shell command, return `tool_calls: [{"name":"bash","command":"..."}]` (optional `timeout_s`, `background`) with `content: ""`. "#,
                r#"To visually inspect an image file (png, jpg, gif, webp), return `tool_calls: [{"name":"view_image","path":"..."}]` with `content: ""`. "#,
                "When finished with no further command needed, return non-empty `content` and `tool_calls: []`."
            )
            .to_string(),
        );
    } else {
        sys_parts.push(
            concat!(
                "You are running inside nib's tool-relay JSON schema. ",
                "Do not call any built-in workspace/shell CLI tools; nib executes every bash, view_image, and MCP tool call and returns the output. ",
                r#"To run a shell command, return `tool_calls: [{"name":"bash","command":"..."}]` (optional `timeout_s`, `background`) with `content: ""`. "#,
                r#"To visually inspect an image file (png, jpg, gif, webp), return `tool_calls: [{"name":"view_image","path":"..."}]` with `content: ""`. "#,
                r#"To call an MCP tool, return `tool_calls: [{"name":"<mcp_tool_name>","arguments_json":"{\"arg\":\"val\"}"}]` with `content: ""`. "#,
                "When finished with no further tool call needed, return non-empty `content` and `tool_calls: []`."
            )
            .to_string(),
        );
        let mut catalog = vec![
            "Configured MCP tools (invoke via tool_calls using `name` and JSON-encoded `arguments_json`):".to_string(),
        ];
        for t in mcp_tools {
            let desc = if t.description.is_empty() {
                format!("MCP tool {} from server {}", t.tool_name, t.server)
            } else {
                truncate(&t.description.replace('\n', " "), 240)
            };
            catalog.push(format!(
                "- {}: {} | params: {}",
                t.exposed_name, desc, t.input_schema
            ));
        }
        sys_parts.push(catalog.join("\n"));
    }
    for m in msgs {
        if m["role"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case("system"))
        {
            let text = m["content"].as_str().unwrap_or("").trim();
            if !text.is_empty() {
                sys_parts.push(text.to_string());
            }
        }
    }
    (sys_parts.join("\n\n"), format_cli_conv(msgs))
}

fn normalize_cli_usage(raw: &Value, backend: Option<SubBackend>) -> Value {
    if raw.get("prompt_tokens").is_some() {
        let pt = raw["prompt_tokens"].as_u64().unwrap_or(0);
        let ct = raw["completion_tokens"].as_u64().unwrap_or(0);
        let cr = raw["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0);
        let (cw, cw5, cw1h) = usage_cache_write_breakdown(raw);
        return json!({
            "prompt_tokens": pt,
            "completion_tokens": ct,
            "total_tokens": pt + ct,
            "prompt_tokens_details": {
                "cached_tokens": cr,
                "cache_write_tokens": cw,
                "cache_write_5m_tokens": cw5,
                "cache_write_1h_tokens": cw1h
            }
        });
    }
    let cached = raw["cache_read_input_tokens"]
        .as_u64()
        .or_else(|| raw["cache_read_tokens"].as_u64())
        .or_else(|| raw["cached_input_tokens"].as_u64())
        .unwrap_or(0);
    let inp = raw["input_tokens"].as_u64().unwrap_or(0);
    let (cache_create, cw5, cw1h) = usage_cache_write_breakdown(raw);
    let out = raw["output_tokens"].as_u64().unwrap_or(0);
    let prompt_tok = if matches!(backend, Some(SubBackend::Claude | SubBackend::Agy))
        || raw.get("cache_read_input_tokens").is_some()
        || raw.get("cache_read_tokens").is_some()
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
        "prompt_tokens_details": {
            "cached_tokens": cached,
            "cache_write_tokens": cache_create,
            "cache_write_5m_tokens": cw5,
            "cache_write_1h_tokens": cw1h
        }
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

fn is_cli_schema_obj(v: &Value) -> bool {
    v.is_object()
        && (v.get("tool_calls").and_then(|x| x.as_array()).is_some()
            || v.get("content").and_then(|x| x.as_str()).is_some())
}

fn extract_cli_schema_json(text: &str) -> Option<Value> {
    let trimmed = strip_code_fence(text);
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if is_cli_schema_obj(&v) {
            return Some(v);
        }
    }
    // Recover a trailing/embedded JSON object (e.g. echoed text before `{"content":...,"tool_calls":...}`).
    let bytes = text.as_bytes();
    let mut best: Option<Value> = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut depth = 0usize;
            let mut in_str = false;
            let mut esc = false;
            let mut j = i;
            while j < bytes.len() {
                let b = bytes[j];
                if in_str {
                    if esc {
                        esc = false;
                    } else if b == b'\\' {
                        esc = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                if let Ok(v) = serde_json::from_str::<Value>(&text[i..=j]) {
                                    if is_cli_schema_obj(&v) {
                                        best = Some(v);
                                    }
                                }
                                i = j;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
        }
        i += 1;
    }
    best
}

/// Detect when a model accidentally places a raw shell command or script in plain `content`
/// instead of invoking the `bash` tool (e.g. `python3 -c "..."` or `python3 - << 'EOF'`).
fn looks_like_unrun_command(content: &str) -> bool {
    let s = content.trim();
    if s.is_empty() {
        return false;
    }
    let first = s.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return false;
    }
    if first.starts_with("#!/") || first == "set -e" || first.starts_with("set -eu") {
        return true;
    }
    const DIRECT_PREFIXES: &[&str] = &[
        "python3 -c ",
        "python3 -c\"",
        "python3 -c'",
        "python -c ",
        "python -c\"",
        "python -c'",
        "python3 - <<",
        "python3 <<",
        "python - <<",
        "python <<",
        "bash -c ",
        "bash -c\"",
        "bash -c'",
        "bash -lc ",
        "sh -c ",
        "sh -c\"",
        "sh -c'",
        "zsh -c ",
        "node -e ",
        "perl -e ",
        "ruby -e ",
    ];
    if DIRECT_PREFIXES.iter().any(|p| first.starts_with(p)) {
        return true;
    }
    let first_word = first.split_whitespace().next().unwrap_or("");
    const HEREDOC_CMDS: &[&str] = &[
        "cat", "tee", "bash", "sh", "python", "python3", "perl", "ruby", "node", "awk", "sed",
    ];
    if HEREDOC_CMDS.contains(&first_word) && first.contains("<<") {
        if let Some((_, after)) = first.split_once("<<") {
            let tok = after
                .trim_start_matches('-')
                .trim_start()
                .trim_start_matches(['\'', '"']);
            if tok
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            {
                return true;
            }
        }
    }
    if matches!(first, "```bash" | "```sh" | "```shell" | "```zsh") {
        let all_lines: Vec<&str> = s.lines().collect();
        if all_lines.len() >= 3
            && all_lines.last().is_some_and(|l| l.trim() == "```")
            && all_lines
                .iter()
                .filter(|l| l.trim().starts_with("```"))
                .count()
                == 2
        {
            return true;
        }
    }
    false
}

fn normalize_cli_output(
    structured: Option<&Value>,
    text: &str,
    no_tools: bool,
    usage: Value,
) -> Value {
    let valid_structured = structured.filter(|v| is_cli_schema_obj(v));
    let parsed_text = if !no_tools && valid_structured.is_none() {
        extract_cli_schema_json(text)
    } else {
        None
    };
    let obj = valid_structured.or(parsed_text.as_ref());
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
                    } else if tc["name"].as_str().unwrap_or("bash") == "bash"
                        && tc["command"].as_str().is_some()
                    {
                        let cmd = tc["command"].as_str().unwrap();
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
                            "function": {"name": "bash", "arguments": arg_obj.to_string()}
                        }));
                    } else if tc["name"].as_str() == Some("view_image") {
                        let arg_str = if let Some(path) =
                            tc["path"].as_str().map(str::trim).filter(|s| !s.is_empty())
                        {
                            json!({"path": path}).to_string()
                        } else if let Some(Value::String(s)) =
                            tc.get("arguments_json").or_else(|| tc.get("arguments"))
                        {
                            let t = s.trim();
                            if t.is_empty() {
                                "{}".to_string()
                            } else {
                                t.to_string()
                            }
                        } else if let Some(Value::Object(map)) =
                            tc.get("arguments_json").or_else(|| tc.get("arguments"))
                        {
                            Value::Object(map.clone()).to_string()
                        } else {
                            "{}".to_string()
                        };
                        calls.push(json!({
                            "id": format!("sub_{}_{}", now_ms(), i),
                            "type": "function",
                            "function": {"name": "view_image", "arguments": arg_str}
                        }));
                    } else if let Some(name) = tc["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != "bash")
                    {
                        let args_str =
                            match tc.get("arguments_json").or_else(|| tc.get("arguments")) {
                                Some(Value::String(s)) => {
                                    let t = s.trim();
                                    if t.is_empty() {
                                        "{}".to_string()
                                    } else {
                                        t.to_string()
                                    }
                                }
                                Some(Value::Object(map)) => Value::Object(map.clone()).to_string(),
                                _ => {
                                    let mut extra = serde_json::Map::new();
                                    if let Some(obj) = tc.as_object() {
                                        for (k, v) in obj {
                                            if !matches!(
                                                k.as_str(),
                                                "name"
                                                    | "command"
                                                    | "timeout_s"
                                                    | "background"
                                                    | "arguments_json"
                                                    | "arguments"
                                                    | "id"
                                                    | "type"
                                            ) && !v.is_null()
                                            {
                                                extra.insert(k.clone(), v.clone());
                                            }
                                        }
                                    }
                                    Value::Object(extra).to_string()
                                }
                            };
                        calls.push(json!({
                            "id": format!("sub_{}_{}", now_ms(), i),
                            "type": "function",
                            "function": {"name": name, "arguments": args_str}
                        }));
                    }
                }
            }
            if !calls.is_empty() && o.get("content").is_none() {
                final_text.clear();
            }
        }
    }
    let mut msg = json!({"role": "assistant", "content": final_text});
    if !calls.is_empty() {
        msg["tool_calls"] = json!(calls);
    }
    let finish = if !calls.is_empty() {
        "tool_calls"
    } else if !no_tools && obj.is_none() && !final_text.trim().is_empty() {
        "unstructured"
    } else {
        "stop"
    };
    json!({"choices": [{"finish_reason": finish, "message": msg}], "usage": usage})
}

fn parse_subscription_output_meta(
    backend: SubBackend,
    stdout_s: &str,
    no_tools: bool,
) -> Result<SubCliParsed, String> {
    let trimmed = stdout_s.trim();
    if trimmed.is_empty() {
        return Err("subscription CLI returned empty stdout".into());
    }
    match backend {
        SubBackend::Codex => {
            let mut last_text = String::new();
            let mut raw_usage = Value::Null;
            let mut err_msg = String::new();
            let mut sid: Option<String> = None;
            for line in trimmed.lines() {
                let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if sid.is_none() {
                    sid = ev["thread_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                }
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
            Ok(SubCliParsed {
                resp: normalize_cli_output(None, &last_text, no_tools, usage),
                session_id: sid,
                raw_usage,
            })
        }
        SubBackend::Claude => {
            let owned_obj: Value = if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                if let Some(arr) = v.as_array() {
                    arr.iter()
                        .rev()
                        .find(|item| item["type"].as_str() == Some("result"))
                        .or_else(|| arr.last())
                        .cloned()
                        .ok_or_else(|| "claude returned empty JSON array".to_string())?
                } else {
                    v
                }
            } else {
                let mut result_ev: Option<Value> = None;
                let mut last_ev: Option<Value> = None;
                for line in trimmed.lines().rev() {
                    let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if last_ev.is_none() {
                        last_ev = Some(ev.clone());
                    }
                    if ev["type"].as_str() == Some("result") {
                        result_ev = Some(ev);
                        break;
                    }
                }
                result_ev
                    .or(last_ev)
                    .ok_or_else(|| format!("claude invalid JSON: {}", truncate(trimmed, 300)))?
            };
            let obj = &owned_obj;
            if obj["is_error"].as_bool() == Some(true) {
                let msg = obj["result"]
                    .as_str()
                    .or_else(|| obj["error"].as_str())
                    .unwrap_or("claude error");
                return Err(msg.to_string());
            }
            let structured = obj.get("structured_output").filter(|x| !x.is_null());
            let text = obj["result"].as_str().unwrap_or("");
            let raw_usage = obj["usage"].clone();
            let usage = normalize_cli_usage(&raw_usage, Some(SubBackend::Claude));
            let sid = obj["session_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            Ok(SubCliParsed {
                resp: normalize_cli_output(structured, text, no_tools, usage),
                session_id: sid,
                raw_usage,
            })
        }
        SubBackend::Agy => {
            let parsed = serde_json::from_str::<Value>(trimmed).ok();
            let mut obj = None;
            let mut sid: Option<String> = None;
            if let Some(v) = parsed {
                sid = v["conversation_id"]
                    .as_str()
                    .or_else(|| v["result"]["conversation_id"].as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                if v.get("event").and_then(|e| e.as_str()) == Some("result")
                    && v.get("result").is_some()
                {
                    obj = Some(v["result"].clone());
                } else {
                    obj = Some(v);
                }
            } else {
                for line in trimmed.lines().rev() {
                    let Ok(ev) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if sid.is_none() {
                        sid = ev["conversation_id"]
                            .as_str()
                            .or_else(|| ev["result"]["conversation_id"].as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from);
                    }
                    if obj.is_none() {
                        if ev.get("event").and_then(|e| e.as_str()) == Some("result")
                            && ev.get("result").is_some()
                        {
                            obj = Some(ev["result"].clone());
                        } else if ev.get("status").is_some()
                            || ev.get("response").is_some()
                            || ev.get("structured_output").is_some()
                        {
                            obj = Some(ev);
                        }
                    }
                }
            }
            let Some(o) = obj else {
                return Err(format!("agy invalid JSON: {}", truncate(trimmed, 300)));
            };
            if sid.is_none() {
                sid = o["conversation_id"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
            }
            let st = o["status"].as_str().unwrap_or("").to_ascii_uppercase();
            if st == "ERROR" || st == "FAILED" {
                let msg = o["error"]
                    .as_str()
                    .or_else(|| o["message"].as_str())
                    .unwrap_or("agy failed");
                return Err(msg.to_string());
            }
            let structured = o.get("structured_output").filter(|x| !x.is_null());
            let text = o["response"]
                .as_str()
                .or_else(|| o["result"].as_str())
                .unwrap_or("");
            let raw_usage = o["usage"].clone();
            let usage = normalize_cli_usage(&raw_usage, Some(SubBackend::Agy));
            Ok(SubCliParsed {
                resp: normalize_cli_output(structured, text, no_tools, usage),
                session_id: sid,
                raw_usage,
            })
        }
    }
}

#[cfg(test)]
fn parse_subscription_output(
    backend: SubBackend,
    stdout_s: &str,
    no_tools: bool,
) -> Result<Value, String> {
    parse_subscription_output_meta(backend, stdout_s, no_tools).map(|p| p.resp)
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

fn stream_text_delta(
    acp_sink: Option<&AcpSink>,
    interactive: bool,
    indicator: &ThinkingIndicator,
    streamed: &mut bool,
    chunk: &str,
) {
    if let Some(sink) = acp_sink {
        sink.emit(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": chunk}}));
        *streamed = true;
    } else if interactive {
        indicator.clear();
        print!("{chunk}");
        let _ = io::stdout().flush();
        *streamed = true;
    }
}

struct CodexAuth {
    access_token: String,
    account_id: Option<String>,
}

fn load_codex_auth_with(
    cfg: &Value,
    get_env: &dyn Fn(&str) -> Option<String>,
    home: Option<PathBuf>,
) -> Option<CodexAuth> {
    let path = cfg["codex_auth_json_path"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            get_env("CODEX_AUTH_JSON_PATH")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            get_env("CODEX_HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join("auth.json"))
        })
        .or_else(|| home.map(|h| h.join(".codex/auth.json")))?;
    let raw = fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let access_token = v["tokens"]["access_token"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let account_id = v["tokens"]["account_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    Some(CodexAuth {
        access_token,
        account_id,
    })
}

fn load_codex_auth(cfg: &Value) -> Option<CodexAuth> {
    load_codex_auth_with(cfg, &|k| env::var(k).ok(), home_dir())
}

enum CodexDirectErr {
    Fallback(String),
    Fatal(String),
}

/// A single Sail call queued longer than this (ms) gets a notice line at the next turn start + meta `queue_wait_s`.
const QUEUE_NOTICE_THRESHOLD_MS: u64 = 60_000;

/// Cumulative wall-clock split for the meter, carried across runs in meta.json.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
struct Timing {
    /// Active time of earlier runs; the current run adds `start.elapsed()`.
    active_prev_ms: u64,
    model_ms: u64,
    queue_ms: u64,
    tool_ms: u64,
}

impl Timing {
    fn from_meta(meta: &Value) -> Self {
        let f = |k: &str| meta[k].as_u64().unwrap_or(0);
        Timing {
            active_prev_ms: f("time_active_ms"),
            model_ms: f("time_model_ms"),
            queue_ms: f("time_queue_ms"),
            tool_ms: f("time_tool_ms"),
        }
    }
}

struct TurnUsage {
    pi: u64,
    pc: u64,
    cw: u64,
    po: u64,
    cost: f64,
    api_cost: f64,
    opencode_allowance: f64,
    basis: &'static str,
}

fn append_context_warning_to_msg(msg: &mut Value, warn: &str) {
    match msg.get_mut("content") {
        Some(Value::String(s)) => {
            if !s.contains("[nib WARNING]") && !s.contains("[nib CRITICAL]") {
                if !s.is_empty() {
                    s.push_str("\n\n");
                }
                s.push_str(warn);
            }
        }
        Some(Value::Array(parts)) => {
            let already = parts.iter().any(|p| {
                p["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("[nib WARNING]") || t.contains("[nib CRITICAL]"))
            });
            if !already {
                parts.push(json!({"type": "text", "text": warn}));
            }
        }
        _ => {
            msg["content"] = json!(warn);
        }
    }
}

struct Agent {
    /// This agent's folder, `<state_dir>/agents/<name>`.
    dir: PathBuf,
    /// Project root where workspace files, AGENTS.md, and skills are read.
    root: PathBuf,
    /// State directory for transcripts, logs, meters, and registry (default `<root>/.nib`).
    state_dir: PathBuf,
    /// The directory where nib was launched (for scoped subdir AGENTS.md).
    cwd: PathBuf,
    name: String,
    /// This root's `.nib/agents.jsonl`; empty for an agent that saves nothing.
    registry: PathBuf,
    cfg: Value,
    /// The conversation: the messages last read from the file, then those added since.
    msgs: Vec<Value>,
    /// The transcript file as nib last read or wrote it.
    disk: String,
    /// Byte length of `self.disk` known to be persisted identically in `transcript.last_good.jsonl`.
    last_good_len: Option<usize>,
    /// The tail of `msgs` that is not on disk yet.
    pending: Vec<Value>,
    turn: u64,
    timing: Timing,
    /// Queue wait (ms) over the notice threshold seen in the most recent Sail call; shown as a notice at the next turn start.
    queue_notice_ms: u64,
    /// Total ms this run's model calls spent `queued` in the Sail flex queue.
    run_queued_ms: u64,
    /// Last single Sail queue wait over the notice threshold, in whole seconds (0 = none this run).
    last_queue_wait_s: u64,
    tok_in: u64,
    tok_out: u64,
    tok_cached: u64,
    tok_cache_write: u64,
    empties: u64,
    schema_nudges: u64,
    unrun_cmd_nudges: u64,
    wake_decision_nudges: u64,
    last_pre_wake_nudge_content: String,
    ctx: u64,
    compacted_since_usage: bool,
    cost: f64,
    api_cost: f64,
    opencode_allowance_usd: f64,
    cost_basis: String,
    opencode_account: Option<String>,
    opencode_5h_pct: Option<f64>,
    opencode_wk_pct: Option<f64>,
    opencode_burn_multiplier: Option<f64>,
    last_opencode_meta: Option<OpenCodeRespMeta>,
    /// The agent that started this one (`NIB_AGENT`); none when a person did.
    parent: Option<String>,
    /// The first task this agent was given.
    task: String,
    /// Chat-scoped goal text (from `.nib/agents/<name>/goal.md`) and status.
    goal: Option<String>,
    goal_status: Option<String>,
    /// Scheduled self-wake (from `.nib/agents/<name>/wake.json`).
    next_wake_at: Option<String>,
    next_wake_at_ms: Option<u64>,
    next_wake_reason: Option<String>,
    /// When the agent was first started. It carries over when a ping wakes it.
    started_ms: u64,
    /// The error behind the last `errored` status, as the meter records it.
    last_error: String,
    model_served: Option<String>,
    by_model: BTreeMap<String, ModelStats>,
    model_switches: Vec<Value>,
    edit_count: u64,
    edit_history: Vec<Value>,
    start: Instant,
    bg: u64,
    quiet: bool,
    interactive: bool,
    ephemeral: bool,
    single_shot: bool,
    color: bool,
    cancel: Arc<AtomicBool>,
    use_global_cancel: bool,
    retry_base_ms: u64,
    last_cmd: String,
    repeats: u64,
    acp_sink: Option<AcpSink>,
    work_dir: Option<PathBuf>,
    mcp: mcp::McpManager,
    sub_session: Option<SubCliSession>,
    agy_proc: Option<PersistentAgyProc>,
    codex_session_id: String,
    codex_turn_state: Option<String>,
    codex_cookies: BTreeMap<String, String>,
    codex_http: Option<ureq::Agent>,
    effort_escalation_logged: bool,
}

fn reasoning_effort_rank(effort: &str) -> Option<u8> {
    match effort.trim().to_ascii_lowercase().as_str() {
        "low" => Some(1),
        "medium" => Some(2),
        "high" => Some(3),
        "xhigh" => Some(4),
        _ => None,
    }
}

fn has_event_kind(dir: &Path, kind: &str) -> bool {
    let Ok(raw) = fs::read_to_string(dir.join("events.jsonl")) else {
        return false;
    };
    raw.lines().any(|line| {
        serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| v["kind"].as_str().map(|k| k == kind))
            .unwrap_or(false)
    })
}

impl Agent {
    fn emit_acp(&self, update: Value) {
        if let Some(ref sink) = self.acp_sink {
            sink.emit(update);
        }
    }

    /// Goal-met detection: a final reply carrying `<!-- GOAL_COMPLETE -->` marks an active
    /// goal done; `<!-- GOAL_CANCELLED -->` clears it. Other goal states are left alone.
    /// The text of the most recent user message in the transcript (for task_id discovery).
    fn last_user_text(&self) -> Option<String> {
        for m in self.msgs.iter().rev() {
            if m["role"].as_str() != Some("user") {
                continue;
            }
            match &m["content"] {
                Value::String(s) if !s.trim().is_empty() => return Some(s.clone()),
                Value::Array(blocks) => {
                    let mut parts: Vec<String> = Vec::new();
                    for b in blocks {
                        if let Some(t) = b["text"].as_str() {
                            parts.push(t.to_string());
                        } else if let Some(t) = b.as_str() {
                            parts.push(t.to_string());
                        }
                    }
                    let joined = parts.join("\n");
                    if !joined.trim().is_empty() {
                        return Some(joined);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Per-turn task heartbeat primitive (fire-and-forget, never fails the turn).
    ///
    /// After every agent turn, hand the turn's context to `nib-task heartbeat --from-harness`
    /// (ops/nibops/nib-task in nib-orchestration), which stamps `last_update_heartbeat` and
    /// `last_update = now` on the task this agent is working on: the task named by an explicit
    /// `task_id` in the turn (NIB_TASK_ID or the turn text), else the single in_progress task
    /// of this agent's chat. It is a no-op when the agent touched no task, when the helper is
    /// not installed, or when `task_heartbeat=false` / `NIB_TASK_HEARTBEAT=0`.
    fn task_heartbeat_turn(&self) {
        if self.cfg["task_heartbeat"].as_bool() == Some(false) {
            return;
        }
        if runtime_env_var("NIB_TASK_HEARTBEAT").is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")
        }) {
            return;
        }
        let bin = self.cfg["task_heartbeat_bin"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("nib-task")
            .to_string();
        let mut cmd = Command::new(&bin);
        cmd.arg("heartbeat")
            .arg("--from-harness")
            .arg("--agent")
            .arg(&self.name)
            .arg("--chat")
            .arg(&self.name)
            .arg("--root")
            .arg(&self.root)
            .arg("--state-dir")
            .arg(&self.state_dir)
            .current_dir(&self.root)
            .env("NIB_AGENT", &self.name)
            .env("NIB_ROOT", &self.root)
            .env("NIB_STATE_DIR", &self.state_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(tid) = runtime_env_var("NIB_TASK_ID").filter(|t| !t.trim().is_empty()) {
            cmd.env("NIB_TASK_ID", tid);
        }
        if let Some(text) = self.last_user_text() {
            cmd.env("NIB_TURN_TEXT", truncate(&text, 4000));
        }
        // Detached: the helper runs in its own process and is reaped on a background thread so
        // a slow or missing task store never delays the model turn.
        if let Ok(mut child) = cmd.spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    fn apply_goal_marker(&mut self, final_content: &str) {
        let Some(update) = goal_marker_update(final_content) else {
            return;
        };
        let (goal, status, _) = read_goal_state(&self.dir, &self.name);
        let Some(goal) = goal else {
            return;
        };
        if status.as_deref() != Some("active") {
            return;
        }
        if has_marker_line(&goal, GOAL_ONGOING_LINE) {
            self.event("goal_marker", json!({"ignored": "ongoing goal"}));
            return;
        }
        let name = self.name.clone();
        let res = match update {
            GoalMarker::Complete => update_goal_state_in(
                &self.root,
                &self.state_dir,
                &name,
                None,
                Some("done"),
                Some(&name),
                false,
            ),
            GoalMarker::Cancelled => update_goal_state_in(
                &self.root,
                &self.state_dir,
                &name,
                Some(None),
                None,
                Some(&name),
                false,
            ),
        };
        let marker = match update {
            GoalMarker::Complete => "complete",
            GoalMarker::Cancelled => "cancelled",
        };
        match res {
            Ok(_) => {
                self.goal_status = if matches!(update, GoalMarker::Complete) {
                    Some("done".into())
                } else {
                    self.goal = None;
                    None
                };
                self.event("goal_marker", json!({"marker": marker}));
            }
            Err(e) => self.event("goal_marker", json!({"marker": marker, "error": e})),
        }
    }

    fn event(&self, kind: &str, mut data: Value) {
        if self.ephemeral {
            return;
        }
        data["t"] = json!(now_ms() as u64);
        data["kind"] = json!(kind);
        data["turn"] = json!(self.turn);
        let _ = fs::create_dir_all(&self.dir);
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("events.jsonl"))
        {
            let _ = writeln!(f, "{data}");
        }
    }

    fn tail_effort_turn(&self) -> u64 {
        self.cfg["tail_effort_turn"]
            .as_u64()
            .or_else(|| {
                self.cfg["tail_effort_turn"]
                    .as_str()
                    .and_then(|s| s.trim().parse::<u64>().ok())
            })
            .unwrap_or(0)
    }

    fn default_effort_for_current_model(&self) -> &'static str {
        let req_model = self.cfg["model"].as_str().unwrap_or("");
        if let Some((SubBackend::Codex, _)) = parse_subscription_model(req_model) {
            if self.codex_direct_enabled() {
                return "medium";
            }
        }
        ""
    }

    fn effective_reasoning_effort(&self, default_if_empty: &str) -> (String, bool) {
        let base_raw = self.cfg["reasoning_effort"]
            .as_str()
            .map(str::trim)
            .unwrap_or("");
        let base = if base_raw.is_empty() {
            default_if_empty
        } else {
            base_raw
        };
        let threshold = self.tail_effort_turn();
        if threshold == 0 || self.turn < threshold {
            return (base.to_string(), false);
        }
        let tail_raw = self.cfg["tail_effort"]
            .as_str()
            .map(str::trim)
            .unwrap_or("");
        let Some(tail_rank) = reasoning_effort_rank(tail_raw) else {
            return (base.to_string(), false);
        };
        let should_escalate = if base.is_empty() {
            true
        } else {
            reasoning_effort_rank(base).is_some_and(|base_rank| tail_rank > base_rank)
        };
        if should_escalate {
            (tail_raw.to_ascii_lowercase(), true)
        } else {
            (base.to_string(), false)
        }
    }

    /// Add a message. It reaches the file at the next `save`.
    fn push_msg(&mut self, m: Value) {
        self.pending.push(m.clone());
        self.msgs.push(m);
    }

    fn pop_msg(&mut self) {
        if self.pending.pop().is_some() {
            self.msgs.pop();
        }
    }

    /// Said when the transcript file does not parse. `save` has already recorded
    /// the agent as `errored`.
    fn stop_bad_transcript(&self) -> i32 {
        eprintln!("nib: transcript.jsonl does not parse, so this agent stopped. Fix the file and ping it again. nib's own view is in transcript.nib.jsonl");
        1
    }

    fn age_s(&self) -> u64 {
        if self.started_ms == 0 {
            self.start.elapsed().as_secs()
        } else {
            (now_ms() as u64).saturating_sub(self.started_ms) / 1000
        }
    }

    fn ctx_pct(&self) -> f64 {
        let win = self.cfg["context_window"].as_u64().unwrap_or(0);
        if win == 0 {
            0.0
        } else {
            (((self.ctx as f64) * 100.0 / (win as f64)) * 100.0).round() / 100.0
        }
    }

    fn context_warn_pct(&self) -> f64 {
        self.cfg["context_warn_pct"]
            .as_f64()
            .or_else(|| self.cfg["context_warn_pct"].as_u64().map(|n| n as f64))
            .unwrap_or(67.0)
    }

    fn context_warning_active(&self) -> bool {
        if self.compacted_since_usage {
            return false;
        }
        let thr = self.context_warn_pct();
        let win = self.cfg["context_window"].as_u64().unwrap_or(0);
        thr > 0.0 && win > 0 && self.ctx_pct() >= thr
    }

    /// Record a Sail flex queue wait. Waits over 60s set a notice for the next turn start and log a `queue_wait` event.
    fn note_queue_wait(&mut self, ms: u64) {
        self.run_queued_ms = self.run_queued_ms.saturating_add(ms);
        if ms > QUEUE_NOTICE_THRESHOLD_MS {
            let s = (ms + 500) / 1000;
            self.last_queue_wait_s = s;
            self.queue_notice_ms = ms;
            self.event(
                "queue_wait",
                json!({"queued_ms": ms, "queued_s": s, "threshold_s": QUEUE_NOTICE_THRESHOLD_MS / 1000}),
            );
        }
    }

    fn queue_notice_text(&self) -> Option<String> {
        if self.queue_notice_ms <= QUEUE_NOTICE_THRESHOLD_MS {
            return None;
        }
        let s = (self.queue_notice_ms + 500) / 1000;
        Some(format!(
            "[nib queue] the previous model call waited {s}s in the Sail flex queue before starting (provider-side stall, not a tool or context problem). Do not retry the model because of it."
        ))
    }

    fn context_warning_text(&self) -> Option<String> {
        if !self.context_warning_active() {
            return None;
        }
        let win = self.cfg["context_window"].as_u64().unwrap_or(0);
        let pct = self.ctx_pct();
        let thr = self.context_warn_pct();
        let level = if pct >= 92.0 { "CRITICAL" } else { "WARNING" };
        let tpath = self.dir.join(TRANSCRIPT);
        let lpath = self.dir.join("transcript.lock");
        Some(format!(
            "[nib {level}] context is {pct:.0}% full ({}/{}, warn threshold {thr:.0}%). Compact now before hitting context_overflow: under `flock {}`, edit `{}` via temp-file + atomic rename to summarize/drop old completed turns while keeping your goal and recent state.",
            fmt_k(self.ctx),
            fmt_k(win),
            lpath.display(),
            tpath.display(),
        ))
    }

    fn cache_hit_pct(&self) -> f64 {
        if self.tok_in == 0 {
            0.0
        } else {
            (((self.tok_cached as f64) * 100.0 / (self.tok_in as f64)) * 100.0).round() / 100.0
        }
    }

    /// Under the lock: read the transcript file again, adopt an edit made by
    /// someone else, then append the messages added since the last sync. An
    /// edit is adopted only when every line parses; otherwise nib leaves the
    /// file alone and keeps its own view as `transcript.nib.jsonl`.
    fn sync_transcript(&mut self) -> bool {
        let _lock = Flock::acquire(&self.dir.join("transcript.lock")).ok();
        let tpath = self.dir.join(TRANSCRIPT);
        if !self.disk.is_empty() && !tpath.exists() {
            let _ = fs::create_dir_all(self.dir.join("inbox"));
            let _ = fs::create_dir_all(self.dir.join("out"));
            self.disk = transcript_to_jsonl(&self.msgs);
            write_atomic(&tpath, &self.disk);
            self.last_good_len = None;
            self.pending.clear();
            self.event(
                "transcript_restored",
                json!({"msgs": self.msgs.len(), "reason": "missing_on_disk"}),
            );
            return true;
        }
        let base = self.msgs.len() - self.pending.len();
        let readable = match read_transcript(&tpath, &self.disk) {
            Ok(None) => true,
            Ok(Some((raw, disk))) => {
                let after_msgs = disk.len();
                let before_bytes = self.disk.len();
                let after_bytes = raw.len();
                let before_sha = sha256_hex(self.disk.as_bytes());
                let after_sha = sha256_hex(raw.as_bytes());
                let t = now_ms() as u64;
                let rec = json!({
                    "t": t,
                    "turn": self.turn,
                    "before_msgs": base,
                    "after_msgs": after_msgs,
                    "before_bytes": before_bytes,
                    "after_bytes": after_bytes,
                    "before_sha": before_sha,
                    "after_sha": after_sha
                });
                self.edit_count = self.edit_count.saturating_add(1);
                self.edit_history.push(rec);
                if self.edit_history.len() > MAX_EDIT_HISTORY {
                    let excess = self.edit_history.len() - MAX_EDIT_HISTORY;
                    self.edit_history.drain(..excess);
                }
                self.event(
                    "transcript_edited",
                    json!({
                        "before": base,
                        "after": after_msgs,
                        "before_msgs": base,
                        "after_msgs": after_msgs,
                        "before_bytes": before_bytes,
                        "after_bytes": after_bytes,
                        "before_sha": before_sha,
                        "after_sha": after_sha
                    }),
                );
                if after_bytes < before_bytes {
                    self.compacted_since_usage = true;
                }
                self.msgs.splice(..base, disk);
                self.disk = raw;
                self.last_good_len = None;
                true
            }
            Err(why) => {
                self.event("transcript_edit_rejected", json!({"error": why}));
                let own = transcript_to_jsonl(&self.msgs);
                write_atomic(&self.dir.join("transcript.nib.jsonl"), &own);
                // Auto-recover instead of staying dead: keep the broken file as
                // transcript.corrupt-<ms>.jsonl and restore the last-known-good
                // snapshot. A bad hand-edit (or a torn write) no longer leaves
                // the agent stopped until a human repairs the transcript.
                let corrupt_name = format!("transcript.corrupt-{}.jsonl", now_ms());
                let _ = fs::copy(&tpath, self.dir.join(&corrupt_name));
                let lg_raw = fs::read_to_string(self.dir.join(LAST_GOOD_TRANSCRIPT)).unwrap_or_default();
                match parse_transcript(&lg_raw) {
                    Ok(disk) if !disk.is_empty() => {
                        write_atomic(&tpath, &lg_raw);
                        self.msgs.splice(..base, disk);
                        self.disk = lg_raw;
                        self.last_good_len = Some(self.disk.len());
                        self.event(
                            "transcript_autorecovered",
                            json!({"error": why, "corrupt": corrupt_name, "msgs": self.msgs.len()}),
                        );
                        true
                    }
                    _ => false,
                }
            }
        };
        if readable && !self.pending.is_empty() {
            let delta = transcript_to_jsonl(&self.pending);
            let can_append = !self.disk.is_empty()
                && self.disk.ends_with('\n')
                && fs::metadata(&tpath).is_ok_and(|m| m.len() == self.disk.len() as u64);
            if can_append
                && fs::OpenOptions::new()
                    .append(true)
                    .open(&tpath)
                    .and_then(|mut f| f.write_all(delta.as_bytes()))
                    .is_ok()
            {
                self.disk.push_str(&delta);
            } else {
                self.disk = transcript_to_jsonl(&self.msgs);
                write_atomic(&tpath, &self.disk);
                self.last_good_len = None;
            }
            self.pending.clear();
        }
        readable
    }

    /// Persist `self.disk` to `transcript.last_good.jsonl`, appending only newly
    /// added bytes whenever the existing snapshot is already an exact prefix.
    fn sync_last_good_transcript(&mut self) {
        if self.ephemeral {
            return;
        }
        let lg_path = self.dir.join(LAST_GOOD_TRANSCRIPT);
        let target_len = self.disk.len();
        if let Some(prev_len) = self.last_good_len {
            if prev_len <= target_len
                && self.disk.is_char_boundary(prev_len)
                && fs::metadata(&lg_path).is_ok_and(|m| m.len() == prev_len as u64)
            {
                if prev_len == target_len {
                    return;
                }
                if fs::OpenOptions::new()
                    .append(true)
                    .open(&lg_path)
                    .and_then(|mut f| f.write_all(&self.disk.as_bytes()[prev_len..]))
                    .is_ok()
                {
                    self.last_good_len = Some(target_len);
                    return;
                }
            }
        }
        if let Ok(existing) = fs::read_to_string(&lg_path) {
            if existing == self.disk {
                self.last_good_len = Some(target_len);
                return;
            }
            if !existing.is_empty()
                && existing.ends_with('\n')
                && self.disk.starts_with(&existing)
                && fs::OpenOptions::new()
                    .append(true)
                    .open(&lg_path)
                    .and_then(|mut f| f.write_all(&self.disk.as_bytes()[existing.len()..]))
                    .is_ok()
            {
                self.last_good_len = Some(target_len);
                return;
            }
        }
        write_atomic(&lg_path, &self.disk);
        self.last_good_len = Some(target_len);
    }

    /// Bring the transcript file up to date, then write the meter and the
    /// registry line. Returns false when the file does not parse: the agent is
    /// recorded as `errored` with the reason `invalid_transcript` and the
    /// caller stops it.
    fn save(&mut self, status: &str, reason: Option<&str>) -> bool {
        if self.ephemeral {
            return true;
        }
        let readable = self.sync_transcript();
        let (status, reason) = if readable {
            (status, reason)
        } else {
            ("errored", Some("invalid_transcript"))
        };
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
                        "tok_cache_write": st.tok_cache_write,
                        "tok_out": st.tok_out,
                        "cost_usd": st.cost_usd,
                        "api_cost_usd": st.api_cost_usd,
                        "opencode_allowance_usd": st.opencode_allowance_usd
                    }),
                )
            })
            .collect();
        let disk_goal = read_goal_text(&self.dir);
        let disk_status = read_meta(&self.dir)["goal_status"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let eff_status = if disk_goal.is_none() {
            None
        } else {
            disk_status
                .or_else(|| self.goal_status.clone())
                .or_else(|| Some("active".to_string()))
        };
        let goal_changed = disk_goal != self.goal || eff_status != self.goal_status;
        self.goal = disk_goal;
        self.goal_status = eff_status;
        let disk_wake = read_wake_state(&self.dir);
        let disk_wake_at = disk_wake.as_ref().map(|w| w.wake_at.clone());
        let disk_wake_at_ms = disk_wake.as_ref().map(|w| w.wake_at_ms);
        let disk_wake_reason = disk_wake.as_ref().and_then(|w| w.reason.clone());
        let wake_changed = disk_wake_at != self.next_wake_at
            || disk_wake_at_ms != self.next_wake_at_ms
            || disk_wake_reason != self.next_wake_reason;
        self.next_wake_at = disk_wake_at;
        self.next_wake_at_ms = disk_wake_at_ms;
        self.next_wake_reason = disk_wake_reason;
        let goal_file = self
            .goal
            .as_ref()
            .map(|_| format!(".nib/agents/{}/{GOAL_FILE}", self.name));
        let cost_basis = if self.cost_basis.is_empty() {
            "unknown"
        } else {
            self.cost_basis.as_str()
        };
        // Preserve the agent's current ETA (`nib eta set` / nib-eta writes meta.json["eta"] + eta.json);
        // the meter is rebuilt from scratch every step, so carry it across from the file on disk.
        let prev_eta = read_meta(&self.dir).get("eta").cloned().unwrap_or(Value::Null);
        let mut meta = json!({
            "eta": prev_eta,
            "status": status, "reason": reason, "turn": self.turn, "tok_in": self.tok_in, "tok_out": self.tok_out,
            "tok_cached": self.tok_cached, "tok_cache_write": self.tok_cache_write, "ctx": self.ctx, "context_window": self.cfg["context_window"],
            "cost_usd": self.cost, "api_cost_usd": self.api_cost, "opencode_allowance_usd": self.opencode_allowance_usd, "cost_basis": cost_basis,
            "elapsed_s": self.start.elapsed().as_secs(), "age_s": self.age_s(),
            "time_active_ms": self.timing.active_prev_ms + self.start.elapsed().as_millis() as u64,
            "time_model_ms": self.timing.model_ms, "time_queue_ms": self.timing.queue_ms, "time_tool_ms": self.timing.tool_ms, "turns_n": self.turn,
            "ctx_pct": self.ctx_pct(), "context_warn_pct": self.context_warn_pct(), "context_warning": self.context_warning_active(), "cache_hit_pct": self.cache_hit_pct(),
            "edit_count": self.edit_count, "edit_history": self.edit_history,
            "model": self.cfg["model"], "model_served": self.model_served, "pid": process::id(), "parent": self.parent.as_deref(),
            "started": self.started_ms, "updated_ms": now_ms() as u64,
            "goal": self.goal.as_deref().map(goal_summary), "goal_status": self.goal_status, "goal_file": goal_file,
            "next_wake_at": self.next_wake_at, "next_wake_at_ms": self.next_wake_at_ms, "next_wake_reason": self.next_wake_reason,
            "by_model": Value::Object(by_model_json)
        });
        meta["queue_wait_s"] = json!(self.last_queue_wait_s);
        meta["queued_s"] = json!((self.run_queued_ms + 500) / 1000);
        // Stamp the box that owns this agent dir so a copied/forked dir can be refused
        // by the cross-box guard even when no owners map is available (#85/#90).
        let box_id = local_box_id();
        if !box_id.is_empty() {
            meta["box"] = json!(box_id);
        }
        if !self.codex_session_id.is_empty()
            && parse_subscription_model(self.cfg["model"].as_str().unwrap_or(""))
                .is_some_and(|(b, _)| b == SubBackend::Codex)
        {
            meta["codex_session_id"] = json!(self.codex_session_id);
        }
        if !self.model_switches.is_empty() {
            meta["model_switches"] = json!(self.model_switches);
        }
        if let Some(ref acct) = self.opencode_account {
            meta["opencode_account"] = json!(acct);
        }
        if let Some(p5) = self.opencode_5h_pct {
            meta["opencode_5h_pct"] = json!(p5);
        }
        if let Some(pw) = self.opencode_wk_pct {
            meta["opencode_wk_pct"] = json!(pw);
        }
        if let Some(bm) = self.opencode_burn_multiplier {
            meta["opencode_burn_multiplier"] = json!(bm);
        }
        if !self.last_error.is_empty() {
            meta["error"] = json!(self.last_error);
        }
        write_atomic(&self.dir.join("meta.json"), &meta.to_string());
        if !self.registry.as_os_str().is_empty() {
            let name = self.name.as_str();
            let meter = if self.state_dir == self.root.join(".nib") {
                format!(".nib/agents/{name}/meta.json")
            } else {
                self.dir.join("meta.json").to_string_lossy().into_owned()
            };
            let reg_box = local_box_id();
            let reg_box = if reg_box.is_empty() { Value::Null } else { json!(reg_box) };
            registry_set(
                &self.registry,
                &json!({
                    "name": name, "pid": process::id(), "parent": self.parent.as_deref(),
                    "task": truncate(&self.task, 200), "status": status, "reason": reason,
                    "started": self.started_ms, "meter": meter,
                    "goal": self.goal.as_deref().map(goal_summary), "goal_status": self.goal_status, "goal_file": goal_file,
                    "next_wake_at": self.next_wake_at, "next_wake_at_ms": self.next_wake_at_ms, "next_wake_reason": self.next_wake_reason,
                    "ctx_pct": self.ctx_pct(), "context_warning": self.context_warning_active(),
                    "queue_wait_s": self.last_queue_wait_s, "queued_s": (self.run_queued_ms + 500) / 1000,
                    "box": reg_box
                }),
            );
        }
        if goal_changed && self.acp_sink.is_some() {
            self.emit_acp(json!({
                "sessionUpdate": "goal_update",
                "goal": self.goal,
                "goalStatus": self.goal_status,
                "goalFile": goal_file,
                "nextWakeAt": self.next_wake_at,
                "nextWakeAtMs": self.next_wake_at_ms,
                "nextWakeReason": self.next_wake_reason
            }));
        }
        if wake_changed && self.acp_sink.is_some() {
            self.emit_acp(json!({
                "sessionUpdate": "wake_update",
                "nextWakeAt": self.next_wake_at,
                "nextWakeAtMs": self.next_wake_at_ms,
                "nextWakeReason": self.next_wake_reason
            }));
        }
        readable
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst) || (self.use_global_cancel && is_global_cancelled())
    }

    fn cost_display(&self) -> String {
        if self.opencode_allowance_usd > 0.0 {
            let go_part = if self.api_cost > 0.0 {
                format!(
                    "go ${:.4} allow (${:.4} list)",
                    self.opencode_allowance_usd, self.api_cost
                )
            } else {
                format!("go ${:.4} allow", self.opencode_allowance_usd)
            };
            if self.cost > 0.0 {
                format!("${:.4} + {go_part}", self.cost)
            } else {
                go_part
            }
        } else if self.cost_basis == "api_equivalent" {
            format!("${:.4} api-eq", self.cost)
        } else if self.cost == 0.0 && self.api_cost > 0.0 {
            format!("${:.4} api-eq", self.api_cost)
        } else {
            format!("${:.4}", self.cost)
        }
    }

    fn status_bar(&self) -> String {
        let model = self.cfg["model"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("(unset)");
        let win = self.cfg["context_window"].as_u64().unwrap_or(0);
        let cached = if self.tok_cached > 0 {
            format!(" ({} cached)", fmt_k(self.tok_cached))
        } else {
            String::new()
        };
        let line = format!(
            "─ {} · turn {} · age {} · ctx {}/{} ({:.0}%) · tok {}{}/{} · cached {:.0}% · edits {} · {} ─",
            model,
            self.turn,
            fmt_age(self.age_s()),
            fmt_k(self.ctx),
            fmt_k(win),
            self.ctx_pct(),
            fmt_k(self.tok_in),
            cached,
            fmt_k(self.tok_out),
            self.cache_hit_pct(),
            self.edit_count,
            self.cost_display()
        );
        if self.color {
            format!("\x1b[2m{line}\x1b[0m")
        } else {
            line
        }
    }

    fn meter(&self) -> String {
        let win = self.cfg["context_window"].as_u64().unwrap_or(0);
        let cached = if self.tok_cached > 0 {
            format!(" ({} cached)", fmt_k(self.tok_cached))
        } else {
            String::new()
        };
        format!(
            "[turn {} | age {} | ctx {}/{} ({:.0}%) | tok {}{} in {} out | cached {:.0}% | edits {} | {} | {}s]",
            self.turn,
            fmt_age(self.age_s()),
            fmt_k(self.ctx),
            fmt_k(win),
            self.ctx_pct(),
            fmt_k(self.tok_in),
            cached,
            fmt_k(self.tok_out),
            self.cache_hit_pct(),
            self.edit_count,
            self.cost_display(),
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
        if b64.is_empty()
            || b64.starts_with("error:")
            || b64.contains("[exit ")
            || b64.contains("[full output")
        {
            return Err(if b64.is_empty() {
                "error: could not read image".into()
            } else {
                truncate(b64, 300)
            });
        }
        let note = format!(
            "image attached: {path} ({} bytes base64); it is in the next message",
            b64.len()
        );
        Ok((mime.to_string(), b64.to_string(), note))
    }

    fn bash(&mut self, args: &Value) -> String {
        let Some(cmd) = args["command"].as_str() else {
            return "error: bash needs a string 'command'".into();
        };
        let max_t = self.cfg["max_timeout_s"].as_u64().unwrap_or(3600);
        let t = args["timeout_s"]
            .as_u64()
            .or(self.cfg["timeout_s"].as_u64())
            .unwrap_or(120)
            .min(max_t)
            .max(1);
        let background = args["background"].as_bool().unwrap_or(false);
        self.bg += 1;
        let out_dir = self.dir.join("out");
        let _ = fs::create_dir_all(&out_dir);
        let out_path = out_dir.join(format!("{}-{}.log", self.turn, self.bg));
        let Ok(out) = fs::File::create(&out_path) else {
            return "error: cannot create output file".into();
        };
        let Ok(err) = out.try_clone() else {
            return "error: cannot create output file".into();
        };
        let mut c = shell_command(&self.cfg, cmd);
        let is_local_shell = self.cfg["shell"].as_array().is_none_or(|a| a.is_empty());
        if let Some(ref wd) = self.work_dir {
            c.current_dir(wd);
        } else if is_local_shell && self.root.is_dir() {
            c.current_dir(&self.root);
        }
        c.stdin(Stdio::null()).stdout(out).stderr(err);
        let mut child = match spawn_grouped(&mut c) {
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
                let _ = child_wait(&mut child);
            });
            let msg = format!(
                "started in background: pid {pid}, output in {}",
                out_path.display()
            );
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
        let is_canc =
            || cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled());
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
                        flush_preview_lines(
                            &buf,
                            &mut partial,
                            &mut shown_lines,
                            &mut skipped_lines,
                            color,
                            false,
                        );
                    }
                }
            }
        });
        if interactive {
            flush_preview_lines(
                &[],
                &mut partial,
                &mut shown_lines,
                &mut skipped_lines,
                color,
                true,
            );
        }
        if is_local_shell && env::current_dir().is_err() && self.root.is_dir() {
            let _ = env::set_current_dir(&self.root);
        }
        let raw = fs::read(&out_path).unwrap_or_default();
        let max = self.cfg["output_max_chars"].as_u64().unwrap_or(32000) as usize;
        let mut res = format_truncated_tool_output(&raw, max, &out_path);
        if raw.len() <= max {
            let _ = fs::remove_file(&out_path);
        }
        if interactive && skipped_lines > 0 {
            if raw.len() > max {
                println!(
                    "  │ ... (+{skipped_lines} more lines, log: {})",
                    out_path.display()
                );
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

    fn self_wake_enabled(&self) -> bool {
        !self.ephemeral && (!self.single_shot || self.acp_sink.is_some())
    }

    /// Audit RP-09: a run that stops abnormally (max_turns, max_cost_usd, max_minutes,
    /// context_overflow, model_error) must not leave the agent with no wake armed. When no
    /// future wake is set, arm one `auto_rearm_delay_s` from now (`auto_rearm_overflow_s` for
    /// context_overflow). `auto_rearm=false` / NIB_AUTO_REARM=0 turns it off.
    fn auto_rearm_wake(&mut self, why: &str) {
        if !self.self_wake_enabled() || self.cfg["auto_rearm"].as_bool() == Some(false) {
            return;
        }
        let now = now_ms() as u64;
        let adir = agents_dir_in(&self.state_dir).join(&self.name);
        if read_wake_state(&adir).is_some_and(|w| w.wake_at_ms > now) {
            return;
        }
        let delay_s = if why == "context_overflow" {
            self.cfg["auto_rearm_overflow_s"].as_u64().unwrap_or(1800)
        } else {
            self.cfg["auto_rearm_delay_s"].as_u64().unwrap_or(120)
        };
        let wake_at_ms = now.saturating_add(delay_s.saturating_mul(1000));
        let reason = format!("auto-rearm after {why} stop");
        match set_wake_state_in(
            &self.root,
            &self.state_dir,
            &self.name,
            wake_at_ms,
            Some(&reason),
            true,
            "auto_rearm",
        ) {
            Ok(_) => {
                self.event(
                    "auto_rearm",
                    json!({"why": why, "delay_s": delay_s, "wake_at": format_iso_utc(wake_at_ms, true)}),
                );
            }
            Err(e) => {
                self.event("auto_rearm_failed", json!({"why": why, "error": truncate(&e, 200)}));
            }
        }
    }

    /// Split invariant base instructions from dynamic repo/skills/identity developer context.
    fn system_message_parts(&self) -> (String, String) {
        if self.cfg["no_tools"].as_bool() == Some(true) {
            return (NO_TOOLS_PROMPT.to_string(), String::new());
        }
        let custom = fs::read_to_string(self.state_dir.join("prompt.md"))
            .ok()
            .or_else(|| fs::read_to_string(self.root.join(".nib/prompt.md")).ok());
        let default_t = self.cfg["timeout_s"].as_u64().unwrap_or(120);
        let max_t = self.cfg["max_timeout_s"].as_u64().unwrap_or(3600);
        let single_shot_prompt = self.single_shot && self.acp_sink.is_none();
        let default_prompt = if single_shot_prompt {
            SINGLE_SHOT_PROMPT
        } else {
            PROMPT
        };
        let instructions = custom
            .as_deref()
            .unwrap_or(default_prompt)
            .replace("{transcript}", &self.dir.join(TRANSCRIPT).to_string_lossy())
            .replace("{nibdir}", &self.state_dir.to_string_lossy())
            .replace("{timeout_s}", &default_t.to_string())
            .replace("{max_timeout_s}", &max_t.to_string());
        let mut dev_parts = Vec::new();
        let rules_cwd = self.work_dir.as_deref().unwrap_or(&self.cwd);
        let rules = agents_md_block_in_mode(
            &self.root,
            &self.state_dir,
            rules_cwd,
            &self.dir,
            home_dir().as_deref(),
            agents_depth_from_env(),
            single_shot_prompt,
        );
        if !rules.is_empty() {
            dev_parts.push(rules);
        }
        if self.cfg["skills"].as_str() != Some("off") {
            let sb = skills_block(&find_skills_in(
                &self.root,
                &self.state_dir,
                home_dir().as_deref(),
                &self.cfg["skills"],
            ));
            if !sb.is_empty() {
                dev_parts.push(sb);
            }
            if !self.mcp.tools().is_empty() {
                let names: Vec<&str> = self
                    .mcp
                    .tools()
                    .iter()
                    .map(|t| t.exposed_name.as_str())
                    .collect();
                dev_parts.push(format!("MCP tools available: {}", names.join(", ")));
            }
        }
        // With a custom shell the commands run somewhere else, so the host path would mislead.
        let who = if self.cfg["shell"].as_array().is_none_or(|a| a.is_empty()) {
            let wd = self.work_dir.as_deref().unwrap_or(&self.root);
            format!(
                "You are agent \"{}\". Working directory: {}",
                self.name,
                wd.display()
            )
        } else {
            format!("You are agent \"{}\".", self.name)
        };
        dev_parts.push(who);
        (
            strip_nul_bytes(&instructions).into_owned(),
            strip_nul_bytes(&dev_parts.join("\n\n")).into_owned(),
        )
    }

    /// The system message for the next model call. It is built every time from
    /// the prompt, the AGENTS.md files and the skills, so an edit to any of
    /// them takes effect at the next step. It is not stored in the transcript.
    fn system_message(&self) -> String {
        let (instructions, dev_context) = self.system_message_parts();
        if dev_context.is_empty() {
            instructions
        } else {
            format!("{instructions}\n\n{dev_context}")
        }
    }

    /// What goes to the model: the system message, then the conversation in
    /// the shape this provider takes. The transcript itself is not changed.
    fn request_messages(&self) -> Vec<Value> {
        let cur_model = self.cfg["model"].as_str().unwrap_or("");
        let is_anthropic = parse_opencode_go_model(cur_model).is_none()
            && self.cfg["api_format"].as_str() == Some("anthropic");
        let is_sub = parse_subscription_model(cur_model).is_some();
        let (want_reasoning, _) = reasoning_history_policy(&self.cfg);
        let mut msgs = self.msgs.clone();
        canonicalize_transcript_msgs_with(&mut msgs, !is_anthropic && !is_sub && want_reasoning);
        if let Some(warn) = self.context_warning_text() {
            if let Some(last) = msgs.last_mut() {
                if last["role"].as_str() == Some("user") {
                    append_context_warning_to_msg(last, &warn);
                }
            }
        }
        if let Some(note) = self.queue_notice_text() {
            if let Some(last) = msgs.last_mut() {
                if last["role"].as_str() == Some("user") {
                    append_context_warning_to_msg(last, &note);
                }
            }
        }
        msgs.insert(
            0,
            json!({"role": "system", "content": self.system_message()}),
        );
        msgs
    }

    fn advisor_cfg(&self) -> Option<AdvisorCfg> {
        advisor_cfg_with(&self.cfg, &runtime_env_var)
    }

    /// API-equivalent dollars this chat has spent on advisors (kept in by_model, so it survives resume).
    fn advisor_spent_usd(&self) -> f64 {
        self.by_model
            .iter()
            .filter(|(k, _)| k.starts_with("advisor:"))
            .map(|(_, s)| s.api_cost_usd)
            .sum()
    }

    /// The advisor tool: the driver's own proposal is logged first, then the
    /// seat is asked unless the adaptive policy samples it out, within the
    /// per-chat budget, metered at the API-equivalent price.
    fn advisor_call(&mut self, args: &Value) -> String {
        let Some(a) = self.advisor_cfg() else {
            return "error: no advisor configured".into();
        };
        let question = args["question"].as_str().unwrap_or("").trim().to_string();
        let proposal = args["proposal"].as_str().unwrap_or("").trim().to_string();
        let context = args["context"].as_str().unwrap_or("").trim().to_string();
        let dt = args["decision_type"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        if question.is_empty() || proposal.is_empty() {
            return "error: advisor needs question and your own proposal (write your answer first)"
                .into();
        }
        let dt_ok = dt.len() <= 64
            && dt.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
            && dt
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
        if !dt_ok {
            return "error: decision_type must be a short word such as verdict, plan, review or triage".into();
        }
        let spent = self.advisor_spent_usd();
        if a.budget_usd > 0.0 && spent >= a.budget_usd {
            self.event("advisor", json!({"seat": a.seat, "model": a.model, "decision_type": dt, "skipped": "budget", "spent_usd": spent}));
            return format!(
                "[advisor budget exhausted: ${spent:.4} of ${:.2} for this chat] Your proposal stands; decide yourself.",
                a.budget_usd
            );
        }
        let situation = format!(
            "Decision type: {dt}\n\nQuestion:\n{question}\n\nContext:\n{}\n\nAnswer directly: your recommended decision first, then the key reasons.",
            if context.is_empty() { "(none)" } else { &context }
        );
        let t0 = Instant::now();
        self.bg += 1;
        let stem = self
            .dir
            .join("out")
            .join(format!("advisor-{}-{}", self.turn, self.bg));
        let _ = fs::create_dir_all(self.dir.join("out"));
        let usage_path = stem.with_extension("usage.json");
        let (answer, called, source, pair_id, policy, err) = if a.learn.is_empty() {
            match advisor_bridge_ask(&a.bridge, &a.model, &situation, a.timeout_s) {
                Ok((ans, u)) => {
                    let _ = fs::write(&usage_path, u.to_string());
                    (
                        ans,
                        true,
                        "advisor".to_string(),
                        Value::Null,
                        Value::Null,
                        None,
                    )
                }
                Err(e) => (
                    String::new(),
                    true,
                    "error".into(),
                    Value::Null,
                    Value::Null,
                    Some(e),
                ),
            }
        } else {
            let proposal_path = stem.with_extension("proposal.txt");
            let _ = fs::write(&proposal_path, &proposal);
            let exe = env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "nib".into());
            let relay = format!(
                "{} __advisor-relay {} {} {}",
                sh_quote(&exe),
                sh_quote(&a.bridge),
                sh_quote(&a.model),
                sh_quote(&usage_path.to_string_lossy())
            );
            let mut c = Command::new(&a.learn[0]);
            c.args(&a.learn[1..]).args([
                "ask",
                "--org",
                &a.org,
                "--chat",
                &self.name,
                "--type",
                &dt,
                "--advisor",
                &a.model,
                "--situation",
                "-",
                "--proposal",
                &format!("@{}", proposal_path.to_string_lossy()),
                "--cmd",
                &relay,
            ]);
            c.env("NIB_ADVISOR_TIMEOUT_S", a.timeout_s.to_string());
            match self.run_command_with_timeout(
                &mut c,
                situation.as_bytes(),
                Duration::from_secs(a.timeout_s + 60),
            ) {
                Ok(o) => {
                    let stdout = String::from_utf8_lossy(&o.stdout).to_string();
                    let parsed = stdout.lines().rev().find_map(|l| {
                        serde_json::from_str::<Value>(l.trim())
                            .ok()
                            .filter(Value::is_object)
                    });
                    match parsed {
                        Some(v) if o.code == Some(0) => (
                            v["answer"].as_str().unwrap_or("").to_string(),
                            v["called"].as_bool().unwrap_or(false),
                            v["source"].as_str().unwrap_or("advisor").to_string(),
                            v["pair_id"].clone(),
                            v["policy"].clone(),
                            None,
                        ),
                        _ => {
                            let e = format!(
                                "advisor_learn exited {:?}: {}",
                                o.code,
                                truncate(String::from_utf8_lossy(&o.stderr).trim(), 300)
                            );
                            // The proposal is logged; a failed seat call still costs nothing we can see.
                            (
                                String::new(),
                                true,
                                "error".into(),
                                Value::Null,
                                Value::Null,
                                Some(e),
                            )
                        }
                    }
                }
                Err(e) => (
                    String::new(),
                    true,
                    "error".into(),
                    Value::Null,
                    Value::Null,
                    Some(e),
                ),
            }
        };
        let usage = fs::read_to_string(&usage_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        let cost = usage.as_ref().and_then(|u| advisor_api_cost(&a.model, u));
        if let Some(u) = usage.as_ref() {
            let e = self
                .by_model
                .entry(format!("advisor:{}", a.model))
                .or_default();
            e.turns += 1;
            e.tok_in += u["prompt_tokens"].as_u64().unwrap_or(0);
            e.tok_cached += u["prompt_tokens_details"]["cached_tokens"]
                .as_u64()
                .unwrap_or(0);
            e.tok_out += u["completion_tokens"].as_u64().unwrap_or(0);
            e.api_cost_usd += cost.unwrap_or(0.0);
        }
        let secs = t0.elapsed().as_secs_f64();
        self.event(
            "advisor",
            json!({"seat": a.seat, "model": a.model, "decision_type": dt, "called": called, "source": source,
                   "pair_id": pair_id, "policy": policy, "api_equivalent_usd": cost, "seconds": (secs * 10.0).round() / 10.0,
                   "error": err}),
        );
        if let Some(e) = err {
            return format!(
                "error: advisor {} failed: {e}. Your proposal stands unless you retry.",
                a.seat
            );
        }
        let budget = if a.budget_usd > 0.0 {
            format!(" of ${:.2}", a.budget_usd)
        } else {
            String::new()
        };
        let spent = self.advisor_spent_usd();
        let pol = match policy["mode"].as_str() {
            Some(m) => format!(" | policy {m} {}/{}", policy["agree"], policy["n"]),
            None => String::new(),
        };
        if !called {
            return format!(
                "[advisor {} skipped by audit sampling{pol}] Your proposal stands:\n{proposal}",
                a.seat
            );
        }
        format!(
            "[advisor {}/{} | {source}{pol} | ${:.4} | chat ${spent:.4}{budget}]\n{answer}",
            a.seat,
            a.model,
            cost.unwrap_or(0.0)
        )
    }

    fn openai_tools(&self) -> Vec<Value> {
        if self.cfg["no_tools"].as_bool() == Some(true) {
            return vec![];
        }
        let mut tools = vec![
            json!({"type": "function", "function": {
                "name": "bash",
                "description": "Run a bash command. Returns stdout and stderr.",
                "parameters": {"type": "object", "properties": {
                    "command": {"type": "string"},
                    "timeout_s": {"type": "integer", "description": "seconds before the command is killed (default 120; raise for builds, installs, or long runs)"},
                    "background": {"type": "boolean", "description": "return at once; output goes to a log file"}
                }, "required": ["command"]}
            }}),
            json!({"type": "function", "function": {
                "name": "view_image",
                "description": "Look at an image file (png, jpg, gif, webp) so you can read it yourself. The path is resolved in the same shell as bash. Prefer this over OCR.",
                "parameters": {"type": "object", "properties": {
                    "path": {"type": "string"}
                }, "required": ["path"]}
            }}),
        ];
        if let Some(a) = self.advisor_cfg() {
            tools.push(json!({"type": "function", "function": {
                "name": "advisor",
                "description": format!("Ask the {} advisor ({}) about a hard decision. Write your own answer in `proposal` first; it is logged and compared with the advisor's. Costs from a per-chat budget; once you agree with the advisor often, most calls return your proposal.", a.seat, a.model),
                "parameters": {"type": "object", "properties": {
                    "question": {"type": "string", "description": "the decision to make, self-contained"},
                    "context": {"type": "string", "description": "facts, evidence and constraints the advisor needs"},
                    "decision_type": {"type": "string", "description": "one word: verdict, plan, review, triage, ..."},
                    "proposal": {"type": "string", "description": "your own proposed answer, written before asking"}
                }, "required": ["question", "decision_type", "proposal"]}
            }}));
        }
        tools.extend(self.mcp.openai_tools());
        tools
    }

    fn openai_req_body(&self) -> Value {
        let msgs = self.request_messages();
        let (send_reasoning, fill_empty) = reasoning_history_policy(&self.cfg);
        let messages: Vec<Value> = msgs
            .iter()
            .map(|m| {
                if m["role"].as_str() != Some("assistant") {
                    return m.clone();
                }
                let mut out = m.clone();
                if let Some(obj) = out.as_object_mut() {
                    obj.remove("responses_reasoning");
                    if !send_reasoning {
                        obj.remove("reasoning_content");
                        obj.remove("reasoning");
                        obj.remove("reasoning_details");
                    } else {
                        if !obj
                            .get("reasoning_content")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                        {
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
                        let has_calls = obj
                            .get("tool_calls")
                            .and_then(Value::as_array)
                            .is_some_and(|a| !a.is_empty());
                        if fill_empty
                            && has_calls
                            && !obj.get("reasoning_content").is_some_and(Value::is_string)
                        {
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
        let tools = self.openai_tools();
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        let (eff, _) = self.effective_reasoning_effort("");
        if !eff.is_empty() {
            body["reasoning_effort"] = json!(eff);
        }
        body
    }

    fn run_command_with_timeout(
        &self,
        c: &mut Command,
        stdin_bytes: &[u8],
        timeout: Duration,
    ) -> Result<CmdOut, String> {
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn_grouped(c)
            .map_err(|e| format!("spawn_err:{}:{e}", e.kind() == io::ErrorKind::NotFound))?;
        let (stdin, stdout, stderr) = child_take_stdio(&mut child);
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
        let timeout =
            Duration::from_secs(self.cfg["request_timeout_s"].as_u64().unwrap_or(600).max(1));
        let mut last = String::new();
        for attempt in 0..4u64 {
            if self.cancelled() {
                return Err("interrupted by user".into());
            }
            if attempt > 0 {
                let cancel_flag = self.cancel.clone();
                let use_global = self.use_global_cancel;
                let ok = sleep_interruptible(
                    Duration::from_millis(2u64.pow(attempt as u32) * self.retry_base_ms),
                    &|| cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled()),
                );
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
                Ok(CmdOut {
                    code: Some(0),
                    stdout: out_bytes,
                    ..
                }) => match serde_json::from_slice::<Value>(&out_bytes) {
                    Ok(v) => match validate_model_resp(v) {
                        Ok(ok_v) => return Ok(ok_v),
                        Err(e) => last = e,
                    },
                    Err(e) => last = format!("model_cmd invalid JSON: {e}"),
                },
                Ok(CmdOut {
                    code,
                    stdout: out_bytes,
                    stderr: err_bytes,
                }) => {
                    let err_s = String::from_utf8_lossy(&err_bytes);
                    let out_s = String::from_utf8_lossy(&out_bytes);
                    let detail = if err_s.trim().is_empty() {
                        out_s.trim()
                    } else {
                        err_s.trim()
                    };
                    last = format!(
                        "model_cmd exited {}: {}",
                        code.unwrap_or(-1),
                        truncate(detail, 600)
                    );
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

    fn call_subscription_cli(
        &mut self,
        backend: SubBackend,
        sub_model: &str,
    ) -> Result<(Value, bool), String> {
        let ovr = parse_model_cmd(&self.cfg["sub_cli_cmd"]);
        self.call_subscription_cli_with(backend, sub_model, ovr.as_deref())
    }

    fn call_subscription_cli_with(
        &mut self,
        backend: SubBackend,
        sub_model: &str,
        cmd_override: Option<&[String]>,
    ) -> Result<(Value, bool), String> {
        let no_tools = self.cfg["no_tools"].as_bool() == Some(true);
        let (effort, _) = self.effective_reasoning_effort("");
        let timeout =
            Duration::from_secs(self.cfg["request_timeout_s"].as_u64().unwrap_or(600).max(1));
        let allow_resume = !self.ephemeral
            && self.cfg.get("cli_session_resume").is_none_or(|v| {
                v.as_bool() != Some(false) && v.as_str().map(str::trim) != Some("off")
            });
        let msgs = self.request_messages();
        let conv_msgs: Vec<Value> = msgs
            .iter()
            .filter(|m| {
                m["role"]
                    .as_str()
                    .is_none_or(|r| !r.eq_ignore_ascii_case("system"))
            })
            .cloned()
            .collect();
        let mcp_tools = self.mcp.tools();
        let (sys_prompt, _conv_prompt_unused) =
            format_cli_messages_with_mcp(&msgs, no_tools, mcp_tools);
        let cli_schema_json = build_cli_tool_schema(backend, mcp_tools);
        let model_key = format!("{sub_model}|{effort}|{no_tools}|mcp={}", mcp_tools.len());

        let resume_session = if allow_resume {
            self.sub_session.as_ref().and_then(|s| {
                if s.backend == backend
                    && s.model_key == model_key
                    && s.sys_prompt == sys_prompt
                    && !s.session_id.is_empty()
                    && !s.synced_msgs.is_empty()
                    && conv_msgs.len() > s.synced_msgs.len()
                    && conv_msgs[..s.synced_msgs.len()] == s.synced_msgs[..]
                {
                    Some(s.clone())
                } else {
                    None
                }
            })
        } else {
            None
        };

        let schema_path = if matches!(backend, SubBackend::Codex | SubBackend::Agy) && !no_tools {
            if self.ephemeral {
                Some(env::temp_dir().join(format!(
                    "nib-cli-schema-{}-{}.json",
                    process::id(),
                    now_ms()
                )))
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
            fs::write(p, &cli_schema_json).map_err(|e| format!("write schema file: {e}"))?;
            TempSchemaCleanup(self.ephemeral.then(|| p.clone()))
        } else {
            TempSchemaCleanup(None)
        };
        let (agy_dir, agy_settings_path, _agy_cleanup) = if backend == SubBackend::Agy {
            let (dir, persist) = if !self.ephemeral && allow_resume {
                (self.dir.join("agy-ws"), true)
            } else {
                let seq = AGY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                (
                    env::temp_dir().join(format!("nib-agy-{}-{}-{seq}", process::id(), now_ms())),
                    false,
                )
            };
            let agents_dir = dir.join(".agents").join("agents");
            fs::create_dir_all(&agents_dir).map_err(|e| format!("create agy agents dir: {e}"))?;
            fs::write(
                agents_dir.join("nib-bridge.md"),
                build_agy_bridge_agent_md(mcp_tools),
            )
            .map_err(|e| format!("write nib-bridge.md: {e}"))?;
            fs::write(agents_dir.join("nib-plain.md"), AGY_PLAIN_AGENT_MD)
                .map_err(|e| format!("write nib-plain.md: {e}"))?;
            let sp = dir.join("settings.json");
            fs::write(&sp, AGY_DENY_SETTINGS_JSON)
                .map_err(|e| format!("write agy settings: {e}"))?;
            (
                Some(dir.clone()),
                Some(sp),
                TempDirCleanup((!persist).then_some(dir)),
            )
        } else {
            (None, None, TempDirCleanup(None))
        };

        let (img_stage_dir, _codex_img_cleanup): (Option<PathBuf>, TempDirCleanup) = match backend {
            SubBackend::Agy => (
                agy_dir.as_ref().map(|d| d.join("images")),
                TempDirCleanup(None),
            ),
            SubBackend::Codex => {
                let seq = AGY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                let dir = env::temp_dir().join(format!(
                    "nib-codex-img-{}-{}-{seq}",
                    process::id(),
                    now_ms()
                ));
                (Some(dir.clone()), TempDirCleanup(Some(dir)))
            }
            SubBackend::Claude => (None, TempDirCleanup(None)),
        };

        let (bin, extra_args): (String, Vec<String>) =
            if let Some(argv) = cmd_override.filter(|a| !a.is_empty()) {
                (argv[0].clone(), argv[1..].to_vec())
            } else {
                let b = match backend {
                    SubBackend::Claude => env::var("NIB_CLAUDE_BIN")
                        .ok()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "claude".into()),
                    SubBackend::Agy => env::var("NIB_AGY_BIN")
                        .ok()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "agy".into()),
                    SubBackend::Codex => env::var("NIB_CODEX_BIN")
                        .ok()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "codex".into()),
                };
                (b, vec![])
            };
        #[cfg(windows)]
        let is_batch = bin.to_ascii_lowercase().ends_with(".cmd")
            || bin.to_ascii_lowercase().ends_with(".bat");
        #[cfg(not(windows))]
        let is_batch = false;
        const CODEX_DEV_INSTRUCTIONS_MAX_BYTES: usize = 60_000;
        let codex_dev_arg = if backend == SubBackend::Codex
            && !is_batch
            && sys_prompt.len() <= CODEX_DEV_INSTRUCTIONS_MAX_BYTES
        {
            serde_json::to_string(&sys_prompt)
                .ok()
                .map(|q| format!("developer_instructions={q}"))
        } else {
            None
        };

        self.sub_session = None;
        let agy_persistent = backend == SubBackend::Agy
            && allow_resume
            && self.cfg.get("agy_persistent").is_none_or(|v| {
                v.as_bool() != Some(false) && v.as_str().map(str::trim) != Some("off")
            })
            && env::var("NIB_AGY_PERSISTENT").ok().is_none_or(|v| {
                let low = v.trim().to_ascii_lowercase();
                !matches!(low.as_str(), "0" | "false" | "off" | "no")
            });
        if !agy_persistent {
            self.agy_proc = None;
        }
        let agy_proc_key = if agy_persistent {
            format!(
                "{bin}\0{}\0{model_key}\0{}\0{}",
                extra_args.join("\0"),
                agy_dir
                    .as_ref()
                    .map(|p| p.to_string_lossy())
                    .unwrap_or_default(),
                sha256_hex(cli_schema_json.as_bytes())
            )
        } else {
            String::new()
        };

        enum CliTryErr {
            Fatal(String),
            Retryable { msg: String, rate_limited: bool },
        }

        let build_agy_cmd = |resume_sid: Option<&str>, persistent: bool| -> Command {
            let mut c = Command::new(&bin);
            if !extra_args.is_empty() {
                c.args(&extra_args);
            }
            for k in [
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "ANTHROPIC_API_KEY",
                "OPENAI_API_KEY",
                "OPENROUTER_API_KEY",
            ] {
                c.env_remove(k);
            }
            if let Some(ref ad) = agy_dir {
                c.current_dir(ad);
            } else if let Some(ref wd) = self.work_dir {
                c.current_dir(wd);
            }
            let agent_name = if no_tools { "nib-plain" } else { "nib-bridge" };
            c.args(["--agent", agent_name]);
            if let Some(ref sp) = agy_settings_path {
                c.arg("--settings").arg(sp);
            }
            if let Some(cid) = resume_sid {
                c.args(["--conversation", cid]);
            }
            let resolved = normalize_agy_model(sub_model, &effort);
            let print_timeout = if persistent {
                "0s".to_string()
            } else {
                format!("{}s", timeout.as_secs().max(1))
            };
            c.args([
                "--model",
                &resolved,
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--disable-slash-commands",
                "--print-timeout",
                &print_timeout,
            ]);
            if !effort.is_empty() {
                c.args(["--effort", &effort]);
            }
            if let Some(ref sp) = schema_path {
                c.arg("--json-schema").arg(sp);
            }
            c
        };

        let cancel_flag_shared = self.cancel.clone();
        let use_global_shared = self.use_global_cancel;
        let run_agy_persistent = |agy_slot: &mut Option<PersistentAgyProc>,
                                  resume_sid: Option<&str>,
                                  reuse_existing: bool,
                                  prompt_text: &str|
         -> Result<SubCliParsed, CliTryErr> {
            if !reuse_existing {
                *agy_slot = None;
                let mut cmd = build_agy_cmd(resume_sid, true);
                match PersistentAgyProc::spawn(&mut cmd, agy_proc_key.clone()) {
                    Ok(proc_h) => *agy_slot = Some(proc_h),
                    Err(e) => {
                        if let Some(rest) = e.strip_prefix("spawn_err:") {
                            let (not_found, msg) = rest.split_once(':').unwrap_or(("false", rest));
                            if not_found == "true" {
                                return Err(CliTryErr::Fatal(format!(
                                    "agy CLI not found on PATH (install Antigravity CLI or run `agy`): {msg}"
                                )));
                            }
                            return Err(CliTryErr::Retryable {
                                msg: format!("cannot start {bin}: {msg}"),
                                rate_limited: false,
                            });
                        }
                        return Err(CliTryErr::Retryable {
                            msg: format!("{bin} {e}"),
                            rate_limited: false,
                        });
                    }
                }
            }
            let line = format!(
                "{}\n",
                json!({"event": "user", "message": {"content": prompt_text}})
            );
            let res = {
                let Some(proc_h) = agy_slot.as_mut() else {
                    return Err(CliTryErr::Retryable {
                        msg: format!("{bin} persistent handle missing"),
                        rate_limited: false,
                    });
                };
                proc_h.send_and_read_turn(&line, timeout, &|| {
                    cancel_flag_shared.load(Ordering::SeqCst)
                        || (use_global_shared && is_global_cancelled())
                })
            };
            match res {
                Ok((out_s, exited_cleanly)) => {
                    if exited_cleanly {
                        *agy_slot = None;
                    }
                    match parse_subscription_output_meta(SubBackend::Agy, &out_s, no_tools) {
                        Ok(parsed) => Ok(parsed),
                        Err(msg) => {
                            *agy_slot = None;
                            let low = msg.to_ascii_lowercase();
                            if is_cli_auth_error(&low) {
                                Err(CliTryErr::Fatal(msg))
                            } else {
                                Err(CliTryErr::Retryable {
                                    rate_limited: is_transient_rate_limit(&low),
                                    msg,
                                })
                            }
                        }
                    }
                }
                Err(PersistentTurnErr::Interrupted) => {
                    *agy_slot = None;
                    Err(CliTryErr::Fatal("interrupted by user".into()))
                }
                Err(PersistentTurnErr::TimedOut(secs)) => {
                    *agy_slot = None;
                    Err(CliTryErr::Retryable {
                        msg: format!("{bin} timed out after {secs}s"),
                        rate_limited: false,
                    })
                }
                Err(PersistentTurnErr::Broken(detail)) => {
                    *agy_slot = None;
                    Err(CliTryErr::Retryable {
                        msg: format!("{bin} persistent stream closed: {detail}"),
                        rate_limited: false,
                    })
                }
                Err(PersistentTurnErr::Exited {
                    code,
                    stdout,
                    stderr,
                }) => {
                    *agy_slot = None;
                    let combined = format!("{}\n{}", stderr.trim(), stdout.trim());
                    let detail = combined.trim();
                    let low = detail.to_ascii_lowercase();
                    let msg = format!(
                        "{bin} exited {}: {}",
                        code.unwrap_or(-1),
                        truncate(detail, 600)
                    );
                    if is_cli_auth_error(&low) {
                        Err(CliTryErr::Fatal(msg))
                    } else {
                        Err(CliTryErr::Retryable {
                            msg,
                            rate_limited: is_transient_rate_limit(&low),
                        })
                    }
                }
            }
        };

        let run_once = |agent: &Self,
                        resume_sid: Option<&str>,
                        prompt_text: &str,
                        images: &[CliImage]|
         -> Result<SubCliParsed, CliTryErr> {
            let mut c = if backend == SubBackend::Agy {
                build_agy_cmd(resume_sid, false)
            } else {
                let mut cmd = Command::new(&bin);
                if !extra_args.is_empty() {
                    cmd.args(&extra_args);
                }
                if let Some(ref wd) = agent.work_dir {
                    cmd.current_dir(wd);
                }
                cmd
            };
            let stdin_text = match backend {
                SubBackend::Claude => {
                    for k in [
                        "ANTHROPIC_API_KEY",
                        "ANTHROPIC_AUTH_TOKEN",
                        "ANTHROPIC_BASE_URL",
                    ] {
                        c.env_remove(k);
                    }
                    let use_stream = !images.is_empty();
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
                    ]);
                    if use_stream {
                        c.args([
                            "--input-format",
                            "stream-json",
                            "--output-format",
                            "stream-json",
                            "--verbose",
                        ]);
                    } else {
                        c.args(["--output-format", "json"]);
                    }
                    let body_text = if let Some(sid) = resume_sid {
                        c.args(["--resume", sid]);
                        if !effort.is_empty() {
                            c.args(["--effort", &effort]);
                        }
                        if !no_tools {
                            c.args(["--json-schema", &cli_schema_json]);
                        }
                        prompt_text.to_string()
                    } else {
                        if !allow_resume {
                            c.arg("--no-session-persistence");
                        }
                        if !effort.is_empty() {
                            c.args(["--effort", &effort]);
                        }
                        if is_batch {
                            if !no_tools {
                                c.args(["--json-schema", &cli_schema_json]);
                            }
                            format!("[SYSTEM]\n{sys_prompt}\n\n{prompt_text}")
                        } else {
                            c.args(["--system-prompt", &sys_prompt]);
                            if !no_tools {
                                c.args(["--json-schema", &cli_schema_json]);
                            }
                            prompt_text.to_string()
                        }
                    };
                    if use_stream {
                        let mut blocks = vec![json!({"type": "text", "text": body_text})];
                        for img in images {
                            blocks.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": img.mime,
                                    "data": img.b64
                                }
                            }));
                        }
                        format!(
                            "{}\n",
                            json!({"type": "user", "message": {"role": "user", "content": blocks}})
                        )
                    } else {
                        body_text
                    }
                }
                SubBackend::Agy => {
                    format!(
                        "{}\n",
                        json!({"event": "user", "message": {"content": prompt_text}})
                    )
                }
                SubBackend::Codex => {
                    for k in ["OPENAI_API_KEY", "OPENAI_BASE_URL", "OPENAI_API_BASE"] {
                        c.env_remove(k);
                    }
                    if let Some(sid) = resume_sid {
                        c.args([
                            "exec",
                            "resume",
                            sid,
                            "--skip-git-repo-check",
                            "--json",
                            "-m",
                            sub_model,
                            "-c",
                            "approval_policy=\"never\"",
                        ]);
                    } else {
                        c.args([
                            "exec",
                            "--sandbox",
                            "read-only",
                            "--skip-git-repo-check",
                            "--json",
                            "-m",
                            sub_model,
                            "-c",
                            "approval_policy=\"never\"",
                        ]);
                        if let Some(ref dev_arg) = codex_dev_arg {
                            c.args(["-c", dev_arg]);
                        }
                    }
                    if !effort.is_empty() {
                        c.args(["-c", &format!("model_reasoning_effort=\"{effort}\"")]);
                    }
                    if let Some(ref sp) = schema_path {
                        c.arg("--output-schema").arg(sp);
                    }
                    for img in images {
                        if let Some(ref p) = img.staged_path {
                            c.arg("-i").arg(p);
                        }
                    }
                    c.arg("-");
                    prompt_text.to_string()
                }
            };

            match agent.run_command_with_timeout(&mut c, stdin_text.as_bytes(), timeout) {
                Err(e) if e == "interrupted by user" => Err(CliTryErr::Fatal(e)),
                Err(e) => {
                    if let Some(rest) = e.strip_prefix("spawn_err:") {
                        let (not_found, msg) = rest.split_once(':').unwrap_or(("false", rest));
                        if not_found == "true" {
                            let hint = match backend {
                                SubBackend::Claude => "claude CLI not found on PATH (install Claude Code or run `claude login`)",
                                SubBackend::Agy => "agy CLI not found on PATH (install Antigravity CLI or run `agy`)",
                                SubBackend::Codex => "codex CLI not found on PATH (install Codex CLI or run `codex login`)",
                            };
                            return Err(CliTryErr::Fatal(format!("{hint}: {msg}")));
                        }
                        Err(CliTryErr::Retryable {
                            msg: format!("cannot start {bin}: {msg}"),
                            rate_limited: false,
                        })
                    } else {
                        Err(CliTryErr::Retryable {
                            msg: format!("{bin} {e}"),
                            rate_limited: false,
                        })
                    }
                }
                Ok(CmdOut {
                    code: Some(0),
                    stdout: out_bytes,
                    ..
                }) => {
                    let out_s = String::from_utf8_lossy(&out_bytes);
                    parse_subscription_output_meta(backend, &out_s, no_tools).map_err(|msg| {
                        CliTryErr::Retryable {
                            msg,
                            rate_limited: false,
                        }
                    })
                }
                Ok(CmdOut {
                    code,
                    stdout: out_bytes,
                    stderr: err_bytes,
                }) => {
                    let err_s = String::from_utf8_lossy(&err_bytes);
                    let out_s = String::from_utf8_lossy(&out_bytes);
                    let combined = format!("{}\n{}", err_s.trim(), out_s.trim());
                    let detail = combined.trim();
                    let low = detail.to_ascii_lowercase();
                    let msg = format!(
                        "{bin} exited {}: {}",
                        code.unwrap_or(-1),
                        truncate(detail, 600)
                    );
                    if is_cli_auth_error(&low) {
                        Err(CliTryErr::Fatal(msg))
                    } else {
                        Err(CliTryErr::Retryable {
                            msg,
                            rate_limited: is_transient_rate_limit(&low),
                        })
                    }
                }
            }
        };

        let finish_success = |agent: &mut Self,
                              mut parsed: SubCliParsed,
                              resumed_from: Option<&SubCliSession>|
         -> Value {
            let cum = match backend {
                SubBackend::Agy => {
                    let raw = &parsed.raw_usage;
                    let c_in = raw["input_tokens"].as_u64().unwrap_or(0);
                    let c_cached = raw["cache_read_tokens"]
                        .as_u64()
                        .or_else(|| raw["cache_read_input_tokens"].as_u64())
                        .unwrap_or(0);
                    let c_out = raw["output_tokens"].as_u64().unwrap_or(0);
                    if let Some(prev) = resumed_from {
                        let (p_in, p_cached, p_out) = prev.cli_cum_usage;
                        if c_in + c_cached >= p_in + p_cached {
                            let d_in = c_in.saturating_sub(p_in);
                            let d_cached = c_cached.saturating_sub(p_cached);
                            let d_out = c_out.saturating_sub(p_out);
                            parsed.resp["usage"] = json!({
                                "prompt_tokens": d_in + d_cached,
                                "completion_tokens": d_out,
                                "total_tokens": d_in + d_cached + d_out,
                                "prompt_tokens_details": {"cached_tokens": d_cached}
                            });
                        }
                    }
                    (c_in, c_cached, c_out)
                }
                SubBackend::Codex => {
                    let raw = &parsed.raw_usage;
                    let c_in = raw["input_tokens"].as_u64().unwrap_or(0);
                    let c_cached = raw["cached_input_tokens"].as_u64().unwrap_or(0);
                    let c_out = raw["output_tokens"].as_u64().unwrap_or(0);
                    if let Some(prev) = resumed_from {
                        let (p_in, p_cached, p_out) = prev.cli_cum_usage;
                        if c_in >= p_in && c_cached >= p_cached && c_out >= p_out {
                            let d_in = c_in - p_in;
                            let d_cached = (c_cached - p_cached).min(d_in);
                            let d_out = c_out - p_out;
                            let d_prompt = d_in.max(d_cached);
                            parsed.resp["usage"] = json!({
                                "prompt_tokens": d_prompt,
                                "completion_tokens": d_out,
                                "total_tokens": d_prompt + d_out,
                                "prompt_tokens_details": {"cached_tokens": d_cached}
                            });
                        }
                    }
                    (c_in, c_cached, c_out)
                }
                SubBackend::Claude => (0, 0, 0),
            };
            if allow_resume {
                let sid = parsed
                    .session_id
                    .filter(|s| !s.is_empty())
                    .or_else(|| resumed_from.map(|s| s.session_id.clone()));
                if let Some(sid) = sid {
                    let mut synced = conv_msgs.clone();
                    synced.push(parsed.resp["choices"][0]["message"].clone());
                    canonicalize_transcript_msgs_impl(&mut synced, false, false);
                    agent.sub_session = Some(SubCliSession {
                        backend,
                        model_key: model_key.clone(),
                        session_id: sid,
                        sys_prompt: sys_prompt.clone(),
                        synced_msgs: synced,
                        cli_cum_usage: cum,
                    });
                }
            }
            parsed.resp
        };

        if let Some(sess) = resume_session {
            let (delta_text, delta_images) = format_cli_conv_with_images(
                &conv_msgs[sess.synced_msgs.len()..],
                Some(backend),
                img_stage_dir.as_deref(),
            );
            if agy_persistent {
                let warm_alive = self
                    .agy_proc
                    .as_mut()
                    .is_some_and(|p| p.key == agy_proc_key && p.is_alive());
                if warm_alive {
                    match run_agy_persistent(
                        &mut self.agy_proc,
                        Some(&sess.session_id),
                        true,
                        &delta_text,
                    ) {
                        Ok(parsed) => {
                            return Ok((finish_success(self, parsed, Some(&sess)), false))
                        }
                        Err(CliTryErr::Fatal(e)) => {
                            if !e.contains("interrupted by user") {
                                self.event("model_error", json!({"attempt": 0, "error": e}));
                            }
                            return Err(e);
                        }
                        Err(CliTryErr::Retryable { msg, .. }) => {
                            self.event(
                                "agy_persistent_respawn",
                                json!({"reason": truncate(&msg, 200)}),
                            );
                        }
                    }
                }
                match run_agy_persistent(
                    &mut self.agy_proc,
                    Some(&sess.session_id),
                    false,
                    &delta_text,
                ) {
                    Ok(parsed) => return Ok((finish_success(self, parsed, Some(&sess)), false)),
                    Err(CliTryErr::Fatal(e)) => {
                        if !e.contains("interrupted by user") {
                            self.event("model_error", json!({"attempt": 0, "error": e}));
                        }
                        return Err(e);
                    }
                    Err(CliTryErr::Retryable { msg, .. }) => {
                        self.event(
                            "cli_resume_fallback",
                            json!({"backend": "agy", "reason": truncate(&msg, 200)}),
                        );
                    }
                }
            } else {
                match run_once(self, Some(&sess.session_id), &delta_text, &delta_images) {
                    Ok(parsed) => return Ok((finish_success(self, parsed, Some(&sess)), false)),
                    Err(CliTryErr::Fatal(e)) => {
                        if !e.contains("interrupted by user") {
                            self.event("model_error", json!({"attempt": 0, "error": e}));
                        }
                        return Err(e);
                    }
                    Err(CliTryErr::Retryable { msg, .. }) => {
                        let b_name = match backend {
                            SubBackend::Claude => "claude",
                            SubBackend::Agy => "agy",
                            SubBackend::Codex => "codex",
                        };
                        self.event(
                            "cli_resume_fallback",
                            json!({"backend": b_name, "reason": truncate(&msg, 200)}),
                        );
                    }
                }
            }
        } else if agy_persistent {
            // Transcript edited, model switched, or first turn: drop any stale persistent process.
            self.agy_proc = None;
        }

        let (conv_prompt, fresh_images) =
            format_cli_conv_with_images(&conv_msgs, Some(backend), img_stage_dir.as_deref());
        let fresh_prompt = match backend {
            SubBackend::Claude => conv_prompt,
            SubBackend::Codex if codex_dev_arg.is_some() => conv_prompt,
            SubBackend::Agy | SubBackend::Codex => format!("{sys_prompt}\n\n{conv_prompt}"),
        };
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
                if !sleep_interruptible(
                    Duration::from_millis(delay_s * self.retry_base_ms),
                    &|| cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled()),
                ) {
                    return Err("interrupted by user".into());
                }
            }

            let try_res = if agy_persistent {
                run_agy_persistent(&mut self.agy_proc, None, false, &fresh_prompt)
            } else {
                run_once(self, None, &fresh_prompt, &fresh_images)
            };
            match try_res {
                Ok(parsed) => return Ok((finish_success(self, parsed, None), false)),
                Err(CliTryErr::Fatal(e)) => {
                    if !e.contains("interrupted by user") {
                        self.event("model_error", json!({"attempt": attempt, "error": e}));
                    }
                    return Err(e);
                }
                Err(CliTryErr::Retryable { msg, rate_limited }) => {
                    last = msg;
                    limited = rate_limited;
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
        self.sub_session = None;
        self.codex_turn_state = None;
        self.codex_cookies.clear();
        let rec = json!({
            "t": now_ms() as u64,
            "turn": self.turn,
            "from": from,
            "to": to,
            "source": source,
            "tok_in": self.tok_in,
            "tok_cached": self.tok_cached,
            "tok_cache_write": self.tok_cache_write,
            "tok_out": self.tok_out,
            "cost_usd": self.cost,
            "api_cost_usd": self.api_cost
        });
        self.model_switches.push(rec.clone());
        self.event("model_switch", rec);
    }

    fn codex_direct_enabled(&self) -> bool {
        match &self.cfg["codex_direct"] {
            Value::Bool(b) => return *b,
            Value::String(s)
                if matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "0" | "false" | "off"
                ) =>
            {
                return false
            }
            Value::String(s)
                if matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on") =>
            {
                return true
            }
            _ => {}
        }
        !matches!(
            env::var("NIB_CODEX_DIRECT").ok().as_deref().map(str::trim),
            Some("0" | "false" | "FALSE" | "off" | "OFF")
        )
    }

    fn should_trigger_transcript_revert(&self) -> bool {
        if self.ephemeral {
            return false;
        }
        let Ok(good) = fs::read_to_string(self.dir.join(LAST_GOOD_TRANSCRIPT)) else {
            return false;
        };
        good != self.disk
    }

    fn build_responses_tools(&self) -> Vec<Value> {
        self.openai_tools()
            .into_iter()
            .filter_map(|t| {
                let f = t.get("function")?;
                let name = f["name"].as_str()?;
                Some(json!({
                    "type": "function",
                    "name": name,
                    "description": f["description"],
                    "parameters": f["parameters"],
                    "strict": false
                }))
            })
            .collect()
    }

    fn capture_codex_cookie_str(&mut self, raw: &str) {
        let pair = raw.split(';').next().unwrap_or("").trim();
        if let Some((k, v)) = pair.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if !k.is_empty() && !v.is_empty() {
                self.codex_cookies.insert(k.to_string(), v.to_string());
            }
        }
    }

    fn capture_codex_cookies(&mut self, r: &ureq::Response) {
        for raw in r.all("set-cookie") {
            self.capture_codex_cookie_str(raw);
        }
    }

    fn codex_cookie_header(&self) -> Option<String> {
        if self.codex_cookies.is_empty() {
            return None;
        }
        Some(
            self.codex_cookies
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }

    fn build_responses_input(&self) -> (String, Vec<Value>) {
        let (instructions, dev_context) = self.system_message_parts();
        let mut input = Vec::new();
        if !instructions.is_empty() {
            input.push(json!({
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": instructions}]
            }));
        }
        if !dev_context.is_empty() {
            input.push(json!({
                "type": "message",
                "role": "developer",
                "content": [{"type": "input_text", "text": dev_context}]
            }));
        }
        let mut msgs = self.msgs.clone();
        canonicalize_transcript_msgs_with(&mut msgs, true);
        for m in msgs {
            let role = m["role"].as_str().unwrap_or("");
            match role {
                "system" | "developer" => {
                    let text = value_content_to_string(&m["content"]);
                    if !text.is_empty() {
                        input.push(json!({
                            "type": "message",
                            "role": "developer",
                            "content": [{"type": "input_text", "text": text}]
                        }));
                    }
                }
                "user" => {
                    let content_parts = match &m["content"] {
                        Value::Array(arr) => {
                            let mut parts = Vec::with_capacity(arr.len());
                            for part in arr {
                                if part["type"].as_str() == Some("image_url") {
                                    if let Some(url) = part["image_url"]["url"]
                                        .as_str()
                                        .or_else(|| part["image_url"].as_str())
                                        .filter(|u| !u.is_empty())
                                    {
                                        parts
                                            .push(json!({"type": "input_image", "image_url": url}));
                                    }
                                } else {
                                    let t = part
                                        .as_str()
                                        .or_else(|| part["text"].as_str())
                                        .unwrap_or("");
                                    if !t.is_empty() {
                                        parts.push(json!({"type": "input_text", "text": t}));
                                    }
                                }
                            }
                            if parts.is_empty() {
                                parts.push(json!({"type": "input_text", "text": ""}));
                            }
                            parts
                        }
                        v => {
                            vec![json!({"type": "input_text", "text": value_content_to_string(v)})]
                        }
                    };
                    input.push(json!({
                        "type": "message",
                        "role": "user",
                        "content": content_parts
                    }));
                }
                "assistant" => {
                    if let Some(rr) = m["responses_reasoning"].as_array() {
                        for r in rr {
                            if r["type"].as_str() == Some("reasoning")
                                && r["encrypted_content"]
                                    .as_str()
                                    .is_some_and(|s| !s.is_empty())
                            {
                                let mut clean = r.clone();
                                if let Some(obj) = clean.as_object_mut() {
                                    obj.remove("id");
                                }
                                input.push(clean);
                            }
                        }
                    }
                    let text = value_content_to_string(&m["content"]);
                    if !text.is_empty() {
                        input.push(json!({
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "output_text", "text": text}]
                        }));
                    }
                    if let Some(tcs) = m["tool_calls"].as_array() {
                        for tc in tcs {
                            let f = if tc["function"].is_object() {
                                &tc["function"]
                            } else {
                                tc
                            };
                            let name = f["name"].as_str().unwrap_or("");
                            let cid = tc["id"].as_str().unwrap_or("");
                            if name.is_empty() || cid.is_empty() {
                                continue;
                            }
                            let args = match &f["arguments"] {
                                Value::String(s) => s.clone(),
                                Value::Null => "{}".into(),
                                v => v.to_string(),
                            };
                            input.push(json!({
                                "type": "function_call",
                                "call_id": cid,
                                "name": name,
                                "arguments": args
                            }));
                        }
                    }
                }
                "tool" => {
                    let cid = m["tool_call_id"].as_str().unwrap_or("");
                    if !cid.is_empty() {
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": cid,
                            "output": value_content_to_string(&m["content"])
                        }));
                    }
                }
                _ => {}
            }
        }
        (String::new(), input)
    }

    fn call_codex_responses_with(
        &mut self,
        sub_model: &str,
        indicator: &mut ThinkingIndicator,
    ) -> Result<(Value, bool), CodexDirectErr> {
        if self.codex_session_id.is_empty() {
            self.codex_session_id = new_uuid_v4(&self.dir);
        }
        let auth = load_codex_auth(&self.cfg)
            .ok_or_else(|| CodexDirectErr::Fallback("missing_or_invalid_codex_auth".into()))?;
        let url = self.cfg["codex_responses_url"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| {
                env::var("NIB_CODEX_RESPONSES_URL")
                    .ok()
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| DEFAULT_CODEX_RESPONSES_URL.into());
        let (instructions, input) = self.build_responses_input();
        let no_tools = self.cfg["no_tools"].as_bool() == Some(true);
        let tools_opt = if no_tools {
            None
        } else {
            Some(self.build_responses_tools())
        };
        let (effort, _) = self.effective_reasoning_effort("medium");

        let http_url = url
            .replacen("wss://", "https://", 1)
            .replacen("ws://", "http://", 1);
        let mut body = json!({
            "model": sub_model,
            "instructions": instructions,
            "input": input,
            "reasoning": {"effort": effort},
            "store": false,
            "include": ["reasoning.encrypted_content"],
            "stream": true,
            "prompt_cache_key": self.codex_session_id,
        });
        if let Some(tools) = tools_opt {
            body["tools"] = Value::Array(tools);
            body["parallel_tool_calls"] = json!(true);
        }

        let mut last = String::new();
        let mut limited = false;
        let mut retry_after_s: Option<u64> = None;
        let mut attempt = 0u64;
        loop {
            if self.cancelled() {
                return Err(CodexDirectErr::Fatal("interrupted by user".into()));
            }
            let max_attempts = if limited { 5 } else { 3 };
            if attempt >= max_attempts {
                break;
            }
            if attempt > 0 {
                let s = if let Some(ra) = retry_after_s.take() {
                    ra
                } else if limited {
                    (15 * 2u64.pow(attempt.min(3) as u32 - 1)).min(120)
                } else {
                    2u64.pow(attempt as u32)
                };
                let cancel_flag = self.cancel.clone();
                let use_global = self.use_global_cancel;
                if !sleep_interruptible(Duration::from_millis(s * self.retry_base_ms), &|| {
                    cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled())
                }) {
                    return Err(CodexDirectErr::Fatal("interrupted by user".into()));
                }
                *indicator = ThinkingIndicator::show(
                    self.interactive && self.color && io::stdout().is_terminal(),
                );
            }
            let Some(req_timeout) = self.request_timeout_for_budget() else {
                return Err(CodexDirectErr::Fatal(
                    "max_minutes budget exhausted during model request".into(),
                ));
            };
            let client = self.codex_http.get_or_insert_with(|| http_agent().build());
            let mut req = client
                .post(&http_url)
                .timeout(req_timeout)
                .set("Authorization", &format!("Bearer {}", auth.access_token))
                .set("User-Agent", "codex_cli_rs/0.177.3")
                .set("originator", "codex_cli_rs")
                .set("session_id", &self.codex_session_id)
                .set("session-id", &self.codex_session_id)
                .set("thread-id", &self.codex_session_id)
                .set("x-client-request-id", &self.codex_session_id)
                .set("x-codex-window-id", &format!("{}:0", self.codex_session_id))
                .set("Accept", "text/event-stream");
            if let Some(ref acct) = auth.account_id {
                req = req.set("ChatGPT-Account-Id", acct);
            }
            if let Some(ref ts) = self.codex_turn_state {
                req = req.set("x-codex-turn-state", ts);
            }
            if let Some(cookie_hdr) = self.codex_cookie_header() {
                req = req.set("Cookie", &cookie_hdr);
            }
            match req.send_json(&body) {
                Ok(r) => {
                    if let Some(ts) = r
                        .header("x-codex-turn-state")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                    {
                        self.codex_turn_state = Some(ts);
                    }
                    self.capture_codex_cookies(&r);
                    let ctype = r.content_type().to_ascii_lowercase();
                    if ctype.contains("application/json") {
                        match r.into_json::<Value>() {
                            Ok(v) => {
                                let msg = v["error"]["message"]
                                    .as_str()
                                    .or_else(|| v["message"].as_str())
                                    .map(String::from)
                                    .unwrap_or_else(|| v.to_string());
                                last = format!("model error: {}", truncate(&msg, 600));
                                if failure_reason(&last) == "context_overflow" {
                                    return Err(CodexDirectErr::Fatal(last));
                                }
                            }
                            Err(e) => last = format!("bad response body: {e}"),
                        }
                    } else {
                        let interactive = self.interactive;
                        let mut streamed = false;
                        let cancel_flag = self.cancel.clone();
                        let use_global = self.use_global_cancel;
                        let is_canc = || {
                            cancel_flag.load(Ordering::SeqCst)
                                || (use_global && is_global_cancelled())
                        };
                        let acp_sink = self.acp_sink.clone();
                        match parse_responses_sse(
                            BufReader::new(r.into_reader()),
                            &is_canc,
                            |chunk| {
                                stream_text_delta(
                                    acp_sink.as_ref(),
                                    interactive,
                                    indicator,
                                    &mut streamed,
                                    chunk,
                                )
                            },
                            |chunk| indicator.pulse_thinking(chunk),
                        ) {
                            Ok((_, true)) => {
                                return Err(CodexDirectErr::Fatal("interrupted by user".into()))
                            }
                            Ok((v, false)) => return Ok((v, streamed)),
                            Err(e) => {
                                if failure_reason(&e) == "context_overflow" {
                                    return Err(CodexDirectErr::Fatal(e));
                                }
                                last = e;
                            }
                        }
                    }
                }
                Err(ureq::Error::Status(code, r)) => {
                    retry_after_s = if code == 429 {
                        parse_retry_after(r.header("retry-after"))
                    } else {
                        None
                    };
                    let t = r.into_string().unwrap_or_default();
                    last = format!("HTTP {code}: {}", truncate(&t, 600));
                    if (code == 400 || code == 422) && self.should_trigger_transcript_revert() {
                        return Err(CodexDirectErr::Fatal(last));
                    }
                    if failure_reason(&last) == "context_overflow" {
                        return Err(CodexDirectErr::Fatal(last));
                    }
                    limited = code == 429;
                    if code < 500 && code != 429 && code != 408 {
                        return Err(CodexDirectErr::Fallback(last));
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
        Err(CodexDirectErr::Fallback(last))
    }

    /// The Sail /v1/responses body. Item order is system prompt, then the
    /// transcript, then tools, so the input of each turn is a prefix of the next.
    fn sail_req_body(&self, model: &str, tier: &str) -> Value {
        let msgs = self.request_messages();
        let (send_reasoning, _) = reasoning_history_policy(&self.cfg);
        let mut input = sail_input_from_chat(&msgs, send_reasoning);
        sail_limit_images(
            &mut input,
            self.cfg["sail_max_images"].as_u64().unwrap_or(6) as usize,
        );
        let mut body = json!({
            "model": model,
            "input": input,
            "background": true,
            "service_tier": tier,
            "max_output_tokens": self.cfg["max_output_tokens"],
            "prompt_cache_key": self.sail_cache_key(),
        });
        let tools = self.build_responses_tools();
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        let (eff, _) = self.effective_reasoning_effort("");
        if !eff.is_empty() {
            body["reasoning"] = json!({"effort": eff});
        }
        body
    }

    /// One routing key per chat so its turns land where its prefix is cached.
    fn sail_cache_key(&self) -> String {
        let seed = format!("{}\n{}", self.root.display(), self.name);
        format!("nib-{}", &sha256_hex(seed.as_bytes())[..24])
    }

    fn sail_prices(
        &self,
        base: &str,
        key: &str,
        model: &str,
        tier: &str,
    ) -> ((f64, f64, f64), &'static str) {
        if let Some(t) = model_price_triple(&self.cfg, model) {
            return (t, "config");
        }
        if let Some(t) =
            sail_models_cached(base, key).and_then(|m| sail_prices_from_models(&m, model, tier))
        {
            return (t, "sail_models");
        }
        (SAIL_FLEX_PRICES, "builtin")
    }

    fn sail_sleep(&self, ms: u64) -> bool {
        let cancel_flag = self.cancel.clone();
        let use_global = self.use_global_cancel;
        sleep_interruptible(Duration::from_millis(ms), &|| {
            cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled())
        })
    }

    /// Sail flex: create a background response, poll it to a terminal state,
    /// meter its exact cost. Errors retry with backoff on Sail only; there is
    /// no fallback provider.
    fn call_sail_responses(
        &mut self,
        indicator: &mut ThinkingIndicator,
    ) -> Result<(Value, bool), String> {
        let raw_model = self.cfg["model"].as_str().unwrap_or("").to_string();
        let model = sail_model_name(&raw_model).unwrap_or(raw_model);
        let base = self.cfg["api_base"]
            .as_str()
            .unwrap_or(DEFAULT_SAIL_API_BASE)
            .trim_end_matches('/')
            .to_string();
        let key_env = self.cfg["api_key_env"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(SAIL_API_KEY_ENV)
            .to_string();
        let key = runtime_env_var(&key_env).unwrap_or_default();
        // No key is fine when a Sailbox egress policy adds the bearer token on the way out.
        let no_key_hint = if key.is_empty() {
            format!(" ({key_env} is unset and no egress policy added credentials)")
        } else {
            String::new()
        };
        let tier = self.cfg["sail_service_tier"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("flex")
            .to_string();
        let max_attempts = self.cfg["sail_max_attempts"].as_u64().unwrap_or(8).max(1);
        let poll_initial_ms = self.cfg["sail_poll_initial_ms"]
            .as_u64()
            .unwrap_or(500)
            .max(1);
        let poll_max_ms = self.cfg["sail_poll_max_ms"]
            .as_u64()
            .unwrap_or(5000)
            .max(poll_initial_ms);
        // Flex guarantees the first turn of a run starts within an hour.
        let queue_timeout =
            Duration::from_secs(self.cfg["sail_queue_timeout_s"].as_u64().unwrap_or(4200));
        // queue_timeout bounds the wait for a flex slot (first turn within an hour).
        // A job that has started (in_progress) and then stays silent far past any
        // normal generation is stuck server-side: resubmit instead of blocking until
        // queue_timeout. Observed 2026-12-19 07:52Z: a flex job sat in_progress for
        // 4200s and the agent only moved at 09:02Z when queue_timeout fired.
        let in_progress_timeout = Duration::from_secs(
            self.cfg["sail_in_progress_timeout_s"].as_u64().unwrap_or(600),
        );
        let body = self.sail_req_body(&model, &tier);
        let started = Instant::now();
        let new_idem = |seed: &Path, n: u64| format!("nib-{}-{n}", new_uuid_v4(seed));
        let mut idem = new_idem(&self.dir, 0);
        let mut last = String::new();
        let mut retry_after_s: Option<u64> = None;
        let mut attempt = 0u64;
        while attempt < max_attempts {
            if self.cancelled() {
                return Err("interrupted by user".into());
            }
            if attempt > 0 {
                let s = retry_after_s
                    .take()
                    .unwrap_or_else(|| 2u64.pow(attempt.min(6) as u32).min(60));
                self.event("model_retry", json!({"provider": "sail", "attempt": attempt, "wait_s": s, "error": truncate(&last, 300)}));
                if self.interactive {
                    indicator.clear();
                    println!(
                        "[sail retry {attempt}/{max_attempts} in {s}s: {}]",
                        truncate(&last, 120)
                    );
                }
                if !self.sail_sleep(s * self.retry_base_ms) {
                    return Err("interrupted by user".into());
                }
            }
            attempt += 1;
            let Some(req_timeout) = self.request_timeout_for_budget() else {
                return Err("max_minutes budget exhausted during model request".into());
            };
            let http = http_agent()
                .timeout(req_timeout.min(Duration::from_secs(120)))
                .build();
            let mut req = http
                .post(&format!("{base}/responses"))
                .set("Idempotency-Key", &idem)
                .set("User-Agent", concat!("nib/", env!("CARGO_PKG_VERSION")));
            if !key.is_empty() {
                req = req.set("Authorization", &format!("Bearer {key}"));
            }
            let mut obj: Value = match req.send_json(&body) {
                Ok(r) => match r.into_json::<Value>() {
                    Ok(v) => v,
                    Err(e) => {
                        last = format!("bad response body: {e}");
                        continue;
                    }
                },
                Err(ureq::Error::Status(code, r)) => {
                    retry_after_s = parse_retry_after(r.header("retry-after"));
                    let t = r.into_string().unwrap_or_default();
                    last = format!("HTTP {code}: {}", truncate(&t, 600));
                    if code == 401 {
                        last.push_str(&no_key_hint);
                    }
                    self.event(
                        "model_error",
                        json!({"provider": "sail", "attempt": attempt, "error": last}),
                    );
                    if sail_retryable_status(code) {
                        continue;
                    }
                    return Err(last);
                }
                Err(e) => {
                    // Keyed create: a lost reply replays the same generation, never a second bill.
                    last = format!("{e}");
                    self.event(
                        "model_error",
                        json!({"provider": "sail", "attempt": attempt, "error": last}),
                    );
                    continue;
                }
            };
            let Some(id) = obj["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(String::from)
            else {
                last = format!(
                    "Sail create returned no response id: {}",
                    truncate(&obj.to_string(), 300)
                );
                continue;
            };
            // The previous call's queue notice was delivered in the request just built; clear it for this call.
            self.queue_notice_ms = 0;
            let mut delay = poll_initial_ms;
            let mut poll_errors = 0u32;
            let mut seen_status = String::new();
            let mut status_since = Instant::now();
            let mut abandoned = false;
            let poll_start = Instant::now();
            let mut queued_since: Option<Instant> = None;
            loop {
                let status = obj["status"].as_str().unwrap_or("").to_string();
                if status != seen_status {
                    // Time a flex job spends in `queued`, as seen by polling.
                    if let Some(q) = queued_since.take() {
                        let qms = q.elapsed().as_millis() as u64;
                        self.timing.queue_ms += qms;
                        self.note_queue_wait(qms);
                    }
                    if status == "queued" {
                        queued_since = Some(Instant::now());
                    }
                    self.event(
                        "sail_status",
                        json!({"id": id, "status": status, "elapsed_ms": started.elapsed().as_millis() as u64}),
                    );
                    seen_status = status.clone();
                    status_since = Instant::now();
                }
                if matches!(
                    status.as_str(),
                    "completed" | "incomplete" | "failed" | "cancelled" | "canceled" | "expired"
                ) {
                    break;
                }
                if status == "in_progress" && status_since.elapsed() > in_progress_timeout {
                    // Stuck generation: the next try is a new submission, not a poll.
                    last = format!(
                        "Sail response {id} still in_progress after {}s; resubmitting",
                        in_progress_timeout.as_secs()
                    );
                    self.event(
                        "model_error",
                        json!({"provider": "sail", "attempt": attempt, "error": last}),
                    );
                    idem = new_idem(&self.dir, attempt);
                    abandoned = true;
                    break;
                }
                if self.request_timeout_for_budget().is_none() {
                    return Err(format!(
                        "max_minutes budget exhausted while Sail response {id} was {status}"
                    ));
                }
                if poll_start.elapsed() > queue_timeout {
                    return Err(format!(
                        "Sail response {id} still {status} after {}s; it keeps running server-side",
                        queue_timeout.as_secs()
                    ));
                }
                if !self.sail_sleep(delay) {
                    return Err("interrupted by user".into());
                }
                delay = (delay * 3 / 2).min(poll_max_ms);
                let http = http_agent().timeout(Duration::from_secs(60)).build();
                let mut get = http.get(&format!("{base}/responses/{id}"));
                if !key.is_empty() {
                    get = get.set("Authorization", &format!("Bearer {key}"));
                }
                match get.call() {
                    Ok(r) => match r.into_json::<Value>() {
                        Ok(v) => {
                            obj = v;
                            poll_errors = 0;
                        }
                        Err(e) => {
                            poll_errors += 1;
                            if poll_errors > 20 {
                                return Err(format!("polling Sail response {id}: bad body: {e}"));
                            }
                        }
                    },
                    Err(ureq::Error::Status(code, r)) if !sail_retryable_status(code) => {
                        let t = r.into_string().unwrap_or_default();
                        return Err(format!(
                            "HTTP {code}: polling Sail response {id}: {}",
                            truncate(&t, 400)
                        ));
                    }
                    Err(e) => {
                        poll_errors += 1;
                        if poll_errors > 20 {
                            return Err(format!("polling Sail response {id} failed 20 times: {e}"));
                        }
                    }
                }
            }
            if abandoned {
                continue;
            }
            let status = obj["status"].as_str().unwrap_or("").to_string();
            if !matches!(status.as_str(), "completed" | "incomplete") {
                let msg = obj["error"]["message"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| obj["error"].to_string());
                last = format!("Sail response {id} {status}: {}", truncate(&msg, 400));
                self.event(
                    "model_error",
                    json!({"provider": "sail", "attempt": attempt, "error": last}),
                );
                // A failed generation is over; the next try is a new submission.
                idem = new_idem(&self.dir, attempt);
                continue;
            }
            let latency_ms = started.elapsed().as_millis() as u64;
            let (prices, price_source) = self.sail_prices(&base, &key, &model, &tier);
            let mut v = sail_response_to_chat(&obj, prices, latency_ms)?;
            v["usage"]["sail"]["price_source"] = json!(price_source);
            v["usage"]["sail"]["attempts"] = json!(attempt);
            let served_tier = obj["service_tier"].as_str().unwrap_or("");
            let u = &v["usage"];
            self.event(
                "sail_response",
                json!({
                    "id": id, "status": status, "service_tier": served_tier, "latency_ms": latency_ms,
                    "attempts": attempt, "input_tokens": u["prompt_tokens"],
                    "cached_tokens": u["prompt_tokens_details"]["cached_tokens"],
                    "output_tokens": u["completion_tokens"], "cost_usd": u["cost_usd"], "price_source": price_source
                }),
            );
            if served_tier != tier && !served_tier.is_empty() {
                self.event(
                    "sail_tier_mismatch",
                    json!({"requested": tier, "served": served_tier, "id": id}),
                );
            }
            let mut streamed = false;
            if let Some(r) = v["choices"][0]["message"]["reasoning_content"].as_str() {
                indicator.pulse_thinking(r);
            }
            if let Some(t) = v["choices"][0]["message"]["content"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                stream_text_delta(
                    self.acp_sink.as_ref(),
                    self.interactive,
                    indicator,
                    &mut streamed,
                    t,
                );
            }
            return Ok((v, streamed));
        }
        Err(last)
    }


    /// the owner 12:3x AM PT cost plan: compact at ~100k, hard-cap at 150k. When the context reaches the
    /// window, hand off to a fresh context automatically instead of sending a huge prompt (or dying
    /// with context_overflow): keep the system messages and the most recent turns that fit in half
    /// the window, write handoff.md (goal + last assistant summary), and record an event.
    fn auto_handoff_if_over_cap(&mut self) -> bool {
        let win = self.cfg["context_window"].as_u64().unwrap_or(0) as usize;
        if win == 0 || self.ctx == 0 || (self.ctx as usize) < win {
            return false;
        }
        let old_pct = self.ctx_pct();
        let keep_chars = (win / 2).saturating_mul(4);
        let last_assistant = self
            .msgs
            .iter()
            .rev()
            .find(|m| m["role"] == "assistant")
            .map(|m| {
                m["content"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| m["content"].to_string())
            })
            .unwrap_or_default();
        let goal = fs::read_to_string(self.dir.join("goal.md")).unwrap_or_default();
        let wake_reason = self.cfg["next_wake_reason"].as_str().unwrap_or("").to_string();
        let handoff = format!(
            "# Handoff (auto, context {:.0}% full)\n\nGoal:\n{}\n\nNext wake reason: {}\n\nLast assistant message (tail):\n{}\n",
            old_pct,
            truncate(&goal, 2000),
            wake_reason,
            truncate(&last_assistant, 4000)
        );
        write_atomic(&self.dir.join("handoff.md"), &handoff);
        let mut start = 0usize;
        let mut new_msgs: Vec<Value> = Vec::new();
        while start < self.msgs.len() && self.msgs[start]["role"] == "system" {
            new_msgs.push(self.msgs[start].clone());
            start += 1;
        }
        let mut tail: Vec<Value> = Vec::new();
        let mut size = 0usize;
        for m in self.msgs[start..].iter().rev() {
            let s = m.to_string().len();
            if !tail.is_empty() && size + s > keep_chars {
                break;
            }
            tail.push(m.clone());
            size += s;
        }
        tail.reverse();
        new_msgs.push(json!({"role": "user", "content": format!(
            "[nib] context auto-handoff: transcript compacted at {:.0}% of the {}-token window ({} -> ~{} tokens kept). Older turns were dropped; the handoff note is {}. Continue with your goal; re-read any file or log you still need (agent dir: {}).",
            old_pct, win, self.ctx, size / 4, self.dir.join("handoff.md").display(), self.dir.display())}));
        new_msgs.extend(tail);
        self.msgs = new_msgs;
        self.disk = transcript_to_jsonl(&self.msgs);
        write_atomic(&self.dir.join(TRANSCRIPT), &self.disk);
        self.ctx = (size / 4) as u64;
        self.compacted_since_usage = true;
        self.event(
            "auto_handoff",
            json!({"from_pct": old_pct, "kept_tokens": size / 4, "window": win}),
        );
        true
    }

    fn call_model(&mut self) -> Result<(Value, bool), String> {
        self.auto_handoff_if_over_cap();
        self.last_opencode_meta = None;
        let mut indicator =
            ThinkingIndicator::show(self.interactive && self.color && io::stdout().is_terminal());
        if let Some(argv) = parse_model_cmd(&self.cfg["model_cmd"]) {
            let body = self.openai_req_body();
            let res = self.call_model_cmd(&argv, &body).map(|v| (v, false));
            indicator.clear();
            return res;
        }
        let req_model = self.cfg["model"].as_str().unwrap_or("").to_string();
        if let Some(name) = removed_subscription_model(&req_model) {
            indicator.clear();
            return Err(removed_subscription_error(&req_model, name));
        }
        if let Some((backend, sub_model)) = parse_subscription_model(&req_model) {
            if backend == SubBackend::Codex && self.codex_direct_enabled() {
                match self.call_codex_responses_with(&sub_model, &mut indicator) {
                    Ok(res) => {
                        indicator.clear();
                        return Ok(res);
                    }
                    Err(CodexDirectErr::Fatal(e)) => {
                        indicator.clear();
                        return Err(e);
                    }
                    Err(CodexDirectErr::Fallback(reason)) => {
                        self.event(
                            "codex_direct_fallback",
                            json!({"model": sub_model, "reason": truncate(&reason, 200)}),
                        );
                    }
                }
            }
            let res = self.call_subscription_cli(backend, &sub_model);
            indicator.clear();
            return res;
        }
        if self.cfg["api_format"].as_str() == Some("sail") {
            let res = self.call_sail_responses(&mut indicator);
            indicator.clear();
            return res;
        }
        let explicit_proxy = self.cfg["_explicit_api_base"].as_bool() == Some(true)
            || runtime_env_var("NIB_API_BASE").is_some_and(|s| !s.trim().is_empty());
        let opencode_go_model = if explicit_proxy {
            None
        } else {
            parse_opencode_go_model(&req_model)
        };
        let mut opencode_go_base_resolved: Option<String> = None;
        let mut opencode_go_auth = if opencode_go_model.is_some() {
            match resolve_opencode_go_target() {
                Ok((resolved_base, mut a, _is_router)) => {
                    if let Some(exp) = a.expires_ms {
                        let now_i = now_ms() as i64;
                        if exp - now_i <= 120_000 {
                            if let Some(refreshed) = refresh_opencode_go_token(&a) {
                                a = refreshed;
                            } else if exp < now_i {
                                indicator.clear();
                                return Err(format!(
                                    "OpenCode OAuth token in {} is expired and refresh failed; run `opencode auth login opencode --method device` or set OPENCODE_API_KEY",
                                    a.source
                                ));
                            }
                        }
                    }
                    opencode_go_base_resolved = Some(resolved_base);
                    Some(a)
                }
                Err(e) => {
                    indicator.clear();
                    return Err(e);
                }
            }
        } else {
            None
        };
        let is_anthropic =
            opencode_go_model.is_none() && self.cfg["api_format"].as_str() == Some("anthropic");
        let base_owned = if let Some(resolved_base) = opencode_go_base_resolved {
            resolved_base
        } else {
            self.cfg["api_base"].as_str().unwrap_or("").to_string()
        };
        let base = base_owned.as_str();
        let mut want_stream = self.interactive || self.cfg["stream"].as_bool() == Some(true);
        let url = if is_anthropic {
            anthropic_url(base)
        } else {
            format!("{}/chat/completions", base.trim_end_matches('/'))
        };
        let mut key = if let Some(ref auth) = opencode_go_auth {
            auth.token.clone()
        } else {
            runtime_env_var(
                self.cfg["api_key_env"]
                    .as_str()
                    .unwrap_or(DEFAULT_API_KEY_ENV),
            )
            .unwrap_or_default()
        };
        let mut opencode_refreshed_on_401 = false;
        let opencode_session = if opencode_go_model.is_some() {
            Some(opencode_go_session_id(&self.root, &self.name))
        } else {
            None
        };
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
                    let note = format!(
                        "[retry {attempt}/{max_attempts} in {s}s: {}]",
                        truncate(&last, 120)
                    );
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
                indicator = ThinkingIndicator::show(
                    self.interactive && self.color && io::stdout().is_terminal(),
                );
            }
            let mut body = if is_anthropic {
                let model = self.cfg["model"].as_str().unwrap_or("");
                let max_tok = self.cfg["max_output_tokens"].as_u64().unwrap_or(16384);
                let cache = self.cfg["prompt_cache"].as_bool().unwrap_or(true);
                let no_tools = self.cfg["no_tools"].as_bool() == Some(true);
                let msgs = self.request_messages();
                openai_to_anthropic_req_with_mcp(
                    model,
                    max_tok,
                    &msgs,
                    cache,
                    no_tools,
                    self.mcp.tools(),
                )
            } else {
                let mut b = self.openai_req_body();
                if let Some(ref go_model) = opencode_go_model {
                    b["model"] = json!(go_model);
                }
                b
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
            let agent = http_agent().timeout(req_timeout).build();
            let mut req = agent.post(&url);
            if is_anthropic {
                req = req.set("anthropic-version", "2023-06-01");
                if !key.is_empty() {
                    req = req.set("x-api-key", &key);
                }
            } else if !key.is_empty() {
                req = req.set("Authorization", &format!("Bearer {key}"));
            }
            if let Some(ref auth) = opencode_go_auth {
                req = req
                    .set("User-Agent", concat!("nib/", env!("CARGO_PKG_VERSION")))
                    .set("x-opencode-client", "cli");
                if let Some(ref sid) = opencode_session {
                    req = req.set("x-opencode-session", sid);
                }
                if let Some(ref org_id) = auth.org_id {
                    req = req.set("x-opencode-org-id", org_id);
                }
            }
            match req.send_json(&body) {
                Ok(r) => {
                    let oc_meta = extract_opencode_resp_meta(&r);
                    let is_sse = r
                        .content_type()
                        .to_ascii_lowercase()
                        .contains("text/event-stream");
                    if is_sse {
                        let interactive = self.interactive;
                        let mut streamed = false;
                        let cancel_flag = self.cancel.clone();
                        let use_global = self.use_global_cancel;
                        let is_canc = || {
                            cancel_flag.load(Ordering::SeqCst)
                                || (use_global && is_global_cancelled())
                        };
                        let reader = BufReader::new(r.into_reader());
                        let is_anthropic_sse = is_anthropic;
                        let acp_sink = self.acp_sink.clone();
                        let parsed = if is_anthropic_sse {
                            parse_anthropic_sse(
                                reader,
                                &is_canc,
                                |chunk| {
                                    stream_text_delta(
                                        acp_sink.as_ref(),
                                        interactive,
                                        &indicator,
                                        &mut streamed,
                                        chunk,
                                    )
                                },
                                |chunk| indicator.pulse_thinking(chunk),
                            )
                        } else {
                            parse_openai_sse(
                                reader,
                                &is_canc,
                                |chunk| {
                                    stream_text_delta(
                                        acp_sink.as_ref(),
                                        interactive,
                                        &indicator,
                                        &mut streamed,
                                        chunk,
                                    )
                                },
                                |chunk| indicator.pulse_thinking(chunk),
                            )
                        };
                        match parsed {
                            Ok((_, true)) => return Err("interrupted by user".into()),
                            Ok((v, false)) => {
                                self.last_opencode_meta = oc_meta;
                                return Ok((v, streamed));
                            }
                            Err(e) => last = e,
                        }
                    } else {
                        match r.into_json::<Value>() {
                            Ok(v) => {
                                if is_anthropic {
                                    if v.get("error").is_some_and(|e| !e.is_null())
                                        || v["type"].as_str() == Some("error")
                                    {
                                        let msg = v["error"]["message"]
                                            .as_str()
                                            .map(String::from)
                                            .unwrap_or_else(|| v.to_string());
                                        last = format!("model error: {}", truncate(&msg, 600));
                                    } else {
                                        self.last_opencode_meta = oc_meta;
                                        return Ok((anthropic_to_openai_resp(&v), false));
                                    }
                                } else {
                                    match validate_model_resp(v) {
                                        Ok(ok_v) => {
                                            self.last_opencode_meta = oc_meta;
                                            return Ok((ok_v, false));
                                        }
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
                    if code == 401 && !opencode_refreshed_on_401 {
                        if let Some(ref cur_auth) = opencode_go_auth {
                            opencode_refreshed_on_401 = true;
                            let next_auth = resolve_opencode_go_target()
                                .ok()
                                .map(|(_, a, _)| a)
                                .filter(|reloaded| reloaded.token != cur_auth.token)
                                .or_else(|| refresh_opencode_go_token(cur_auth));
                            if let Some(updated) = next_auth {
                                key = updated.token.clone();
                                opencode_go_auth = Some(updated);
                                continue;
                            }
                        }
                    }
                    retry_after_s = if code == 429 {
                        parse_retry_after(r.header("retry-after"))
                    } else {
                        None
                    };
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
        self.event("interrupted", json!({}));
        self.save("stopped", None);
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

    #[allow(dead_code)]
    fn record_usage(&mut self, cur_model: &str, u: &Value) -> TurnUsage {
        self.record_usage_with_allowance(cur_model, u, None)
    }

    fn record_usage_with_allowance(
        &mut self,
        cur_model: &str,
        u: &Value,
        header_allowance: Option<f64>,
    ) -> TurnUsage {
        let (pi, po) = (
            u["prompt_tokens"].as_u64().unwrap_or(0),
            u["completion_tokens"].as_u64().unwrap_or(0),
        );
        let pc = u["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0);
        let (cw, _, _) = usage_cache_write_breakdown(u);
        let (turn_cost, turn_api_cost, turn_allowance, turn_basis) =
            compute_turn_cost_full(&self.cfg, cur_model, u, pi, pc, po, header_allowance);
        self.tok_in += pi;
        self.tok_out += po;
        self.tok_cached += pc;
        self.tok_cache_write += cw;
        self.ctx = pi + po;
        self.compacted_since_usage = false;
        if self.context_warning_active() {
            let win = self.cfg["context_window"].as_u64().unwrap_or(0);
            let pct = self.ctx_pct();
            let level = if pct >= 92.0 { "critical" } else { "warning" };
            self.event("context_warning", json!({"level": level, "ctx": self.ctx, "context_window": win, "ctx_pct": pct, "threshold_pct": self.context_warn_pct()}));
        }
        self.cost += turn_cost;
        self.api_cost += turn_api_cost;
        self.opencode_allowance_usd += turn_allowance;
        if turn_basis != "unknown" || self.cost_basis.is_empty() {
            self.cost_basis = turn_basis.to_string();
        }
        let entry = self.by_model.entry(cur_model.to_string()).or_default();
        entry.turns += 1;
        entry.tok_in += pi;
        entry.tok_cached += pc;
        entry.tok_cache_write += cw;
        entry.tok_out += po;
        entry.cost_usd += turn_cost;
        entry.api_cost_usd += turn_api_cost;
        entry.opencode_allowance_usd += turn_allowance;
        TurnUsage {
            pi,
            pc,
            cw,
            po,
            cost: turn_cost,
            api_cost: turn_api_cost,
            opencode_allowance: turn_allowance,
            basis: turn_basis,
        }
    }

    fn run(&mut self) -> i32 {
        // Every limit counts from the start or the ping that woke this run. The meter keeps the agent's totals.
        let max_turns = self.cfg["max_turns"].as_u64().unwrap_or(200);
        let max_cost = self.cfg["max_cost_usd"].as_f64().unwrap_or(0.0);
        let max_min = self.cfg["max_minutes"].as_f64().unwrap_or(0.0);
        let start_turn = self.turn;
        let mut run_budget_spend = 0.0_f64;
        let step_turns = self.cfg["step_turns"].as_u64().filter(|&n| n > 0);
        let wake_enabled = self.self_wake_enabled();
        let run_start_wake = if !wake_enabled {
            None
        } else {
            read_wake_state(&self.dir)
        };
        let run_start_events_len = if !wake_enabled {
            0
        } else {
            fs::metadata(self.dir.join("events.jsonl"))
                .map(|m| m.len())
                .unwrap_or(0)
        };
        let mut reverted_edit = false;
        loop {
            if self.handle_interrupt() {
                return 130;
            }
            // The file is read again before every step, so an edit or a ping takes effect now.
            if !self.save("running", None) {
                return self.stop_bad_transcript();
            }
            let over = if step_turns.is_some_and(|st| self.turn.saturating_sub(start_turn) >= st) {
                Some("step_turns")
            } else if max_turns > 0 && self.turn.saturating_sub(start_turn) >= max_turns {
                Some("max_turns")
            } else if max_cost > 0.0 && run_budget_spend >= max_cost {
                Some("max_cost_usd")
            } else if max_min > 0.0 && self.start.elapsed().as_secs_f64() / 60.0 >= max_min {
                Some("max_minutes")
            } else {
                None
            };
            if let Some(why) = over {
                self.event("stop", json!({"reason": why}));
                if why == "step_turns" {
                    self.save("stopped", Some(why));
                    eprintln!("nib: paused at {why} {}", self.meter());
                    return 0;
                }
                self.save("stopped", Some(why));
                self.auto_rearm_wake(why);
                eprintln!("nib: stopped at {why} {}", self.meter());
                return 2;
            }
            self.turn += 1;
            self.task_heartbeat_turn();
            let turn_default_eff = self.default_effort_for_current_model();
            let (turn_effort, turn_escalated) = self.effective_reasoning_effort(turn_default_eff);
            if turn_escalated && !self.effort_escalation_logged {
                let base_raw = self.cfg["reasoning_effort"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or("");
                let base_eff = if base_raw.is_empty() {
                    turn_default_eff
                } else {
                    base_raw
                };
                self.effort_escalation_logged = true;
                self.event(
                    "effort_escalated",
                    json!({
                        "from": base_eff,
                        "to": turn_effort,
                        "threshold_turn": self.tail_effort_turn()
                    }),
                );
            }
            let model_t0 = Instant::now();
            let model_res = self.call_model();
            self.timing.model_ms += model_t0.elapsed().as_millis() as u64;
            let (resp, streamed) = match model_res {
                Ok(v) => {
                    reverted_edit = false;
                    self.sync_last_good_transcript();
                    v
                }
                Err(e) => {
                    if self.handle_interrupt() {
                        return 130;
                    }
                    let reason = failure_reason(&e);
                    let is_api_400 = e.starts_with("HTTP 400:") || e.starts_with("HTTP 422:");
                    if !reverted_edit
                        && is_api_400
                        && reason != "context_overflow"
                        && self.should_trigger_transcript_revert()
                    {
                        if let Ok(good_raw) =
                            fs::read_to_string(self.dir.join(LAST_GOOD_TRANSCRIPT))
                        {
                            if let Ok(good_msgs) = parse_transcript(&good_raw) {
                                reverted_edit = true;
                                {
                                    let _lock =
                                        Flock::acquire(&self.dir.join("transcript.lock")).ok();
                                    write_atomic(&self.dir.join(TRANSCRIPT), &good_raw);
                                }
                                self.msgs = good_msgs;
                                self.disk = good_raw;
                                self.last_good_len = Some(self.disk.len());
                                self.pending.clear();
                                self.sub_session = None;
                                self.codex_turn_state = None;
                                self.codex_cookies.clear();
                                self.turn = self.turn.saturating_sub(1);
                                self.event(
                                    "transcript_edit_reverted",
                                    json!({"error": truncate(&e, 400)}),
                                );
                                self.push_msg(json!({
                                    "role": "user",
                                    "content": format!("[nib] reverted an external transcript.jsonl edit because the model API rejected it: {}", truncate(&e, 400))
                                }));
                                continue;
                            }
                        }
                    }
                    self.last_error = truncate(&e, 500).to_string();
                    self.event("stop", json!({"reason": reason, "error": self.last_error}));
                    // An overflow stops the agent in both modes. Any other failure leaves an
                    // open session as `stopped`, so the next message can simply continue it.
                    let status = if self.interactive && reason != "context_overflow" {
                        "stopped"
                    } else {
                        "errored"
                    };
                    self.save(status, Some(reason));
                    self.auto_rearm_wake(reason);
                    eprintln!("nib: model call failed: {}", self.last_error);
                    return 1;
                }
            };
            if self.interactive && streamed {
                println!();
            }
            let u = &resp["usage"];
            let cur_model = self.cfg["model"].as_str().unwrap_or("").to_string();
            let served_model = nonempty_model(&resp["model"]);
            self.model_served = served_model.clone();
            let turn_oc_meta = self.last_opencode_meta.take();
            if let Some(ref oc) = turn_oc_meta {
                if let Some(ref acct) = oc.account {
                    self.opencode_account = Some(acct.clone());
                }
                if let Some(p5) = oc.pct_5h {
                    self.opencode_5h_pct = Some(p5);
                }
                if let Some(pw) = oc.pct_wk {
                    self.opencode_wk_pct = Some(pw);
                }
                if let Some(bm) = oc.burn_multiplier {
                    self.opencode_burn_multiplier = Some(bm);
                }
            }
            let header_allowance = turn_oc_meta.as_ref().and_then(|m| m.allowance_usd);
            let tu = self.record_usage_with_allowance(&cur_model, u, header_allowance);
            let billing_source = u["opencode"]["billing_source"].as_str().map(str::to_string);
            let is_go_budget_turn = parse_opencode_go_model(&cur_model).is_some()
                || billing_source
                    .as_deref()
                    .is_some_and(|bs| bs.to_ascii_lowercase().starts_with("go"));
            run_budget_spend += if is_go_budget_turn && tu.opencode_allowance > 0.0 {
                tu.opencode_allowance
            } else {
                tu.cost
            };
            let finish = resp["choices"][0]["finish_reason"]
                .as_str()
                .unwrap_or("")
                .to_string();
            let m = &resp["choices"][0]["message"];
            let content = m["content"].as_str().unwrap_or("").to_string();
            let no_tools = self.cfg["no_tools"].as_bool() == Some(true);
            let mut calls = if no_tools {
                vec![]
            } else {
                m["tool_calls"].as_array().cloned().unwrap_or_default()
            };
            // Some small models write the tool call as text. Recover the command, or say nothing ran.
            let textual = !no_tools
                && calls.is_empty()
                && (content.contains("<function=") || content.contains("tool_call>"));
            if textual {
                if let Some(cmd) = text_call(&content) {
                    let args = json!({"command": cmd}).to_string();
                    calls.push(
                        json!({"id": format!("text-{}", self.turn), "type": "function",
                        "function": {"name": "bash", "arguments": args}}),
                    );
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
            if let Some(rr) = m["responses_reasoning"]
                .as_array()
                .filter(|a| !a.is_empty())
            {
                am["responses_reasoning"] = json!(rr);
            }
            if !calls.is_empty() {
                am["tool_calls"] = json!(calls);
            }
            let am_saved = am.clone();
            self.push_msg(am);
            let emit_assistant_ev = |ag: &Agent, text: &str| {
                let mut ev_data = json!({
                    "model": cur_model, "model_served": served_model, "content": text, "calls": calls.len(),
                    "in": tu.pi, "cached": tu.pc, "cache_write": tu.cw, "out": tu.po,
                    "cost_usd": tu.cost, "api_cost_usd": tu.api_cost, "cost_basis": tu.basis
                });
                if tu.opencode_allowance > 0.0 || billing_source.is_some() {
                    ev_data["opencode_allowance_usd"] = json!(tu.opencode_allowance);
                }
                if let Some(ref bs) = billing_source {
                    ev_data["billing_source"] = json!(bs);
                }
                if let Some(ref oc) = turn_oc_meta {
                    if let Some(ref acct) = oc.account {
                        ev_data["opencode_account"] = json!(acct);
                    }
                    if let Some(p5) = oc.pct_5h {
                        ev_data["opencode_5h_pct"] = json!(p5);
                    }
                    if let Some(pw) = oc.pct_wk {
                        ev_data["opencode_wk_pct"] = json!(pw);
                    }
                    if let Some(bm) = oc.burn_multiplier {
                        ev_data["opencode_burn_multiplier"] = json!(bm);
                    }
                }
                if !turn_effort.is_empty() {
                    ev_data["effort"] = json!(turn_effort);
                }
                ag.event("assistant", ev_data);
            };
            if !calls.is_empty() {
                emit_assistant_ev(self, &content);
            }
            if calls.is_empty() && textual {
                emit_assistant_ev(self, &content);
                self.push_msg(json!({"role": "user", "content":
                    "Your last reply wrote a tool call as text, so nothing ran. Call the bash tool, or reply in plain text if the task is done."}));
                continue;
            }
            // A reply cut off at the output-token limit is NOT a finished answer: the model ran
            // out of budget mid-thought (common for reasoning models whose hidden reasoning fills
            // the whole budget, leaving no content or tool call). Keep going instead of ending.
            if calls.is_empty() && finish == "length" {
                emit_assistant_ev(self, &content);
                self.event("truncated", json!({"finish_reason": finish}));
                self.push_msg(json!({"role": "user", "content":
                    "Your previous reply was cut off at the output token limit before you finished. Be concise: make the next bash tool call now, or reply in plain text only if the task is done."}));
                continue;
            }
            // An empty reply (no text, no tool call) is a provider hiccup, not an answer.
            if calls.is_empty() && content.trim().is_empty() && self.empties < 6 {
                emit_assistant_ev(self, &content);
                self.empties += 1;
                self.event("empty_reply", json!({"n": self.empties}));
                self.pop_msg();
                let cancel_flag = self.cancel.clone();
                let use_global = self.use_global_cancel;
                let _ = sleep_interruptible(
                    Duration::from_millis(10 * self.empties * self.retry_base_ms),
                    &|| cancel_flag.load(Ordering::SeqCst) || (use_global && is_global_cancelled()),
                );
                continue;
            }
            self.empties = 0;
            if !no_tools && calls.is_empty() && finish == "unstructured" && self.schema_nudges < 2 {
                emit_assistant_ev(self, &content);
                self.schema_nudges += 1;
                self.event("unstructured_reply", json!({"n": self.schema_nudges}));
                self.push_msg(json!({"role": "user", "content":
                    "Your last reply did not follow the required JSON tool-call schema, so nothing ran. To run a shell command, return tool_calls: [{\"name\":\"bash\",\"command\":\"...\"}] with content: \"\". If the task is done, return your final answer in content with tool_calls: []."}));
                continue;
            }
            if !no_tools
                && calls.is_empty()
                && looks_like_unrun_command(&content)
                && self.unrun_cmd_nudges < 1
            {
                emit_assistant_ev(self, &content);
                self.unrun_cmd_nudges += 1;
                self.event("unrun_command", json!({"n": self.unrun_cmd_nudges}));
                self.push_msg(json!({"role": "user", "content":
                    "Your last reply put a shell command in plain text instead of a bash tool call, so nothing ran. Call the bash tool to execute it, or reply briefly in plain text if the task is already finished."}));
                continue;
            }
            if calls.is_empty() {
                let now_u64 = now_ms() as u64;
                let wake_enabled = self.self_wake_enabled();
                let require_wake = !no_tools
                    && wake_enabled
                    && self.cfg["require_wake_decision"].as_bool() != Some(false);
                let wake_changed_on_disk = if !wake_enabled {
                    false
                } else {
                    let cur_wake = read_wake_state(&self.dir);
                    match (&run_start_wake, &cur_wake) {
                        (None, Some(w)) => w.wake_at_ms > now_u64,
                        (Some(_), None) => true,
                        (Some(before), Some(after)) => {
                            after.wake_at_ms > now_u64
                                && (before.token != after.token
                                    || before.set_at_ms != after.set_at_ms
                                    || before.wake_at_ms != after.wake_at_ms
                                    || before.reason != after.reason)
                        }
                        (None, None) => false,
                    }
                };
                let explicit_wake = wake_enabled
                    && (wake_touched_explicitly_since(&self.dir, run_start_events_len)
                        || wake_changed_on_disk);
                let parsed_decision = if !wake_enabled {
                    None
                } else {
                    parse_wake_decision_at(&content, now_u64)
                };

                // Enforce explicit stop-time wake decision unless already satisfied or explicitly disabled.
                if require_wake && !explicit_wake {
                    let needs_nudge = match &parsed_decision {
                        None => Some("missing"),
                        Some(WakeDecision::At { wake_at_ms, .. }) if *wake_at_ms <= now_u64 => {
                            Some("past")
                        }
                        _ => None,
                    };
                    if let Some(why) = needs_nudge {
                        if self.wake_decision_nudges < 2 {
                            emit_assistant_ev(self, &content);
                            self.wake_decision_nudges += 1;
                            let body_only = strip_trailing_wake_footer(&content, now_u64);
                            if !body_only.trim().is_empty() {
                                self.last_pre_wake_nudge_content = body_only;
                            }
                            if streamed {
                                if self.acp_sink.is_some() {
                                    self.emit_acp(json!({
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": {"type": "text", "text": "\n\n"}
                                    }));
                                } else if self.interactive {
                                    println!();
                                }
                            }
                            let now_iso = format_iso_utc(now_u64, false);
                            self.event(
                                "wake_decision_required",
                                json!({"n": self.wake_decision_nudges, "reason": why}),
                            );
                            let lead = if why == "past" {
                                format!(
                                    "[nib] Stop blocked: your `next wake:` timestamp is in the past (current UTC: {now_iso})."
                                )
                            } else {
                                format!(
                                    "[nib] Stop blocked: before ending your turn, decide whether to keep working now or when to wake up next (current UTC: {now_iso})."
                                )
                            };
                            self.push_msg(json!({
                                "role": "user",
                                "content": format!(
                                    "{lead}\n- If you can still make concrete progress toward your goal right now, do not stop yet — run your next bash tool call.\n- If you should pause and check back later, end your reply with a visible final line:\n  next wake: <ISO-8601 UTC or in <dur>> (reason: <short reason>)\n  (or run `nib wake --in <dur> --reason \"...\"`).\n- If you intentionally decide not to wake up again (task complete or waiting on human input), end your reply with a visible final line:\n  next wake: none (reason: <short reason>)\nKeep your concise final update above that final line."
                                )
                            }));
                            continue;
                        }
                    }
                }

                let mut final_content = content.clone();
                let mut content_enriched = false;
                let mut appended_footer: Option<String> = None;

                // If a post-nudge reply contained ONLY a bare wake footer, restore the substantive update above it.
                if parsed_decision.is_some()
                    && !self.last_pre_wake_nudge_content.is_empty()
                    && strip_trailing_wake_footer(&final_content, now_u64)
                        .trim()
                        .is_empty()
                {
                    final_content = format!(
                        "{}\n\n{}",
                        self.last_pre_wake_nudge_content.trim_end(),
                        final_content.trim()
                    );
                    content_enriched = true;
                }

                if wake_enabled {
                    match &parsed_decision {
                        Some(WakeDecision::At {
                            wake_at_ms,
                            reason,
                            was_relative,
                        }) => {
                            if *wake_at_ms > now_u64 {
                                if !explicit_wake {
                                    let _ = set_wake_state_in(
                                        &self.root,
                                        &self.state_dir,
                                        &self.name,
                                        *wake_at_ms,
                                        reason.as_deref(),
                                        true,
                                        "footer",
                                    );
                                }
                                let include_secs = wake_at_ms.saturating_sub(now_u64) < 120_000;
                                let wake_iso = format_iso_utc(*wake_at_ms, include_secs);
                                if *was_relative {
                                    let canonical = match reason
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        Some(r) => format!("next wake: {wake_iso} (reason: {r})"),
                                        None => format!("next wake: {wake_iso}"),
                                    };
                                    final_content = replace_trailing_wake_footer(
                                        &final_content,
                                        &canonical,
                                        now_u64,
                                    );
                                    content_enriched = true;
                                }
                                self.event(
                                    "wake_decision",
                                    json!({
                                        "decision": "at",
                                        "wake_at": wake_iso,
                                        "wake_at_ms": wake_at_ms,
                                        "reason": reason,
                                        "source": if explicit_wake { "explicit" } else { "footer" },
                                    }),
                                );
                            }
                        }
                        Some(WakeDecision::None { reason }) => {
                            if !explicit_wake {
                                let _ = clear_wake_state_in(
                                    &self.root,
                                    &self.state_dir,
                                    &self.name,
                                    "footer_none",
                                );
                            }
                            self.event(
                                "wake_decision",
                                json!({
                                    "decision": "none",
                                    "reason": reason,
                                    "source": if explicit_wake { "explicit" } else { "footer" },
                                }),
                            );
                        }
                        None => {
                            if explicit_wake {
                                if let Some(w) = read_wake_state(&self.dir) {
                                    if w.wake_at_ms > now_u64 {
                                        let footer = format_wake_line(&w, now_u64);
                                        if final_content.trim().is_empty() {
                                            final_content = footer.clone();
                                        } else {
                                            final_content =
                                                format!("{}\n\n{footer}", final_content.trim_end());
                                        }
                                        appended_footer = Some(footer);
                                        content_enriched = true;
                                        self.event(
                                            "wake_decision",
                                            json!({
                                                "decision": "at",
                                                "wake_at": w.wake_at,
                                                "wake_at_ms": w.wake_at_ms,
                                                "reason": w.reason,
                                                "source": "explicit",
                                            }),
                                        );
                                    }
                                } else {
                                    let footer = format_wake_none_line(Some("wake cleared"));
                                    if final_content.trim().is_empty() {
                                        final_content = footer.clone();
                                    } else {
                                        final_content =
                                            format!("{}\n\n{footer}", final_content.trim_end());
                                    }
                                    appended_footer = Some(footer);
                                    content_enriched = true;
                                    self.event(
                                        "wake_decision",
                                        json!({
                                            "decision": "none",
                                            "reason": "wake cleared",
                                            "source": "explicit",
                                        }),
                                    );
                                }
                            }
                        }
                    }
                }

                if content_enriched {
                    if let Some(last_msg) = self.msgs.last_mut() {
                        if last_msg["role"].as_str() == Some("assistant") {
                            last_msg["content"] = json!(final_content);
                        }
                    }
                    if let Some(last_pend) = self.pending.last_mut() {
                        if last_pend["role"].as_str() == Some("assistant") {
                            last_pend["content"] = json!(final_content);
                        }
                    }
                }

                self.apply_goal_marker(&final_content);
                emit_assistant_ev(self, &final_content);
                let mut stop_ev = json!({"reason": "done"});
                if content_enriched {
                    stop_ev["final_content"] = json!(final_content);
                }
                self.event("stop", stop_ev);
                if self.acp_sink.is_some() {
                    if !streamed {
                        if !final_content.trim().is_empty() {
                            self.emit_acp(json!({
                                "sessionUpdate": "agent_message_chunk",
                                "content": {"type": "text", "text": final_content}
                            }));
                        }
                    } else if let Some(footer) = appended_footer {
                        let chunk = if content.trim().is_empty() {
                            footer
                        } else {
                            format!("\n\n{footer}")
                        };
                        self.emit_acp(json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": chunk}
                        }));
                    }
                } else if self.interactive {
                    if !streamed && !final_content.trim().is_empty() {
                        outln!("{final_content}");
                    } else if streamed {
                        if let Some(footer) = appended_footer {
                            if content.trim().is_empty() {
                                outln!("{footer}");
                            } else {
                                outln!("\n\n{footer}");
                            }
                        }
                    }
                } else {
                    outln!("{final_content}");
                    eprintln!("nib: done {}", self.meter());
                }
                self.save("stopped", None);
                return 0;
            }
            self.schema_nudges = 0;
            self.unrun_cmd_nudges = 0;
            self.wake_decision_nudges = 0;
            self.last_pre_wake_nudge_content.clear();
            if !self.save("running", None) {
                return self.stop_bad_transcript();
            }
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
                let tool_name = f["name"].as_str().unwrap_or("");
                let mut out = if tool_name == "view_image" {
                    match self.load_image(&args) {
                        Ok((mime, b64, note)) => {
                            pending_images.push((mime, b64));
                            note
                        }
                        Err(e) => e,
                    }
                } else if tool_name == "bash" {
                    if args.is_null() {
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
                    }
                } else if tool_name == "advisor" && self.advisor_cfg().is_some() {
                    if !self.quiet && !self.interactive && self.acp_sink.is_none() {
                        eprintln!(
                            "$ advisor {}",
                            truncate(args["question"].as_str().unwrap_or(""), 200)
                        );
                    }
                    self.advisor_call(&args)
                } else if self.mcp.has_tool(tool_name) {
                    let mcp_args = match &f["arguments"] {
                        Value::String(s) if s.trim().is_empty() => json!({}),
                        _ => args.clone(),
                    };
                    if mcp_args.is_null() {
                        "error: arguments were not valid JSON".to_string()
                    } else {
                        let raw_preview = mcp_args.to_string();
                        if self.acp_sink.is_some() {
                            self.emit_acp(json!({
                                "sessionUpdate": "tool_call",
                                "toolCallId": call_id,
                                "title": format!("{tool_name}: {}", truncate(&raw_preview, 80)),
                                "kind": "execute",
                                "status": "in_progress",
                                "rawInput": mcp_args
                            }));
                        } else if !self.quiet && !self.interactive {
                            eprintln!("$ {tool_name} {}", truncate(&raw_preview, 200));
                        }
                        let timeout = Duration::from_secs(
                            self.cfg["timeout_s"].as_u64().unwrap_or(120).max(1),
                        );
                        let raw_out = match self.mcp.call_tool(tool_name, &mcp_args, timeout) {
                            Ok(s) => s,
                            Err(e) => format!("error: {e}"),
                        };
                        let max = self.cfg["output_max_chars"].as_u64().unwrap_or(32000) as usize;
                        if raw_out.len() > max {
                            self.bg += 1;
                            let out_path = self
                                .dir
                                .join("out")
                                .join(format!("{}-{}.log", self.turn, self.bg));
                            let _ = fs::write(&out_path, raw_out.as_bytes());
                            format_truncated_tool_output(raw_out.as_bytes(), max, &out_path)
                        } else {
                            strip_nul_bytes(&raw_out).into_owned()
                        }
                    }
                } else {
                    format!("error: unknown tool {}; tools are bash and view_image (plus configured MCP tools)", f["name"])
                };
                self.timing.tool_ms += t0.elapsed().as_millis() as u64;
                if self.acp_sink.is_some() {
                    let status = if out.contains("[exit ") || out.starts_with("error:") {
                        "failed"
                    } else {
                        "completed"
                    };
                    self.emit_acp(json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id,
                        "status": status,
                        "content": [{"type": "content", "content": {"type": "text", "text": out}}],
                        "rawOutput": {"output": out}
                    }));
                }
                if tool_name == "bash" {
                    let tool_ms = t0.elapsed().as_millis() as u64;
                    self.event("tool", json!({"command": args["command"], "ms": tool_ms, "bytes": out.len()}));
                    let bg = args["background"].as_bool().unwrap_or(false);
                    if let Some(hint) = slow_tool_hint(tool_ms, bg) {
                        out.push('\n');
                        out.push_str(&hint);
                    }
                } else {
                    self.event("tool", json!({"tool": tool_name, "ms": t0.elapsed().as_millis() as u64, "bytes": out.len()}));
                }
                if i + 1 == n {
                    out.push('\n');
                    out.push_str(&self.meter());
                }
                results.push((call["id"].clone(), out));
                if (self.interactive || self.use_global_cancel) && self.cancelled() {
                    break;
                }
            }
            // An edit made while the tools ran comes first; the results go after it.
            if !self.save("running", None) {
                return self.stop_bad_transcript();
            }
            if let Some(warn) = self.context_warning_text() {
                if let Some((_, last_out)) = results.last_mut() {
                    last_out.push('\n');
                    last_out.push_str(&warn);
                }
            }
            if let Some(note) = self.queue_notice_text() {
                if let Some((_, last_out)) = results.last_mut() {
                    last_out.push('\n');
                    last_out.push_str(&note);
                }
            }
            let inflight = self
                .msgs
                .last()
                .and_then(|m| m["tool_calls"].as_array())
                .is_some_and(|tcs| {
                    calls
                        .iter()
                        .all(|c| tcs.iter().any(|tc| tc["id"] == c["id"]))
                });
            if !inflight {
                self.push_msg(am_saved);
            }
            for (id, out) in results {
                self.push_msg(json!({"role": "tool", "tool_call_id": id, "content": out}));
            }
            if !pending_images.is_empty() {
                // tool messages carry text only, so images ride in a user message right after them
                let mut parts =
                    vec![json!({"type": "text", "text": "[nib] image(s) from view_image:"})];
                for (mime, b64) in pending_images {
                    parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:{mime};base64,{b64}")}}));
                }
                self.push_msg(json!({"role": "user", "content": parts}));
            }
            if self.handle_interrupt() {
                return 130;
            }
            if !self.quiet && !self.interactive {
                eprintln!("{}", self.meter());
                if let Some(warn) = self.context_warning_text() {
                    eprintln!("{warn}");
                }
                if let Some(note) = self.queue_notice_text() {
                    eprintln!("{note}");
                }
            }
        }
    }
}

fn agents_dir_in(state_dir: &Path) -> PathBuf {
    state_dir.join("agents")
}

#[allow(dead_code)]
fn agents_dir(root: &Path) -> PathBuf {
    agents_dir_in(&root.join(".nib"))
}

fn alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(unix)]
    {
        rustix::process::Pid::from_raw(pid as i32)
            .is_some_and(|p| rustix::process::test_kill_process(p).is_ok())
    }
    #[cfg(windows)]
    {
        u32::try_from(pid)
            .is_ok_and(|p| process_alive::state(process_alive::Pid::from(p)).is_alive())
    }
}

fn read_meta(dir: &Path) -> Value {
    fs::read_to_string(dir.join("meta.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

/// The reader's rule for one registry line: `running` with a dead pid is `errored`.
fn registry_fix(entry: &mut Value) {
    if entry["status"] == "running" && !alive(entry["pid"].as_i64().unwrap_or(0)) {
        entry["status"] = json!("errored");
        entry["reason"] = json!("died");
    }
}

/// The registry line for `name`, or none when the agent is not registered.
fn registry_entry(registry: &Path, name: &str) -> Option<Value> {
    let text = fs::read_to_string(registry).ok()?;
    text.lines().find_map(|l| {
        let mut v = serde_json::from_str::<Value>(l).ok()?;
        (v["name"].as_str() == Some(name)).then(|| {
            registry_fix(&mut v);
            v
        })
    })
}

/// Write `entry` into `.nib/agents.jsonl` under `agents.lock`: it replaces the
/// line with the same name, or is appended. The same pass marks every other
/// `running` line whose process is gone as `errored`. A line nib cannot parse is kept.
fn registry_set(registry: &Path, entry: &Value) {
    let _lock = Flock::acquire(&registry.with_file_name("agents.lock"));
    let lines: Vec<String> = fs::read_to_string(registry)
        .map(|t| {
            t.lines()
                .filter(|l| !l.trim().is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let name = entry["name"].as_str().unwrap_or("");
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 1);
    let mut replaced = false;
    for line in lines {
        match serde_json::from_str::<Value>(&line) {
            Ok(mut v) => {
                registry_fix(&mut v);
                if v["name"].as_str() == Some(name) && !replaced {
                    out.push(entry.to_string());
                    replaced = true;
                } else {
                    out.push(v.to_string());
                }
            }
            Err(_) => out.push(line),
        }
    }
    if !replaced {
        out.push(entry.to_string());
    }
    write_atomic(registry, &format!("{}\n", out.join("\n")));
}

/// True while the agent's process is alive.
fn is_running(registry: &Path, name: &str) -> bool {
    registry_entry(registry, name).is_some_and(|v| v["status"] == "running")
}

fn expand_skill_dir(root: &Path, home: Option<&Path>, raw: &str) -> Option<PathBuf> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(rest) = t.strip_prefix("~/").or_else(|| t.strip_prefix("~\\")) {
        return home.map(|h| h.join(rest));
    }
    let p = PathBuf::from(t);
    if p.is_absolute() {
        Some(p)
    } else {
        Some(root.join(p))
    }
}

fn collect_skill_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || !dir.is_dir() {
        return;
    }
    let skill_md = dir.join("SKILL.md");
    if depth > 0 && skill_md.is_file() {
        out.push(skill_md);
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut children: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    children.sort();
    for child in children {
        if child.file_name().and_then(|n| n.to_str()) == Some(".git") {
            continue;
        }
        collect_skill_files(&child, depth + 1, out);
    }
}

/// Skills are plain folders containing `SKILL.md` (including nested `**/SKILL.md`)
/// with optional `name:` and `description:` frontmatter lines. Only one line per
/// skill reaches the model; it reads the file itself when the work matches.
/// Project skills and explicit configured skill folders shadow home skills of the same name.
fn find_skills_in(
    root: &Path,
    state_dir: &Path,
    home: Option<&Path>,
    extra_cfg: &Value,
) -> Vec<(String, String, PathBuf)> {
    let mut out: Vec<(String, String, PathBuf)> = vec![];
    let mut dirs = Vec::new();
    match extra_cfg {
        Value::String(s) if s.trim() != "off" => {
            let seps: &[char] = if cfg!(windows) {
                &[',', ';']
            } else {
                &[',', ':']
            };
            for part in s.split(seps) {
                if let Some(p) = expand_skill_dir(root, home, part) {
                    dirs.push(p);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str().filter(|s| s.trim() != "off") {
                    if let Some(p) = expand_skill_dir(root, home, s) {
                        dirs.push(p);
                    }
                }
            }
        }
        _ => {}
    }
    dirs.push(root.join(".agents").join("skills"));
    let default_state = root.join(".nib");
    dirs.push(default_state.join("skills"));
    if state_dir != default_state {
        dirs.push(state_dir.join("skills"));
    }
    dirs.push(root.join(".claude").join("skills"));
    if let Some(h) = home {
        dirs.push(h.join(".agents").join("skills"));
        dirs.push(h.join(".nib").join("skills"));
        dirs.push(h.join(".config").join("nib").join("skills"));
    }
    for d in dirs {
        let mut skill_files = vec![];
        collect_skill_files(&d, 0, &mut skill_files);
        let mut found = vec![];
        for p in skill_files {
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            let mut name = p
                .parent()
                .and_then(Path::file_name)
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            let mut desc = String::new();
            if let Some(fm) = text
                .strip_prefix("---")
                .and_then(|t| t.split("\n---").next())
            {
                for l in fm.lines() {
                    if let Some(v) = l.strip_prefix("name:") {
                        let clean = v.trim().trim_matches('"').trim_matches('\'');
                        if !clean.is_empty() {
                            name = clean.to_string();
                        }
                    } else if let Some(v) = l.strip_prefix("description:") {
                        desc = v.trim().trim_matches('"').trim_matches('\'').to_string();
                    }
                }
            }
            if desc.is_empty() {
                desc = text
                    .lines()
                    .find(|l| !l.trim().is_empty() && !l.starts_with("---") && !l.starts_with('#'))
                    .unwrap_or("")
                    .trim()
                    .to_string();
            }
            if !name.is_empty()
                && !out.iter().any(|s| s.0 == name)
                && !found
                    .iter()
                    .any(|s: &(String, String, PathBuf)| s.0 == name)
            {
                found.push((name, truncate(&desc, 300), p));
            }
        }
        found.sort();
        out.extend(found);
    }
    out
}

#[allow(dead_code)]
fn find_skills_with(
    root: &Path,
    home: Option<&Path>,
    extra_cfg: &Value,
) -> Vec<(String, String, PathBuf)> {
    find_skills_in(root, &root.join(".nib"), home, extra_cfg)
}

#[cfg(test)]
fn find_skills(root: &Path, home: Option<&Path>) -> Vec<(String, String, PathBuf)> {
    find_skills_with(root, home, &Value::Null)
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

/// Write `.nib/AGENTS.md` inside `state_dir` on first use. A file that exists is never touched.
fn write_nib_agents_md_in(state_dir: &Path) {
    let p = state_dir.join("AGENTS.md");
    if p.exists() {
        return; // never clobber a project's edits
    }
    if let Some(d) = p.parent() {
        let _ = fs::create_dir_all(d);
    }
    let _ = fs::write(p, NIB_AGENTS_MD);
}

#[allow(dead_code)]
fn write_nib_agents_md(root: &Path) {
    write_nib_agents_md_in(&root.join(".nib"));
}

fn agents_depth_from_env() -> usize {
    env::var("AGENTS_DEPTH")
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(3)
}

fn read_rule_file(dir: &Path) -> Option<(PathBuf, String)> {
    for fname in ["AGENTS.md", "CLAUDE.md"] {
        let p = dir.join(fname);
        if let Ok(raw) = fs::read_to_string(&p) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some((p, trimmed.to_string()));
            }
        }
    }
    None
}

fn push_rule_file(path: &Path, body: String, seen: &mut Vec<PathBuf>, out: &mut Vec<String>) {
    let key = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen.contains(&key) {
        seen.push(key);
        out.push(body);
    }
}

/// Strip daemon/self-wake bullets from the unmodified stock `.nib/AGENTS.md` in single-shot mode.
/// Custom user/project edits to `.nib/AGENTS.md` are always preserved verbatim.
fn sanitize_nib_agents_md_for_single_shot(body: &str) -> String {
    if body.trim() != NIB_AGENTS_MD.trim() {
        return body.to_string();
    }
    body.lines()
        .filter(|line| {
            let t = line.trim_start();
            !t.starts_with("- **Self-Wake & Required Stop-Wake Decision**:")
                && !t.starts_with("- **Idle is stopped**:")
                && !t.starts_with("- **No repeatable crons (one-shot wake only)**:")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Rules hierarchy (Agents Standard + nib layers), general to specific.
/// Read again on every model step so edits take effect immediately.
fn agents_md_block_in(
    root: &Path,
    state_dir: &Path,
    cwd: &Path,
    agent_dir: &Path,
    home: Option<&Path>,
    depth: usize,
) -> String {
    agents_md_block_in_mode(root, state_dir, cwd, agent_dir, home, depth, false)
}

fn agents_md_block_in_mode(
    root: &Path,
    state_dir: &Path,
    cwd: &Path,
    agent_dir: &Path,
    home: Option<&Path>,
    depth: usize,
    single_shot: bool,
) -> String {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    if depth >= 1 {
        if let Some(h) = home {
            if let Some((p, body)) = read_rule_file(&h.join(".agents")) {
                push_rule_file(&p, body, &mut seen, &mut out);
            }
        }
    }
    if depth >= 2 {
        let llms = root.join("llms.txt");
        if let Ok(raw) = fs::read_to_string(&llms) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                push_rule_file(&llms, trimmed.to_string(), &mut seen, &mut out);
            }
        }
        if let Some((p, body)) = read_rule_file(&root.join(".agents")) {
            push_rule_file(&p, body, &mut seen, &mut out);
        }
    }
    if depth >= 3 {
        if let Some((p, body)) = read_rule_file(root) {
            push_rule_file(&p, body, &mut seen, &mut out);
        }
        let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let canon_cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        if let Ok(rel) = canon_cwd.strip_prefix(&canon_root) {
            let comps: Vec<_> = rel
                .components()
                .filter(|c| matches!(c, std::path::Component::Normal(_)))
                .collect();
            if !comps.is_empty() {
                if depth >= 4 && comps.len() > 1 {
                    let inter_limit = depth - 3;
                    let mut cur = canon_root.clone();
                    for comp in comps[..comps.len() - 1].iter().take(inter_limit) {
                        cur.push(comp);
                        if let Some((p, body)) = read_rule_file(&cur) {
                            push_rule_file(&p, body, &mut seen, &mut out);
                        }
                    }
                }
                if let Some((p, body)) = read_rule_file(&canon_cwd) {
                    push_rule_file(&p, body, &mut seen, &mut out);
                }
            }
        }
    }
    if let Ok(raw) = fs::read_to_string(root.join(".nib/AGENTS.md")) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let body = if single_shot {
                sanitize_nib_agents_md_for_single_shot(trimmed)
            } else {
                trimmed.to_string()
            };
            push_rule_file(&root.join(".nib/AGENTS.md"), body, &mut seen, &mut out);
        }
    }
    if state_dir != root.join(".nib") {
        let state_agents = state_dir.join("AGENTS.md");
        if let Ok(raw) = fs::read_to_string(&state_agents) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let body = if single_shot {
                    sanitize_nib_agents_md_for_single_shot(trimmed)
                } else {
                    trimmed.to_string()
                };
                push_rule_file(&state_agents, body, &mut seen, &mut out);
            }
        }
    }
    if !agent_dir.as_os_str().is_empty() {
        if let Some((p, body)) = read_rule_file(agent_dir) {
            push_rule_file(&p, body, &mut seen, &mut out);
        }
    }
    if out.is_empty() {
        String::new()
    } else {
        format!("{}\n\n", out.join("\n\n"))
    }
}

#[allow(dead_code)]
fn agents_md_block_with(
    root: &Path,
    cwd: &Path,
    agent_dir: &Path,
    home: Option<&Path>,
    depth: usize,
) -> String {
    agents_md_block_in(root, &root.join(".nib"), cwd, agent_dir, home, depth)
}

#[cfg(test)]
#[allow(dead_code)]
fn agents_md_block(root: &Path) -> String {
    agents_md_block_with(
        root,
        root,
        &PathBuf::new(),
        home_dir().as_deref(),
        agents_depth_from_env(),
    )
}

/// Open the agent in `dir`: its transcript as last saved, the running totals
/// from its meter and the model it last used. A transcript that does not parse
/// is an error, so a bad edit never turns into a fresh conversation.
#[allow(clippy::too_many_arguments)]
fn open_agent_with_state(
    root: &Path,
    state_dir: &Path,
    dir: PathBuf,
    registered: bool,
    cfg: Value,
    parent: Option<String>,
    interactive: bool,
    use_global_cancel: bool,
) -> Result<Agent, String> {
    let name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let tpath = dir.join(TRANSCRIPT);
    let (disk, msgs) = match read_transcript(&tpath, "") {
        Ok(None) => {
            let legacy = dir.join("transcript.json");
            if legacy.is_file() {
                let raw_legacy = fs::read_to_string(&legacy).unwrap_or_default();
                if let Ok(arr) = serde_json::from_str::<Vec<Value>>(&raw_legacy) {
                    if arr
                        .iter()
                        .all(|m| m["role"].as_str().is_some_and(|r| !r.trim().is_empty()))
                        && !arr.is_empty()
                    {
                        let jsonl = transcript_to_jsonl(&arr);
                        let _ = fs::create_dir_all(&dir);
                        write_atomic(&tpath, &jsonl);
                        (jsonl, arr)
                    } else {
                        (String::new(), vec![])
                    }
                } else {
                    (String::new(), vec![])
                }
            } else {
                (String::new(), vec![])
            }
        }
        Ok(Some((raw, msgs))) => (raw, msgs),
        Err(why) => {
            return Err(format!(
                "{} does not parse ({why}). Fix that line, or remove the file to start a fresh conversation",
                tpath.display()
            ));
        }
    };
    let registry: PathBuf = if registered {
        state_dir.join("agents.jsonl")
    } else {
        PathBuf::new()
    };
    let prev_meta = if msgs.is_empty() {
        Value::Null
    } else {
        read_meta(&dir)
    };
    // A reloaded session keeps the parent recorded in its meter, so a ping from
    // a peer never reparents it. To reparent a stopped agent, edit `parent` in
    // its meta.json; the next run keeps the new value.
    let parent = prev_meta["parent"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or(parent);
    let prev_task = if msgs.is_empty() {
        String::new()
    } else {
        registry_entry(&registry, &name)
            .and_then(|v| v["task"].as_str().map(String::from))
            .unwrap_or_default()
    };
    let mut by_model: BTreeMap<String, ModelStats> = BTreeMap::new();
    if let Some(bm) = prev_meta["by_model"].as_object() {
        for (m, v) in bm {
            by_model.insert(
                m.clone(),
                ModelStats {
                    turns: v["turns"].as_u64().unwrap_or(0),
                    tok_in: v["tok_in"].as_u64().unwrap_or(0),
                    tok_cached: v["tok_cached"].as_u64().unwrap_or(0),
                    tok_cache_write: v["tok_cache_write"].as_u64().unwrap_or(0),
                    tok_out: v["tok_out"].as_u64().unwrap_or(0),
                    cost_usd: v["cost_usd"].as_f64().unwrap_or(0.0),
                    api_cost_usd: v["api_cost_usd"]
                        .as_f64()
                        .unwrap_or_else(|| v["cost_usd"].as_f64().unwrap_or(0.0)),
                    opencode_allowance_usd: v["opencode_allowance_usd"].as_f64().unwrap_or(0.0),
                },
            );
        }
    }
    let model_switches = prev_meta["model_switches"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut edit_history = prev_meta["edit_history"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if edit_history.len() > MAX_EDIT_HISTORY {
        let excess = edit_history.len() - MAX_EDIT_HISTORY;
        edit_history.drain(..excess);
    }
    let edit_count = prev_meta["edit_count"]
        .as_u64()
        .unwrap_or(edit_history.len() as u64);
    let color = interactive
        && ((io::stdout().is_terminal() && env::var("NO_COLOR").is_err())
            || env::var("NIB_COLOR").is_ok_and(|v| v == "1"));
    let quiet = !interactive && env::var("NIB_QUIET").is_ok();
    let mcp = if cfg["no_tools"].as_bool() == Some(true) || cfg["mcp"].as_str() == Some("off") {
        mcp::McpManager::default()
    } else {
        let timeout =
            Duration::from_secs(cfg["request_timeout_s"].as_u64().unwrap_or(60).clamp(1, 60));
        mcp::McpManager::from_env(root, home_dir().as_deref(), timeout)
    };
    let codex_session_id = prev_meta["codex_session_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| new_uuid_v4(&dir));
    let (init_goal, init_goal_status, _) = read_goal_state(&dir, &name);
    let init_wake = read_wake_state(&dir);
    let effort_escalation_logged = has_event_kind(&dir, "effort_escalated");
    let mut agent = Agent {
        dir,
        root: root.to_path_buf(),
        state_dir: state_dir.to_path_buf(),
        cwd: root.to_path_buf(),
        name,
        registry,
        cfg,
        msgs,
        disk,
        last_good_len: None,
        pending: vec![],
        turn: prev_meta["turn"].as_u64().unwrap_or(0),
        timing: Timing::from_meta(&prev_meta),
        queue_notice_ms: 0,
        run_queued_ms: 0,
        last_queue_wait_s: 0,
        tok_in: prev_meta["tok_in"].as_u64().unwrap_or(0),
        tok_out: prev_meta["tok_out"].as_u64().unwrap_or(0),
        tok_cached: prev_meta["tok_cached"].as_u64().unwrap_or(0),
        tok_cache_write: prev_meta["tok_cache_write"].as_u64().unwrap_or(0),
        empties: 0,
        schema_nudges: 0,
        unrun_cmd_nudges: 0,
        wake_decision_nudges: 0,
        last_pre_wake_nudge_content: String::new(),
        ctx: prev_meta["ctx"].as_u64().unwrap_or(0),
        compacted_since_usage: false,
        cost: prev_meta["cost_usd"].as_f64().unwrap_or(0.0),
        api_cost: prev_meta["api_cost_usd"]
            .as_f64()
            .unwrap_or_else(|| prev_meta["cost_usd"].as_f64().unwrap_or(0.0)),
        opencode_allowance_usd: prev_meta["opencode_allowance_usd"].as_f64().unwrap_or(0.0),
        cost_basis: prev_meta["cost_basis"].as_str().unwrap_or("").to_string(),
        opencode_account: prev_meta["opencode_account"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from),
        opencode_5h_pct: prev_meta["opencode_5h_pct"]
            .as_f64()
            .filter(|v| v.is_finite()),
        opencode_wk_pct: prev_meta["opencode_wk_pct"]
            .as_f64()
            .filter(|v| v.is_finite()),
        opencode_burn_multiplier: prev_meta["opencode_burn_multiplier"]
            .as_f64()
            .filter(|v| v.is_finite()),
        last_opencode_meta: None,
        parent,
        task: prev_task,
        goal: init_goal,
        goal_status: init_goal_status,
        next_wake_at: init_wake.as_ref().map(|w| w.wake_at.clone()),
        next_wake_at_ms: init_wake.as_ref().map(|w| w.wake_at_ms),
        next_wake_reason: init_wake.as_ref().and_then(|w| w.reason.clone()),
        started_ms: prev_meta["started"]
            .as_u64()
            .filter(|&s| s > 0)
            .unwrap_or_else(|| now_ms() as u64),
        last_error: String::new(),
        model_served: nonempty_model(&prev_meta["model_served"]),
        by_model,
        model_switches,
        edit_count,
        edit_history,
        start: Instant::now(),
        bg: 0,
        quiet,
        interactive,
        ephemeral: false,
        single_shot: false,
        color,
        cancel: Arc::new(AtomicBool::new(false)),
        use_global_cancel,
        retry_base_ms: 1000,
        last_cmd: String::new(),
        repeats: 0,
        acp_sink: None,
        work_dir: None,
        mcp,
        sub_session: None,
        agy_proc: None,
        codex_session_id,
        codex_turn_state: None,
        codex_cookies: BTreeMap::new(),
        codex_http: None,
        effort_escalation_logged,
    };
    let cur_model = agent.cfg["model"].as_str().unwrap_or("").to_string();
    let prev_model = prev_meta["model"].as_str().unwrap_or("").to_string();
    if !prev_model.is_empty() && !cur_model.is_empty() && prev_model != cur_model {
        agent.record_model_switch(&prev_model, &cur_model, "resume");
    }
    Ok(agent)
}

#[allow(dead_code)]
fn open_agent(
    root: &Path,
    dir: PathBuf,
    registered: bool,
    cfg: Value,
    parent: Option<String>,
    interactive: bool,
    use_global_cancel: bool,
) -> Result<Agent, String> {
    open_agent_with_state(
        root,
        &root.join(".nib"),
        dir,
        registered,
        cfg,
        parent,
        interactive,
        use_global_cancel,
    )
}

/// An agent that saves nothing: a task run without `-n` under `no_tools`.
fn open_ephemeral_agent_with_state(
    root: &Path,
    state_dir: &Path,
    dir: PathBuf,
    cfg: Value,
) -> Agent {
    let name = dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let quiet = env::var("NIB_QUIET").is_ok();
    Agent {
        dir,
        root: root.to_path_buf(),
        state_dir: state_dir.to_path_buf(),
        cwd: root.to_path_buf(),
        name,
        registry: PathBuf::new(),
        cfg,
        msgs: vec![],
        disk: String::new(),
        last_good_len: None,
        pending: vec![],
        turn: 0,
        timing: Timing::default(),
        queue_notice_ms: 0,
        run_queued_ms: 0,
        last_queue_wait_s: 0,
        tok_in: 0,
        tok_out: 0,
        tok_cached: 0,
        tok_cache_write: 0,
        empties: 0,
        schema_nudges: 0,
        unrun_cmd_nudges: 0,
        wake_decision_nudges: 0,
        last_pre_wake_nudge_content: String::new(),
        ctx: 0,
        compacted_since_usage: false,
        cost: 0.0,
        api_cost: 0.0,
        opencode_allowance_usd: 0.0,
        cost_basis: String::new(),
        opencode_account: None,
        opencode_5h_pct: None,
        opencode_wk_pct: None,
        opencode_burn_multiplier: None,
        last_opencode_meta: None,
        parent: None,
        task: String::new(),
        goal: None,
        goal_status: None,
        next_wake_at: None,
        next_wake_at_ms: None,
        next_wake_reason: None,
        started_ms: now_ms() as u64,
        last_error: String::new(),
        model_served: None,
        by_model: BTreeMap::new(),
        model_switches: vec![],
        edit_count: 0,
        edit_history: vec![],
        start: Instant::now(),
        bg: 0,
        quiet,
        interactive: false,
        ephemeral: true,
        single_shot: true,
        color: false,
        cancel: Arc::new(AtomicBool::new(false)),
        use_global_cancel: false,
        retry_base_ms: 1000,
        last_cmd: String::new(),
        repeats: 0,
        acp_sink: None,
        work_dir: None,
        mcp: mcp::McpManager::default(),
        sub_session: None,
        agy_proc: None,
        codex_session_id: String::new(),
        codex_turn_state: None,
        codex_cookies: BTreeMap::new(),
        codex_http: None,
        effort_escalation_logged: false,
    }
}

#[allow(dead_code)]
fn open_ephemeral_agent(root: &Path, dir: PathBuf, cfg: Value) -> Agent {
    open_ephemeral_agent_with_state(root, &root.join(".nib"), dir, cfg)
}

fn check_model_configured(cfg: &Value) {
    if cfg["model"].as_str().unwrap_or("").is_empty()
        && parse_model_cmd(&cfg["model_cmd"]).is_none()
    {
        die("no model set. Pass -m MODEL, set NIB_MODEL, or set an API key:\n  nib -m opencode-go/deepseek-v4.1-flash \"fix tests\" (OpenCode Go)\n  SAIL_API_KEY=...       NIB_MODEL=deepseek-ai/DeepSeek-V4.1-Flash-1214 nib \"fix tests\" (Sail flex)\n  ANTHROPIC_API_KEY=...  NIB_MODEL=claude-sonnet-5-5 nib \"fix tests\"\n  OPENAI_API_KEY=...     NIB_MODEL=gpt-6.2-astra nib \"fix tests\"\n  OPENROUTER_API_KEY=... NIB_MODEL=anthropic/claude-opus-5-5 nib \"fix tests\"\n  ZAI_API_KEY=...        NIB_MODEL=glm-5.4 nib \"fix tests\"\n  NIB_API_BASE=http://127.0.0.1:11434/v1 NIB_MODEL=qwen3 nib \"fix tests\"\n  (Claude Code, Codex and Antigravity subscription prefixes claude/*, agy/*, codex/* are refused since v0.3.6; see README Providers.)");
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
            for k in [
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "ANTHROPIC_BASE_URL",
            ] {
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
            c.stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }
        _ => false,
    }
}

fn real_probe_ollama(host: &str) -> Vec<String> {
    let url = format!("{}/api/tags", host.trim_end_matches('/'));
    let agent = http_agent().timeout(Duration::from_millis(300)).build();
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
    let claude_ready = claude_bin
        .as_ref()
        .is_some_and(|b| claude_file_auth || check_cli_auth("claude", b));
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
                DetectedModel {
                    id: "claude/claude-opus-5-5".into(),
                    provider: "claude".into(),
                    label: "Claude Opus 5.5 via Claude subscription".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
                DetectedModel {
                    id: "claude/claude-sonnet-5-5".into(),
                    provider: "claude".into(),
                    label: "Claude Sonnet 5.5 via Claude subscription".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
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
            || h.join(".gemini/antigravity-cli/jetski_state.pbtxt")
                .is_file()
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
                DetectedModel {
                    id: "agy/gemini-4-carbon".into(),
                    provider: "agy".into(),
                    label: "Gemini 4 Carbon via Antigravity".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
                DetectedModel {
                    id: "agy/gemini-4-neon".into(),
                    provider: "agy".into(),
                    label: "Gemini 4 Neon via Antigravity".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
                DetectedModel {
                    id: "agy/claude-opus-5-5".into(),
                    provider: "agy".into(),
                    label: "Claude Opus 5.5 via Antigravity".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
                DetectedModel {
                    id: "agy/claude-sonnet-5-5".into(),
                    provider: "agy".into(),
                    label: "Claude Sonnet 5.5 via Antigravity".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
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
    let codex_ready = codex_bin
        .as_ref()
        .is_some_and(|b| codex_file_auth || check_cli_auth("codex", b));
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
                DetectedModel {
                    id: "codex/gpt-6.2-astra".into(),
                    provider: "codex".into(),
                    label: "GPT-6.2-astra via Codex subscription".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
                DetectedModel {
                    id: "codex/gpt-6.2-sol".into(),
                    provider: "codex".into(),
                    label: "GPT-6.2-sol via Codex subscription".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
            ]
        } else {
            vec![]
        },
    });

    // 4. OpenCode Go subscription
    let opencode_go_target = resolve_opencode_go_target_with(get_env, now_ms() as i64);
    let opencode_go_ready = opencode_go_target.is_ok();
    let opencode_go_detail = match &opencode_go_target {
        Ok((_, a, _)) => format!("authenticated via {}", a.source),
        Err(_) => "run `opencode auth login opencode --method device` or set OPENCODE_API_KEY / OPENCODE_ROUTER_URL".into(),
    };
    out.push(DetectedProvider {
        id: "opencode-go".into(),
        name: "OpenCode Go".into(),
        ready: opencode_go_ready,
        detail: opencode_go_detail,
        models: if opencode_go_ready {
            vec![
                DetectedModel {
                    id: "opencode-go/deepseek-v4.1-flash".into(),
                    provider: "opencode-go".into(),
                    label: "DeepSeek V4.1 Flash via OpenCode Go".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
                DetectedModel {
                    id: "opencode-go/deepseek-v4-pro".into(),
                    provider: "opencode-go".into(),
                    label: "DeepSeek V4 Pro via OpenCode Go".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
                DetectedModel {
                    id: "opencode-go/glm-5.4".into(),
                    provider: "opencode-go".into(),
                    label: "GLM-5.4 via OpenCode Go".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
                DetectedModel {
                    id: "opencode-go/claude-haiku-5-5".into(),
                    provider: "opencode-go".into(),
                    label: "Claude Haiku 5.5 via OpenCode Go".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
                DetectedModel {
                    id: "opencode-go/gpt-6-luna".into(),
                    provider: "opencode-go".into(),
                    label: "GPT-6 Luna via OpenCode Go".into(),
                    api_base: None,
                    api_key_env: None,
                    api_format: None,
                },
            ]
        } else {
            vec![]
        },
    });

    // 5-10. API Key providers
    struct ApiSpec<'a> {
        id: &'a str,
        name: &'a str,
        env_key: &'a str,
        base: &'a str,
        fmt: &'a str,
        models: &'a [(&'a str, &'a str)],
    }
    let api_specs: &[ApiSpec<'_>] = &[
        ApiSpec {
            id: "openrouter",
            name: "OpenRouter",
            env_key: "OPENROUTER_API_KEY",
            base: "https://openrouter.ai/api/v1",
            fmt: "openai",
            models: &[
                ("anthropic/claude-opus-5-5", "Claude Opus 5.5 on OpenRouter"),
                (
                    "anthropic/claude-sonnet-5-5",
                    "Claude Sonnet 5.5 on OpenRouter",
                ),
                ("openai/gpt-6.2-astra", "GPT-6.2-astra on OpenRouter"),
                ("google/gemini-4-carbon", "Gemini 4 Carbon on OpenRouter"),
            ],
        },
        ApiSpec {
            id: "anthropic",
            name: "Anthropic API",
            env_key: "ANTHROPIC_API_KEY",
            base: "https://api.anthropic.com/v1",
            fmt: "anthropic",
            models: &[
                ("claude-opus-5-5", "Claude Opus 5.5 direct API"),
                ("claude-sonnet-5-5", "Claude Sonnet 5.5 direct API"),
            ],
        },
        ApiSpec {
            id: "openai",
            name: "OpenAI API",
            env_key: "OPENAI_API_KEY",
            base: "https://api.openai.com/v1",
            fmt: "openai",
            models: &[("gpt-6.2-astra", "GPT-6.2-astra direct API")],
        },
        ApiSpec {
            id: "gemini",
            name: "Gemini API",
            env_key: "GEMINI_API_KEY",
            base: "https://generativelanguage.googleapis.com/v1beta/openai",
            fmt: "openai",
            models: &[("gemini-4-carbon", "Gemini 4 Carbon API")],
        },
        ApiSpec {
            id: "deepseek",
            name: "DeepSeek API",
            env_key: "DEEPSEEK_API_KEY",
            base: "https://api.deepseek.com/v1",
            fmt: "openai",
            models: &[
                ("deepseek-chat", "DeepSeek Chat"),
                ("deepseek-reasoner", "DeepSeek Reasoner"),
            ],
        },
        ApiSpec {
            id: "zai",
            name: "Z.ai / GLM",
            env_key: "ZAI_API_KEY",
            base: "https://api.z.ai/api/coding/paas/v4",
            fmt: "openai",
            models: &[("glm-5.4", "GLM 5.4 Coding Plan")],
        },
    ];
    for spec in api_specs {
        let ready = has_env(spec.env_key);
        out.push(DetectedProvider {
            id: spec.id.into(),
            name: spec.name.into(),
            ready,
            detail: if ready {
                format!("{} set", spec.env_key)
            } else {
                format!("set {}", spec.env_key)
            },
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

    // 10. Custom entries from ~/.agents/providers.txt
    for cp in load_providers_txt(home) {
        if out.iter().any(|p| p.id.eq_ignore_ascii_case(&cp.name)) {
            continue;
        }
        let ready = cp.api_key_env.is_empty() || has_env(&cp.api_key_env);
        let detail = if cp.api_key_env.is_empty() {
            format!("{} (no auth env)", cp.base_url)
        } else if ready {
            format!("{} ({} set)", cp.base_url, cp.api_key_env)
        } else {
            format!("{} (set {})", cp.base_url, cp.api_key_env)
        };
        out.push(DetectedProvider {
            id: cp.name.clone(),
            name: format!("{} (providers.txt)", cp.name),
            ready,
            detail,
            models: Vec::new(),
        });
    }

    // 11. Local Ollama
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
    providers
        .iter()
        .filter(|p| p.ready)
        .flat_map(|p| p.models.iter().cloned())
        .collect()
}

fn apply_model_choice(cfg: &mut Value, choice: &DetectedModel) {
    let prev = cfg["model"].as_str().unwrap_or("").to_string();
    cfg["model"] = json!(choice.id);
    if cfg["context_window"].as_u64() == Some(inferred_context_window(&prev)) {
        cfg["context_window"] = json!(inferred_context_window(&choice.id));
    }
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
    resolve_provider_with(
        cfg,
        &|k| env::var(k).is_ok_and(|v| !v.is_empty()),
        &load_providers_txt(home_dir().as_deref()),
    );
}

fn save_model_config(path: &Path, choice: &DetectedModel) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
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
    let pretty =
        serde_json::to_string_pretty(&doc).map_err(|e| format!("serialize config: {e}"))?;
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
            let _ = writeln!(
                out,
                "  \x1b[38;5;208m[{num}]\x1b[0m \x1b[1m{:<30}\x1b[0m \x1b[2m{}\x1b[0m",
                m.id, m.label
            );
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

fn setup_target_path(root: &Path, local: bool) -> PathBuf {
    if local {
        return root.join(".nib/config.json");
    }
    home_dir()
        .map(|h| h.join(".config/nib/config.json"))
        .unwrap_or_else(|| root.join(".nib/config.json"))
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
    let cur_effort = cfg["reasoning_effort"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("high");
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
    root: PathBuf,
    state_dir: PathBuf,
    dir: PathBuf,
    agent: Arc<std::sync::Mutex<Agent>>,
}

fn write_rpc_line(writer: &Arc<std::sync::Mutex<Box<dyn Write + Send>>>, payload: &Value) {
    if let Ok(mut w) = writer.lock() {
        let _ = writeln!(w, "{payload}");
        let _ = w.flush();
    }
}

fn run_acp_loop<R: BufRead, W: Write + Send + 'static>(
    root: &Path,
    parent: Option<String>,
    mut reader: R,
    writer: W,
) -> i32 {
    let shared_writer: Arc<std::sync::Mutex<Box<dyn Write + Send>>> =
        Arc::new(std::sync::Mutex::new(Box::new(writer)));
    let mut sessions: std::collections::HashMap<String, AcpSession> =
        std::collections::HashMap::new();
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
            write_rpc_line(
                &shared_writer,
                &json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}),
            );
            continue;
        };
        let id = req.get("id").cloned();
        let method = req["method"].as_str().unwrap_or("");
        let params = &req["params"];

        match method {
            "initialize" => {
                if let Some(rid) = id {
                    write_rpc_line(
                        &shared_writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "result": {
                                "protocolVersion": 1,
                                "agentCapabilities": {
                                    "loadSession": true,
                                    "promptCapabilities": {"embeddedContext": true},
                                    "_meta": {"nib": {"goal": true, "wake": true, "editableTranscript": true}}
                                },
                                "agentInfo": {
                                    "name": "nib",
                                    "title": "nib",
                                    "version": env!("CARGO_PKG_VERSION")
                                }
                            }
                        }),
                    );
                }
            }
            "authenticate" => {
                if let Some(rid) = id {
                    write_rpc_line(
                        &shared_writer,
                        &json!({"jsonrpc": "2.0", "id": rid, "result": {}}),
                    );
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
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"missing sessionId"}}),
                        );
                    }
                    continue;
                }
                let state_dir = find_state_dir(&cwd, &cwd);
                let mut cfg = load_config_in(&cwd, &state_dir, &[]);
                let providers = detect_providers();
                if cfg["model"].as_str().unwrap_or("").is_empty()
                    && parse_model_cmd(&cfg["model_cmd"]).is_none()
                {
                    if let Some(first) = ready_models(&providers).first() {
                        apply_model_choice(&mut cfg, first);
                    }
                }
                let dir = agents_dir_in(&state_dir).join(&sid);
                let _ = fs::create_dir_all(dir.join("inbox"));
                let _ = fs::create_dir_all(dir.join("out"));
                if !is_load {
                    if let Some(g) = params["goal"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let st = params["goalStatus"].as_str();
                        let notify_goal = params["notifyGoal"].as_bool().unwrap_or(false);
                        if let Err(e) = update_goal_state_in(
                            &cwd,
                            &state_dir,
                            &sid,
                            Some(Some(g)),
                            st,
                            parent.as_deref(),
                            notify_goal,
                        ) {
                            if let Some(rid) = id {
                                write_rpc_line(
                                    &shared_writer,
                                    &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":e}}),
                                );
                            }
                            continue;
                        }
                    }
                }
                let mut agent = open_agent_with_state(
                    &cwd,
                    &state_dir,
                    dir.clone(),
                    true,
                    cfg.clone(),
                    parent.clone(),
                    false,
                    false,
                )
                .unwrap_or_else(|e| die(&e));
                agent.quiet = true;
                agent.color = false;
                agent.cwd = cwd.clone();
                agent.work_dir = Some(cwd.clone());
                agent.acp_sink = Some(AcpSink {
                    writer: shared_writer.clone(),
                    session_id: sid.clone(),
                });
                let cancel = agent.cancel.clone();
                let models_val = acp_available_models(&cfg, &providers);
                let opts_val = acp_config_options(&cfg, &providers);
                let goal_val = acp_goal_value(&dir, &sid);
                let wake_val = read_wake_state(&dir);
                sessions.insert(
                    sid.clone(),
                    AcpSession {
                        cancel,
                        root: cwd.clone(),
                        state_dir,
                        dir,
                        agent: Arc::new(std::sync::Mutex::new(agent)),
                    },
                );
                if let Some(rid) = id {
                    let res = if is_load {
                        json!({
                            "models": models_val,
                            "configOptions": opts_val,
                            "goal": goal_val,
                            "nextWakeAt": wake_val.as_ref().map(|w| w.wake_at.as_str()),
                            "nextWakeAtMs": wake_val.as_ref().map(|w| w.wake_at_ms),
                            "nextWakeReason": wake_val.as_ref().and_then(|w| w.reason.as_deref()),
                        })
                    } else {
                        json!({
                            "sessionId": sid,
                            "models": models_val,
                            "configOptions": opts_val,
                            "goal": goal_val,
                            "nextWakeAt": wake_val.as_ref().map(|w| w.wake_at.as_str()),
                            "nextWakeAtMs": wake_val.as_ref().map(|w| w.wake_at_ms),
                            "nextWakeReason": wake_val.as_ref().and_then(|w| w.reason.as_deref()),
                        })
                    };
                    write_rpc_line(
                        &shared_writer,
                        &json!({"jsonrpc": "2.0", "id": rid, "result": res}),
                    );
                }
            }
            "session/set_model" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                let mid = params["modelId"].as_str().unwrap_or("").trim();
                let Some(sess) = sessions.get(sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}),
                        );
                    }
                    continue;
                };
                if let Ok(mut ag) = sess.agent.lock() {
                    let providers = detect_providers();
                    if let Some(found) = ready_models(&providers).into_iter().find(|m| m.id == mid)
                    {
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
                    write_rpc_line(
                        &shared_writer,
                        &json!({"jsonrpc": "2.0", "id": rid, "result": {}}),
                    );
                }
            }
            "session/set_config_option" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                let cid = params["configId"].as_str().unwrap_or("");
                let val = params["value"].as_str().unwrap_or("").trim();
                let Some(sess) = sessions.get(sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}),
                        );
                    }
                    continue;
                };
                let cfg_snap = if let Ok(mut ag) = sess.agent.lock() {
                    if cid == "model" {
                        let providers = detect_providers();
                        if let Some(found) =
                            ready_models(&providers).into_iter().find(|m| m.id == val)
                        {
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
                    write_rpc_line(
                        &shared_writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "result": {"configOptions": acp_config_options(&cfg_snap, &providers)}
                        }),
                    );
                }
            }
            "session/get_goal" | "nib/goal_get" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                let Some(sess) = sessions.get(sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}),
                        );
                    }
                    continue;
                };
                let (goal, goal_status, goal_file) = read_goal_state(&sess.dir, sid);
                let wake = read_wake_state(&sess.dir);
                if let Some(rid) = id {
                    write_rpc_line(
                        &shared_writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "result": {
                                "goal": goal,
                                "goalStatus": goal_status,
                                "goalFile": goal_file,
                                "nextWakeAt": wake.as_ref().map(|w| w.wake_at.as_str()),
                                "nextWakeAtMs": wake.as_ref().map(|w| w.wake_at_ms),
                                "nextWakeReason": wake.as_ref().and_then(|w| w.reason.as_deref()),
                            }
                        }),
                    );
                }
            }
            "session/set_goal" | "nib/goal_set" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                let Some(sess) = sessions.get(sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}),
                        );
                    }
                    continue;
                };
                let new_text: Option<Option<&str>> = match params.get("goal") {
                    None => None,
                    Some(v) if v.is_null() => Some(None),
                    Some(v) => match v.as_str() {
                        Some(s) if s.trim().is_empty() => Some(None),
                        Some(s) => Some(Some(s)),
                        None => {
                            if let Some(rid) = id {
                                write_rpc_line(
                                    &shared_writer,
                                    &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"goal must be a string or null"}}),
                                );
                            }
                            continue;
                        }
                    },
                };
                let status = params["goalStatus"]
                    .as_str()
                    .or_else(|| params["status"].as_str());
                let notify = params["notify"].as_bool().unwrap_or(true);
                match update_goal_state_in(
                    &sess.root,
                    &sess.state_dir,
                    sid,
                    new_text,
                    status,
                    parent.as_deref(),
                    notify,
                ) {
                    Ok(res) => {
                        let wake = read_wake_state(&sess.dir);
                        write_rpc_line(
                            &shared_writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": sid,
                                    "update": {
                                        "sessionUpdate": "goal_update",
                                        "goal": res["goal"],
                                        "goalStatus": res["goalStatus"],
                                        "goalFile": res["goalFile"],
                                        "nextWakeAt": wake.as_ref().map(|w| w.wake_at.as_str()),
                                        "nextWakeAtMs": wake.as_ref().map(|w| w.wake_at_ms),
                                        "nextWakeReason": wake.as_ref().and_then(|w| w.reason.as_deref()),
                                    }
                                }
                            }),
                        );
                        if let Some(rid) = id {
                            write_rpc_line(
                                &shared_writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": rid,
                                    "result": {
                                        "goal": res["goal"],
                                        "goalStatus": res["goalStatus"],
                                        "goalFile": res["goalFile"],
                                        "nextWakeAt": wake.as_ref().map(|w| w.wake_at.as_str()),
                                        "nextWakeAtMs": wake.as_ref().map(|w| w.wake_at_ms),
                                        "nextWakeReason": wake.as_ref().and_then(|w| w.reason.as_deref()),
                                    }
                                }),
                            );
                        }
                    }
                    Err(e) => {
                        if let Some(rid) = id {
                            write_rpc_line(
                                &shared_writer,
                                &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":e}}),
                            );
                        }
                    }
                }
            }
            "nib/wake_get" | "session/get_wake" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                let Some(sess) = sessions.get(sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}),
                        );
                    }
                    continue;
                };
                let wake = read_wake_state(&sess.dir);
                if let Some(rid) = id {
                    write_rpc_line(
                        &shared_writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "result": wake_rpc_payload(sid, wake.as_ref()),
                        }),
                    );
                }
            }
            "nib/wake_set" | "session/set_wake" => {
                let sid = params["sessionId"].as_str().unwrap_or("");
                let Some(sess) = sessions.get(sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}),
                        );
                    }
                    continue;
                };
                let has_cron_param =
                    ["cron", "every", "repeat", "interval"].iter().any(|k| {
                        params
                            .get(*k)
                            .is_some_and(|v| !v.is_null() && *v != json!(false))
                    }) || params["wakeAt"].as_str().is_some_and(looks_like_cron_expr);
                if has_cron_param {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":NO_CRON_MSG}}),
                        );
                    }
                    continue;
                }
                let clear = params["clear"].as_bool().unwrap_or(false)
                    || (params.get("wakeAt").is_some_and(Value::is_null)
                        && params.get("delaySec").is_none_or(Value::is_null));
                let wake_at_str = params["wakeAt"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let delay_sec = params
                    .get("delaySec")
                    .and_then(|v| v.as_f64().or_else(|| v.as_u64().map(|u| u as f64)));
                let reason = params["reason"].as_str();
                let no_timer = params["noTimer"].as_bool().unwrap_or(false);
                if clear && (wake_at_str.is_some() || delay_sec.is_some()) {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"clear cannot be combined with wakeAt or delaySec"}}),
                        );
                    }
                    continue;
                }
                if wake_at_str.is_some() && delay_sec.is_some() {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"specify either wakeAt or delaySec, not both"}}),
                        );
                    }
                    continue;
                }
                let op_res: Result<Option<WakeState>, String> = if clear {
                    clear_wake_state_in(&sess.root, &sess.state_dir, sid, "acp").map(|_| None)
                } else if let Some(ts) = wake_at_str {
                    match parse_iso8601_utc_ms(ts) {
                        Ok(ms) if ms > now_ms() as u64 => set_wake_state_in(
                            &sess.root,
                            &sess.state_dir,
                            sid,
                            ms,
                            reason,
                            !no_timer,
                            "acp",
                        )
                        .map(Some),
                        Ok(_) => Err("wakeAt must be in the future".into()),
                        Err(e) => Err(e),
                    }
                } else if let Some(sec) = delay_sec {
                    if !sec.is_finite() || sec <= 0.0 {
                        Err("delaySec must be > 0".into())
                    } else {
                        let delay_ms = (sec * 1000.0).round() as u64;
                        let target = (now_ms() as u64).saturating_add(delay_ms.max(1));
                        set_wake_state_in(
                            &sess.root,
                            &sess.state_dir,
                            sid,
                            target,
                            reason,
                            !no_timer,
                            "acp",
                        )
                        .map(Some)
                    }
                } else {
                    Err("must specify wakeAt, delaySec, or clear=true".into())
                };
                match op_res {
                    Ok(wake) => {
                        if let Ok(mut ag) = sess.agent.try_lock() {
                            ag.next_wake_at = wake.as_ref().map(|w| w.wake_at.clone());
                            ag.next_wake_at_ms = wake.as_ref().map(|w| w.wake_at_ms);
                            ag.next_wake_reason = wake.as_ref().and_then(|w| w.reason.clone());
                        }
                        write_rpc_line(
                            &shared_writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": sid,
                                    "update": {
                                        "sessionUpdate": "wake_update",
                                        "nextWakeAt": wake.as_ref().map(|w| w.wake_at.as_str()),
                                        "nextWakeAtMs": wake.as_ref().map(|w| w.wake_at_ms),
                                        "nextWakeReason": wake.as_ref().and_then(|w| w.reason.as_deref()),
                                    }
                                }
                            }),
                        );
                        if let Some(rid) = id {
                            write_rpc_line(
                                &shared_writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": rid,
                                    "result": wake_rpc_payload(sid, wake.as_ref()),
                                }),
                            );
                        }
                    }
                    Err(e) => {
                        if let Some(rid) = id {
                            write_rpc_line(
                                &shared_writer,
                                &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":e}}),
                            );
                        }
                    }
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
                let is_self_wake = params["isSelfWake"].as_bool().unwrap_or(false)
                    || params["selfWake"].as_bool().unwrap_or(false)
                    || params["_meta"]["selfWake"].as_bool().unwrap_or(false)
                    || params["source"].as_str() == Some("self_wake");
                let Some(sess) = sessions.get(&sid) else {
                    if let Some(rid) = id {
                        write_rpc_line(
                            &shared_writer,
                            &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32602,"message":"unknown sessionId"}}),
                        );
                    }
                    continue;
                };
                let cleared_due_self_wake = if !is_self_wake {
                    clear_wake_state_in(&sess.root, &sess.state_dir, &sid, "incoming_message")
                        .unwrap_or(false)
                } else if let Some(cur) = read_wake_state(&sess.dir) {
                    let token_match = params["wakeToken"]
                        .as_str()
                        .is_some_and(|t| !t.is_empty() && t == cur.token);
                    if cur.wake_at_ms <= now_ms() as u64 || token_match {
                        clear_wake_state_in(&sess.root, &sess.state_dir, &sid, "wake_fire")
                            .unwrap_or(false)
                    } else {
                        false
                    }
                } else {
                    false
                };
                if cleared_due_self_wake {
                    write_rpc_line(
                        &shared_writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": sid,
                                "update": {
                                    "sessionUpdate": "wake_update",
                                    "nextWakeAt": Value::Null,
                                    "nextWakeAtMs": Value::Null,
                                    "nextWakeReason": Value::Null,
                                }
                            }
                        }),
                    );
                }
                sess.cancel.store(false, Ordering::SeqCst);
                let agent_arc = sess.agent.clone();
                let w_arc = shared_writer.clone();
                workers.push(thread::spawn(move || {
                    let (rc, wake_at, wake_at_ms, wake_reason) = if let Ok(mut ag) = agent_arc.lock() {
                        if ag.cfg["model"].as_str().unwrap_or("").is_empty() && parse_model_cmd(&ag.cfg["model_cmd"]).is_none() {
                            (-1, None, None, None)
                        } else {
                            if !is_self_wake || cleared_due_self_wake {
                                ag.next_wake_at = None;
                                ag.next_wake_at_ms = None;
                                ag.next_wake_reason = None;
                            }
                            ag.push_msg(json!({"role": "user", "content": prompt_text.clone()}));
                            let rc = ag.run();
                            let w = read_wake_state(&ag.dir);
                            (
                                rc,
                                w.as_ref().map(|x| x.wake_at.clone()),
                                w.as_ref().map(|x| x.wake_at_ms),
                                w.and_then(|x| x.reason),
                            )
                        }
                    } else {
                        (-2, None, None, None)
                    };
                    if let Some(rid) = id {
                        if rc == -1 {
                            write_rpc_line(&w_arc, &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32000,"message":"no model configured; pass -m MODEL or set an API key"}}));
                        } else if rc == 1 {
                            write_rpc_line(&w_arc, &json!({"jsonrpc":"2.0","id":rid,"error":{"code":-32000,"message":"model call failed"}}));
                        } else {
                            let reason = match rc {
                                130 => "cancelled",
                                2 => "max_turn_requests",
                                _ => "end_turn",
                            };
                            write_rpc_line(&w_arc, &json!({
                                "jsonrpc": "2.0",
                                "id": rid,
                                "result": {
                                    "stopReason": reason,
                                    "nextWakeAt": wake_at,
                                    "nextWakeAtMs": wake_at_ms,
                                    "nextWakeReason": wake_reason,
                                }
                            }));
                        }
                    }
                }));
            }
            _ => {
                if let Some(rid) = id {
                    write_rpc_line(
                        &shared_writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "error": {"code": -32601, "message": format!("Method not found: {method}")}
                        }),
                    );
                }
            }
        }
    }
    for w in workers {
        let _ = w.join();
    }
    0
}

fn cmd_acp(root: &Path, parent: Option<String>) -> i32 {
    let stdin = io::stdin();
    let reader = BufReader::new(stdin.lock());
    run_acp_loop(root, parent, reader, io::stdout())
}

fn setup_agent_env(root: &Path, state_dir: &Path, name: &str) {
    if let Ok(exe) = env::current_exe() {
        if let Some(bin) = exe.parent() {
            env::set_var("PATH", prepend_path(bin));
        }
    }
    env::set_var("NIB_ROOT", root);
    if state_dir != root.join(".nib") {
        env::set_var("NIB_STATE_DIR", state_dir);
    }
    env::set_var("NIB_AGENT", name);
    write_nib_agents_md_in(state_dir);
    let _ = env::set_current_dir(root);
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedRunArgs {
    name: String,
    name_explicit: bool,
    fresh: bool,
    print_mode: bool,
    /// The positional task: literal text, `@file`, or `-` for stdin.
    task: Option<String>,
    over: Vec<(String, String)>,
}

fn fmt_k(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

fn fmt_age(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    }
}

fn is_kv_override(s: &str) -> Option<(&str, &str)> {
    s.split_once('=')
        .filter(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

fn validate_agent_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.starts_with('.') {
        Err("bad agent name".into())
    } else {
        Ok(())
    }
}

fn clear_agent_state(dir: &Path) -> Result<(), String> {
    if let Some(prev) = read_wake_state(dir) {
        if let Some(pid) = prev.timer_pid {
            kill_pid(pid);
        }
    }
    for fname in [TRANSCRIPT, LAST_GOOD_TRANSCRIPT, "meta.json", WAKE_FILE] {
        if let Err(e) = fs::remove_file(dir.join(fname)) {
            if e.kind() != io::ErrorKind::NotFound {
                return Err(format!("cannot clear {fname}: {e}"));
            }
        }
    }
    Ok(())
}

/// Parse CLI flags, key=value overrides, and the optional positional task in any order.
fn parse_run_args(args: &[String]) -> Result<ParsedRunArgs, String> {
    let mut parsed = ParsedRunArgs {
        name: "main".to_string(),
        name_explicit: false,
        fresh: false,
        print_mode: false,
        task: None,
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
                "-p" | "--print" => {
                    parsed.print_mode = true;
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
                    if let Some(name) = removed_subscription_model(v) {
                        return Err(removed_subscription_error(v, name));
                    }
                    parsed.over.push(("model".to_string(), v.clone()));
                    i += 2;
                    continue;
                }
                "--fresh" => {
                    parsed.fresh = true;
                    i += 1;
                    continue;
                }
                "--no-tools" => {
                    parsed
                        .over
                        .push(("no_tools".to_string(), "true".to_string()));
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
        if parsed.task.is_none() {
            parsed.task = Some(a.clone());
        } else {
            return Err(format!("unexpected argument: {a}"));
        }
        i += 1;
    }
    Ok(parsed)
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum SlashAction {
    Continue,
    Exit,
}

fn handle_slash(agent: &mut Agent, root: &Path, line: &str) -> SlashAction {
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    match cmd {
        "/help" | "/h" | "/?" => {
            println!("Interactive commands:");
            println!("  /help               show this help");
            println!("  /diff               show git status and diff in workspace");
            println!("  /cost               show tokens, cached tokens, cost, transcript size");
            println!("  /model [NAME]       show or switch model for next turn");
            println!("  /goal [TEXT|status S|clear]");
            println!("                      read, set, or update chat goal.md + registry");
            println!("  /wake [DUR|ISO [REASON]|clear]");
            println!("                      one-shot self-wake only (no repeatable crons; external messages auto-cancel)");
            println!("  /clear              reset conversation history for a new task");
            println!("  /exit | /quit       save state and exit");
            println!("  !<cmd>              run a local shell command without calling the model");
            println!("  <line>\\             continue prompt across multiple lines");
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
                        if s.trim().is_empty() {
                            e.to_string()
                        } else {
                            s.to_string()
                        }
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
        "/cost" => {
            let bytes = agent.disk.len();
            let win = agent.cfg["context_window"].as_u64().unwrap_or(0);
            let basis = if agent.cost_basis.is_empty() {
                "unknown"
            } else {
                agent.cost_basis.as_str()
            };
            let allow_extra = if agent.opencode_allowance_usd > 0.0 {
                format!(" opencode_allowance=${:.4}", agent.opencode_allowance_usd)
            } else {
                String::new()
            };
            let acct_extra = match (&agent.opencode_account, agent.opencode_5h_pct) {
                (Some(a), Some(p5)) => format!(" opencode_account={a} opencode_5h_pct={p5:.2}%"),
                (Some(a), None) => format!(" opencode_account={a}"),
                (None, Some(p5)) => format!(" opencode_5h_pct={p5:.2}%"),
                (None, None) => String::new(),
            };
            println!(
                "model={} turn={} age={} ctx={}/{} ({:.1}%) tok_in={} cached={} ({:.1}%) cache_write={} tok_out={} edits={} cost=${:.4} api_cost=${:.4}{}{} basis={} elapsed={}s transcript={}B",
                agent.cfg["model"].as_str().unwrap_or(""),
                agent.turn,
                fmt_age(agent.age_s()),
                agent.ctx,
                win,
                agent.ctx_pct(),
                agent.tok_in,
                agent.tok_cached,
                agent.cache_hit_pct(),
                agent.tok_cache_write,
                agent.tok_out,
                agent.edit_count,
                agent.cost,
                agent.api_cost,
                allow_extra,
                acct_extra,
                basis,
                agent.start.elapsed().as_secs(),
                bytes
            );
            if agent.by_model.len() > 1 {
                for (m, st) in &agent.by_model {
                    let m_allow = if st.opencode_allowance_usd > 0.0 {
                        format!(" opencode_allowance=${:.6}", st.opencode_allowance_usd)
                    } else {
                        String::new()
                    };
                    println!(
                        "  model={} turns={} in={} cached={} cache_write={} out={} cost=${:.6} api_cost=${:.6}{}",
                        m, st.turns, st.tok_in, st.tok_cached, st.tok_cache_write, st.tok_out, st.cost_usd, st.api_cost_usd, m_allow
                    );
                }
            }
        }
        "/model" => {
            if rest.is_empty() {
                println!(
                    "model: {}",
                    agent.cfg["model"].as_str().unwrap_or("(unset)")
                );
                let models = ready_models(&detect_providers());
                for (idx, m) in models.iter().enumerate() {
                    println!("  [{}] {:<28} {}", idx + 1, m.id, m.label);
                }
            } else {
                let prev_model = agent.cfg["model"].as_str().unwrap_or("").to_string();
                let providers = detect_providers();
                let models = ready_models(&providers);
                let picked =
                    if let Ok(n) = rest.parse::<usize>() {
                        if n >= 1 && n <= models.len() {
                            Some(models[n - 1].clone())
                        } else {
                            println!("invalid selection {n} (1..{})", models.len());
                            None
                        }
                    } else {
                        Some(models.iter().find(|m| m.id == rest).cloned().unwrap_or(
                            DetectedModel {
                                id: rest.to_string(),
                                provider: "custom".into(),
                                label: rest.to_string(),
                                api_base: None,
                                api_key_env: None,
                                api_format: None,
                            },
                        ))
                    };
                if let Some(choice) = picked {
                    apply_model_choice(&mut agent.cfg, &choice);
                    let new_model = agent.cfg["model"].as_str().unwrap_or("").to_string();
                    if prev_model != new_model {
                        agent.record_model_switch(&prev_model, &new_model, "interactive");
                        agent.save("running", None);
                    }
                    println!("model -> {new_model}");
                }
            }
        }
        "/clear" => {
            {
                let _lock = Flock::acquire(&agent.dir.join("transcript.lock")).ok();
                let _ = fs::remove_file(agent.dir.join(TRANSCRIPT));
                let _ = fs::remove_file(agent.dir.join(LAST_GOOD_TRANSCRIPT));
            }
            agent.msgs.clear();
            agent.pending.clear();
            agent.disk.clear();
            agent.last_good_len = None;
            agent.sub_session = None;
            agent.codex_session_id = new_uuid_v4(&agent.dir);
            agent.codex_turn_state = None;
            agent.codex_cookies.clear();
            agent.ctx = 0;
            agent.save("running", None);
            println!("conversation cleared");
        }
        "/goal" => {
            if rest.is_empty() {
                let (g, st, file) = read_goal_state(&agent.dir, &agent.name);
                if let Some(text) = g {
                    println!(
                        "goal ({}, {}):\n{}",
                        st.as_deref().unwrap_or("active"),
                        file.as_deref().unwrap_or(GOAL_FILE),
                        text
                    );
                } else {
                    println!("no goal set");
                }
            } else if rest == "clear" {
                match update_goal_state_in(
                    root,
                    &agent.state_dir,
                    &agent.name,
                    Some(None),
                    None,
                    None,
                    false,
                ) {
                    Ok(_) => {
                        agent.goal = None;
                        agent.goal_status = None;
                        agent.save("running", None);
                        println!("goal cleared");
                    }
                    Err(e) => println!("goal error: {e}"),
                }
            } else if let Some(s_arg) = rest
                .strip_prefix("status")
                .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
            {
                let st_raw = s_arg.trim();
                if st_raw.is_empty() {
                    let (g, st, _) = read_goal_state(&agent.dir, &agent.name);
                    if let Some(text) = g {
                        println!("goal ({}):\n{}", st.as_deref().unwrap_or("active"), text);
                    } else {
                        println!("no goal set");
                    }
                } else {
                    match update_goal_state_in(
                        root,
                        &agent.state_dir,
                        &agent.name,
                        None,
                        Some(st_raw),
                        None,
                        false,
                    ) {
                        Ok(res) => {
                            let st = res["goalStatus"].as_str().map(String::from);
                            agent.goal_status = st.clone();
                            agent.save("running", None);
                            println!("goal status -> {}", st.as_deref().unwrap_or("active"));
                        }
                        Err(e) => println!("goal error: {e}"),
                    }
                }
            } else {
                let prev_present = agent.goal.is_some();
                match update_goal_state_in(
                    root,
                    &agent.state_dir,
                    &agent.name,
                    Some(Some(rest)),
                    None,
                    None,
                    false,
                ) {
                    Ok(res) => {
                        let st = res["goalStatus"].as_str().unwrap_or("active").to_string();
                        let trimmed = rest.trim().to_string();
                        let label = if prev_present { "Goal updated" } else { "Goal" };
                        agent.goal = Some(trimmed.clone());
                        agent.goal_status = Some(st.clone());
                        agent.push_msg(json!({"role": "user", "content": format!("{label} (status: {st}):\n\n{trimmed}")}));
                        agent.save("running", None);
                        println!(
                            "goal saved ({st}) -> .nib/agents/{}/{GOAL_FILE}",
                            agent.name
                        );
                    }
                    Err(e) => println!("goal error: {e}"),
                }
            }
        }
        "/wake" => {
            if rest.is_empty() {
                if let Some(w) = read_wake_state(&agent.dir) {
                    println!("{}", format_wake_line(&w, now_ms() as u64));
                } else {
                    println!("no wake scheduled");
                }
            } else if rest == "clear" {
                match clear_wake_state_in(root, &agent.state_dir, &agent.name, "repl") {
                    Ok(_) => {
                        agent.next_wake_at = None;
                        agent.next_wake_at_ms = None;
                        agent.next_wake_reason = None;
                        agent.save("running", None);
                        println!("wake cleared");
                    }
                    Err(e) => println!("wake error: {e}"),
                }
            } else if looks_like_cron_expr(rest) {
                println!("wake error: {NO_CRON_MSG}");
            } else {
                let mut parts = rest.splitn(2, char::is_whitespace);
                let spec = parts.next().unwrap_or("").trim();
                let reason = parts.next().map(str::trim).filter(|s| !s.is_empty());
                if is_repeatable_cron_flag(spec)
                    || matches!(spec, "cron" | "every" | "repeat" | "interval")
                    || looks_like_cron_expr(spec)
                {
                    println!("wake error: {NO_CRON_MSG}");
                    return SlashAction::Continue;
                }
                let now = now_ms() as u64;
                let target_ms = parse_duration_ms(spec)
                    .map(|d| now.saturating_add(d))
                    .or_else(|_| {
                        parse_iso8601_utc_ms(spec).and_then(|ms| {
                            if ms > now {
                                Ok(ms)
                            } else {
                                Err("wake time must be in the future".into())
                            }
                        })
                    });
                match target_ms.and_then(|ms| {
                    set_wake_state_in(
                        root,
                        &agent.state_dir,
                        &agent.name,
                        ms,
                        reason,
                        true,
                        "repl",
                    )
                }) {
                    Ok(w) => {
                        agent.next_wake_at = Some(w.wake_at.clone());
                        agent.next_wake_at_ms = Some(w.wake_at_ms);
                        agent.next_wake_reason = w.reason.clone();
                        agent.save("running", None);
                        println!("{}", format_wake_line(&w, now_ms() as u64));
                    }
                    Err(e) => println!("wake error: {e}"),
                }
            }
        }
        "/exit" | "/quit" => {
            agent.save("stopped", None);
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

fn read_interactive_input(
    agent: &Agent,
    reader: &mut dyn BufRead,
) -> Result<Option<String>, io::Error> {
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
    reader: &mut dyn BufRead,
) -> i32 {
    let ver = env!("CARGO_PKG_VERSION");
    let mod_s = agent.cfg["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("(unset)");
    let skills = if agent.cfg["skills"].as_str() == Some("off") {
        vec![]
    } else {
        find_skills_in(
            root,
            &agent.state_dir,
            home_dir().as_deref(),
            &agent.cfg["skills"],
        )
    };
    if agent.color {
        println!(
            "\x1b[38;5;208m\x1b[1mnib {ver}\x1b[0m · {mod_s} · {} skills",
            skills.len()
        );
        println!("\x1b[2mcommands: /help /diff /model /cost /clear /exit · Ctrl+C interrupts turn\x1b[0m");
    } else {
        println!("nib {ver} · {mod_s} · {} skills", skills.len());
        println!("commands: /help /diff /model /cost /clear /exit · Ctrl+C interrupts turn");
    }
    if let Some(notice) = interactive_resume_notice(agent, name) {
        if agent.color {
            println!("\x1b[2m{notice}\x1b[0m");
        } else {
            println!("{notice}");
        }
    }

    let run_prompt = |agent: &mut Agent, prompt_text: &str| {
        let _ = clear_wake_state_in(root, &agent.state_dir, &agent.name, "incoming_message");
        agent.next_wake_at = None;
        agent.next_wake_at_ms = None;
        agent.next_wake_reason = None;
        if agent.task.is_empty() {
            agent.task = truncate(prompt_text, 200).to_string();
        }
        agent.push_msg(json!({"role": "user", "content": prompt_text}));
        let _ = agent.run();
        // The session stays open for the next prompt, so it is running again.
        agent.save("running", None);
    };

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
                agent.save("stopped", None);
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
                agent.save("errored", Some("input error"));
                return 1;
            }
        };
        let trimmed = input.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('/') {
            if handle_slash(agent, root, trimmed) == SlashAction::Exit {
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

fn cmd_interactive(root: &Path, args: &[String], parent: Option<String>) -> i32 {
    let launch_cwd = env::current_dir().unwrap_or_else(|_| root.to_path_buf());
    let state_dir = find_state_dir(root, &launch_cwd);
    let parsed = parse_run_args(args).unwrap_or_else(|e| die(&e));
    validate_agent_name(&parsed.name).unwrap_or_else(|e| die(&e));
    let name = parsed.name;
    // Issue #85: interactive mode creates the agent dir too, so it needs the same guard as a task.
    foreign_owner_guard(&name);
    let dir = agents_dir_in(&state_dir).join(&name);
    local_meta_box_guard(&name, &dir);
    if is_running(&state_dir.join("agents.jsonl"), &name) {
        die(&format!(
            "agent {name} is already running; nib -n {name} <text> sends it a message"
        ));
    }
    fs::create_dir_all(dir.join("inbox"))
        .and_then(|_| fs::create_dir_all(dir.join("out")))
        .unwrap_or_else(|e| die(&format!("cannot create agent dir: {e}")));
    if parsed.fresh {
        clear_agent_state(&dir).unwrap_or_else(|e| die(&e));
    }
    let mut cfg = load_config_in(root, &state_dir, &parsed.over);
    let stdin = io::stdin();
    let mut locked = stdin.lock();
    if cfg["model"].as_str().unwrap_or("").is_empty()
        && parse_model_cmd(&cfg["model_cmd"]).is_none()
    {
        let providers = detect_providers();
        let color = io::stdout().is_terminal() && env::var("NO_COLOR").is_err();
        if let Some(choice) =
            interactive_pick_model(&providers, color, &mut locked, &mut io::stdout())
        {
            apply_model_choice(&mut cfg, &choice);
            let target = setup_target_path(root, false);
            let _ = save_model_config(&target, &choice);
        } else {
            check_model_configured(&cfg);
        }
    }
    check_model_configured(&cfg);
    setup_agent_env(root, &state_dir, &name);
    install_sigint_handler();
    let mut a = open_agent_with_state(root, &state_dir, dir, true, cfg, parent, true, true)
        .unwrap_or_else(|e| die(&e));
    a.cwd = launch_cwd;
    a.event(
        "start",
        json!({"model": a.cfg["model"], "interactive": true}),
    );
    run_interactive_loop(&mut a, root, &name, &mut locked)
}

/// Read the task text: `-` or `@-` is stdin, `@path` is a file, anything else is the text itself.
fn resolve_task_text(task: &str, stdin: &mut dyn Read) -> Result<String, String> {
    if task == "-" || task == "@-" {
        let mut s = String::new();
        stdin
            .read_to_string(&mut s)
            .map_err(|e| format!("cannot read stdin: {e}"))?;
        if s.trim().is_empty() {
            return Err("empty task on stdin".into());
        }
        Ok(s)
    } else if let Some(p) = task.strip_prefix('@') {
        fs::read_to_string(p).map_err(|e| format!("cannot read {p}: {e}"))
    } else {
        Ok(task.to_string())
    }
}

/// Ping a running agent: append one user message to its transcript under the
/// lock. The agent reads the file again before its next model step.
fn send_ping(dir: &Path, from: Option<&str>, text: &str) -> Result<(), String> {
    let tpath = dir.join(TRANSCRIPT);
    let why = |e: io::Error| format!("cannot write {}: {e}", tpath.display());
    let _lock = Flock::acquire(&dir.join("transcript.lock"))
        .map_err(|e| format!("cannot lock {}: {e}", dir.display()))?;
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&tpath)
        .map_err(why)?;
    let mut line = String::new();
    if fs::read_to_string(&tpath).is_ok_and(|t| !t.is_empty() && !t.ends_with('\n')) {
        line.push('\n');
    }
    line.push_str(&json!({"role": "user", "content": text}).to_string());
    line.push('\n');
    f.write_all(line.as_bytes()).map_err(why)?;
    if let Ok(mut ev) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("events.jsonl"))
    {
        let _ = writeln!(
            ev,
            "{}",
            json!({"t": now_ms() as u64, "kind": "ping", "from": from, "text": truncate(text, 2000)})
        );
    }
    Ok(())
}

/// A headless run started from an agent's `bash` tool inherits the tool's
/// pipes, and the tool call cannot return while this process holds them open.
/// Such a run sends its output to `out/nib.log`, unless the caller already
/// sent it somewhere that is not a pipe.
#[cfg(unix)]
fn detach_output_from_tool(dir: &Path, started_by_agent: bool) {
    if !started_by_agent {
        return;
    }
    let piped = rustix::fs::fstat(io::stdout())
        .map(|st| rustix::fs::FileType::from_raw_mode(st.st_mode) == rustix::fs::FileType::Fifo)
        .unwrap_or(false);
    if !piped {
        return;
    }
    if let Ok(f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("out").join("nib.log"))
    {
        let _ = rustix::stdio::dup2_stdout(&f);
        let _ = rustix::stdio::dup2_stderr(&f);
    }
}

/// Decide whether a non-interactive task run is single-shot (must complete and exit without self-wake).
/// Preserves Primitive #12 Self-Wake for external wake schedulers (`NIB_EXTERNAL_WAKE_SCHEDULER=1`),
/// self-wake firings (`NIB_WAKE_FIRE=1`), and named daemon/swarm agents (`nib -n <name> ...` without `-p`).
fn is_single_shot_task_mode(
    print_mode: bool,
    name_explicit: bool,
    has_parent: bool,
    external_wake_scheduler: bool,
    is_self_wake: bool,
) -> bool {
    if external_wake_scheduler || is_self_wake {
        return false;
    }
    print_mode || (!name_explicit && !has_parent)
}

/// Run one task and exit when it ends: `nib [-m MODEL] [-n NAME] <task|@file|->`.
/// A task sent to a running agent is a ping: the text is appended to its
/// transcript and this command returns at once. A stopped or errored agent
/// wakes with the text as its next user message.
/// Owners map lookup (JSON object: agent name -> sailbox id; also tolerates `{"owners": {...}}`
/// and `{"box": "..."}` values), e.g. /var/lib/nibtree/owners.json.
fn owners_map_owner_in(raw: &str, name: &str) -> Option<String> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let map = v.get("owners").filter(|m| m.is_object()).unwrap_or(&v);
    let entry = map.get(name)?;
    let s = entry
        .as_str()
        .or_else(|| entry.get("box").and_then(|b| b.as_str()))
        .or_else(|| entry.get("sailbox").and_then(|b| b.as_str()))?;
    let s = s.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Env var read for the cross-box guard. Unit tests run in-process on real boxes where the
/// owners map and SAILBOX_ID exist, so under cfg(test) the guard ignores ambient guard env and
/// stays off (tests drive the guard through its pure functions or the spawned binary instead).
fn guard_env_var(key: &str) -> Option<String> {
    #[cfg(test)]
    {
        let _ = key;
        None
    }
    #[cfg(not(test))]
    {
        env::var(key).ok()
    }
}

/// Owners map path: `NIB_OWNERS_FILE` (default /var/lib/nibtree/owners.json).
fn owners_file_path() -> PathBuf {
    guard_env_var("NIB_OWNERS_FILE")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/nibtree/owners.json"))
}

/// Best-effort `gcloud storage cat <url>` with a hard timeout. Never blocks longer than `timeout`.
fn gcloud_cat_with_timeout(url: &str, timeout: Duration) -> Option<String> {
    use std::io::Read;
    let mut child = Command::new("gcloud")
        .args(["storage", "cat", url])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = child.kill();
                return None;
            }
        }
    }
    let mut buf = Vec::new();
    child.stdout.take()?.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8(buf).ok()?;
    serde_json::from_str::<Value>(&text).ok()?;
    Some(text)
}

/// Owners map contents, or `None` when there is no usable map. When the local file is missing and
/// `NIB_OWNERS_GS` is a `gs://` URL, fetch it best-effort with a short timeout and cache it back
/// to the path. Any failure is silent: no map means the guard stays off (today's behaviour).
fn owners_map_raw(owners_file: &Path) -> Option<String> {
    if let Ok(raw) = fs::read_to_string(owners_file) {
        return Some(raw);
    }
    let url = guard_env_var("NIB_OWNERS_GS")?.trim().to_string();
    if !url.starts_with("gs://") {
        return None;
    }
    let raw = gcloud_cat_with_timeout(&url, Duration::from_secs(3))?;
    if let Some(parent) = owners_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = owners_file.with_extension(format!("json.{}.tmp", std::process::id()));
    if fs::write(&tmp, &raw).is_ok() {
        let _ = fs::rename(&tmp, owners_file);
    }
    Some(raw)
}

/// Box ids may be stored full (sb_xxxxxxxx-...) or short (sb_xxxxxxxx), so prefix matches count
/// as the same box. Empty ids never match.
fn same_box(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    !a.is_empty() && !b.is_empty() && (a == b || a.starts_with(b) || b.starts_with(a))
}

/// This box's id: `SAILBOX_ID`, then `NIB_BOX_ID` (empty when unknown).
fn local_box_id() -> String {
    guard_env_var("SAILBOX_ID")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| guard_env_var("NIB_BOX_ID").filter(|s| !s.trim().is_empty()))
        .unwrap_or_default()
}

fn allow_cross_box() -> bool {
    guard_env_var("NIB_ALLOW_CROSS_BOX")
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "TRUE" | "YES" | "True" | "Yes"))
}

/// The box recorded on a local agent dir's meta.json (`box` / `sailbox_id` / `sailbox`), if any.
/// A dir copied from another box keeps that box's stamp, which is how a forked/copied stray is
/// told apart from a dir that was really created here.
fn meta_box_owner(dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(dir.join("meta.json")).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    ["box", "sailbox_id", "sailbox"]
        .iter()
        .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Some(owner) when `name` is owned by a box other than `this_box` according to the owners map.
fn foreign_owner(owners_file: &Path, name: &str, this_box: &str) -> Option<String> {
    if this_box.trim().is_empty() || allow_cross_box() {
        return None;
    }
    let owner = owners_map_owner_in(&owners_map_raw(owners_file)?, name)?;
    (!same_box(&owner, this_box)).then_some(owner)
}

/// One-line refusal for the owners-map rule (kept verbatim for existing tests/scripts).
fn foreign_owner_message(name: &str, owner: &str, this_box: &str) -> String {
    format!(
        "agent {name} is owned by box {owner}, not this box ({this_box}); running it here would create a stray local duplicate (name collision on shared files). Send the message to its owner box instead (ops_relay op_ping box={owner}), or set NIB_ALLOW_CROSS_BOX=1 to override."
    )
}

/// One-line refusal for a local agent dir whose meta.json was stamped by another box.
fn copied_dir_message(name: &str, meta_box: &str, this_box: &str) -> String {
    format!(
        "agent {name} exists locally but its meta.json records box {meta_box}, not this box ({this_box}); it looks like a directory copied from another box, and waking it here would run a stray duplicate (name collision on shared files). Use the real agent on box {meta_box} instead (ops_relay op_ping box={meta_box}), or set NIB_ALLOW_CROSS_BOX=1 to override."
    )
}

/// Cross-box stray guard (#85): `Some(refusal)` when `name` must not be created or woken on this
/// box — either the owners map assigns it to another box, or its existing local dir's meta.json
/// was stamped by another box. Off when this box's id is unknown, when there is no owners map,
/// or when `NIB_ALLOW_CROSS_BOX` is set.
fn cross_box_refusal(name: &str, dir: Option<&Path>, this_box: &str, owners_file: &Path) -> Option<String> {
    if this_box.trim().is_empty() || allow_cross_box() {
        return None;
    }
    if let Some(dir) = dir {
        if let Some(meta_box) = meta_box_owner(dir) {
            if !same_box(&meta_box, this_box) {
                return Some(copied_dir_message(name, &meta_box, this_box));
            }
        }
    }
    let owner = owners_map_owner_in(&owners_map_raw(owners_file)?, name)?;
    (!same_box(&owner, this_box)).then(|| foreign_owner_message(name, &owner, this_box))
}

/// Die (exit 1) when `name` is owned by another box per the owners map.
fn foreign_owner_guard(name: &str) {
    let this_box = local_box_id();
    if let Some(owner) = foreign_owner(&owners_file_path(), name, &this_box) {
        die(&foreign_owner_message(name, &owner, &this_box));
    }
}

/// Die (exit 1) when the local agent dir's meta.json names another box (copied/stray dir).
fn local_meta_box_guard(name: &str, dir: &Path) {
    let this_box = local_box_id();
    if this_box.trim().is_empty() || allow_cross_box() {
        return;
    }
    if let Some(meta_box) = meta_box_owner(dir) {
        if !same_box(&meta_box, &this_box) {
            die(&copied_dir_message(name, &meta_box, &this_box));
        }
    }
}

fn cmd_task(root: &Path, args: &[String], parent: Option<String>) -> i32 {
    let launch_cwd = env::current_dir().unwrap_or_else(|_| root.to_path_buf());
    let state_dir = find_state_dir(root, &launch_cwd);
    let parsed = parse_run_args(args).unwrap_or_else(|e| die(&e));
    validate_agent_name(&parsed.name).unwrap_or_else(|e| die(&e));
    let name = parsed.name;
    // Issue #85: `nib -n NAME` is local-only; never silently create/wake a stray local copy of
    // an agent that the owners map assigns to another box.
    foreign_owner_guard(&name);
    let task = match parsed.task.as_deref() {
        Some(t) => t,
        None if !io::stdin().is_terminal() => "-",
        None => die("usage: nib [-m MODEL] [-n NAME] <task|@file|->"),
    };
    let task_text = {
        let mut stdin = io::stdin().lock();
        resolve_task_text(task, &mut stdin).unwrap_or_else(|e| die(&e))
    };
    if task_text.trim().is_empty() {
        die("empty task");
    }
    let dir = agents_dir_in(&state_dir).join(&name);
    // Also refuse to wake a local dir copied from another box (meta.json box stamp, #85).
    local_meta_box_guard(&name, &dir);
    let is_self_wake = runtime_env_var("NIB_WAKE_FIRE").as_deref() == Some("1");
    // Before the model check: a ping needs no model, and `-m` does not reach a running agent.
    if is_running(&state_dir.join("agents.jsonl"), &name) {
        if parsed.fresh {
            die(&format!(
                "agent {name} is already running; --fresh needs a stopped agent"
            ));
        }
        if !is_self_wake {
            let _ = clear_wake_state_in(root, &state_dir, &name, "incoming_message");
        }
        send_ping(&dir, parent.as_deref(), &task_text).unwrap_or_else(|e| die(&e));
        eprintln!("nib: sent to {name} (running)");
        return 0;
    }
    let mut cfg = load_config_in(root, &state_dir, &parsed.over);
    check_model_configured(&cfg);
    let no_tools = cfg["no_tools"].as_bool() == Some(true);
    if no_tools && !parsed.over.iter().any(|(k, _)| k == "max_turns") && cfg["max_turns"] == 200 {
        cfg["max_turns"] = json!(1);
    }
    let single_shot = is_single_shot_task_mode(
        parsed.print_mode,
        parsed.name_explicit,
        parent.is_some(),
        external_wake_scheduler_enabled(),
        is_self_wake,
    );
    let ephemeral = no_tools && !parsed.name_explicit;
    let mut a = if ephemeral {
        open_ephemeral_agent_with_state(root, &state_dir, dir, cfg)
    } else {
        fs::create_dir_all(dir.join("inbox"))
            .and_then(|_| fs::create_dir_all(dir.join("out")))
            .unwrap_or_else(|e| die(&format!("cannot create agent dir: {e}")));
        if parsed.fresh {
            clear_agent_state(&dir).unwrap_or_else(|e| die(&e));
        } else if !is_self_wake {
            let _ = clear_wake_state_in(root, &state_dir, &name, "incoming_message");
        }
        setup_agent_env(root, &state_dir, &name);
        #[cfg(unix)]
        detach_output_from_tool(&dir, parent.is_some());
        let mut ag = open_agent_with_state(root, &state_dir, dir, true, cfg, parent, false, false)
            .unwrap_or_else(|e| die(&e));
        ag.single_shot = single_shot;
        ag
    };
    a.cwd = launch_cwd;
    if a.task.is_empty() {
        a.task = truncate(&task_text, 200).to_string();
    }
    a.event(
        "start",
        json!({"model": a.cfg["model"], "task": truncate(&task_text, 2000)}),
    );
    a.push_msg(json!({"role": "user", "content": task_text}));
    a.run()
}

/// `nib eta ...` / `nib scaffold ...`: hand off to the nib-eta / nib-scaffold helper on PATH
/// (ops/nibops/nib-eta.py + nib-scaffold.py shims in nib-orchestration). Exit code is passed through.
fn cmd_external(bin: &str, args: &[String]) -> i32 {
    match Command::new(bin).args(args).status() {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("nib: {bin} not runnable ({e}); install the {bin} shim (ops/nibops in nib-orchestration)");
            127
        }
    }
}

fn cmd_goal(root: &Path, args: &[String], parent: Option<String>) -> i32 {
    let mut name = parent.clone().unwrap_or_else(|| "main".to_string());
    let mut status: Option<String> = None;
    let mut clear = false;
    let mut notify = true;
    let mut json_out = false;
    let mut task: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-h" | "--help" => {
                outln!("usage: nib goal [-n NAME] [--status active|done|paused | --clear] [--no-ping] [--json] [text|@file|-]");
                return 0;
            }
            "-n" | "--name" => {
                let Some(v) = args.get(i + 1) else {
                    die(&format!("missing value for {a}"));
                };
                name = v.clone();
                i += 2;
            }
            "-s" | "--status" => {
                let Some(v) = args.get(i + 1) else {
                    die(&format!("missing value for {a}"));
                };
                status = Some(v.clone());
                i += 2;
            }
            "--clear" => {
                clear = true;
                i += 1;
            }
            "--no-ping" => {
                notify = false;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            _ => {
                if task.is_none() && (a == "-" || !a.starts_with('-')) {
                    task = Some(a.clone());
                    i += 1;
                } else {
                    die(&format!("unexpected argument: {a}"));
                }
            }
        }
    }
    validate_agent_name(&name).unwrap_or_else(|e| die(&e));
    if clear && task.is_some() {
        die("--clear cannot be combined with goal text");
    }
    let launch_cwd = env::current_dir().unwrap_or_else(|_| root.to_path_buf());
    let state_dir = find_state_dir(root, &launch_cwd);
    if task.is_none() && !clear && status.is_none() {
        let dir = agents_dir_in(&state_dir).join(&name);
        let (goal, goal_status, goal_file) = read_goal_state(&dir, &name);
        let wake = read_wake_state(&dir);
        if json_out {
            outln!(
                "{}",
                json!({
                    "name": name,
                    "goal": goal,
                    "goalStatus": goal_status,
                    "goalFile": goal_file,
                    "nextWakeAt": wake.as_ref().map(|w| w.wake_at.as_str()),
                    "nextWakeAtMs": wake.as_ref().map(|w| w.wake_at_ms),
                    "nextWakeReason": wake.as_ref().and_then(|w| w.reason.as_deref()),
                })
            );
        } else if let Some(g) = goal {
            outln!(
                "{} ({}):\n{g}",
                goal_file.unwrap_or_else(|| GOAL_FILE.into()),
                goal_status.unwrap_or_else(|| "active".into())
            );
        } else {
            outln!("(no goal set for {name})");
        }
        return 0;
    }
    let resolved_text = task.map(|t| {
        let mut stdin = io::stdin().lock();
        resolve_task_text(&t, &mut stdin).unwrap_or_else(|e| die(&e))
    });
    let new_text = if clear {
        Some(None)
    } else {
        resolved_text.as_deref().map(Some)
    };
    let res = update_goal_state_in(
        root,
        &state_dir,
        &name,
        new_text,
        status.as_deref(),
        parent.as_deref(),
        notify,
    )
    .unwrap_or_else(|e| die(&e));
    if json_out {
        outln!("{res}");
    } else if res["goal"].is_null() {
        outln!("nib: cleared goal for {name}");
    } else {
        outln!(
            "nib: goal saved for {name} (status={}) -> {}",
            res["goalStatus"].as_str().unwrap_or("active"),
            res["goalFile"].as_str().unwrap_or(GOAL_FILE)
        );
    }
    0
}

fn cmd_wake(root: &Path, args: &[String], parent: Option<String>) -> i32 {
    let fail = |msg: &str| -> i32 {
        eprintln!("nib: {msg}");
        1
    };
    let mut name = parent.unwrap_or_else(|| "main".to_string());
    let mut at_arg: Option<String> = None;
    let mut in_arg: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut positional_reason: Vec<String> = Vec::new();
    let mut clear = false;
    let mut no_timer = false;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if is_repeatable_cron_flag(a) {
            return fail(NO_CRON_MSG);
        }
        if let Some(v) = a.strip_prefix("--at=") {
            at_arg = Some(v.to_string());
            i += 1;
            continue;
        }
        if let Some(v) = a.strip_prefix("--in=") {
            in_arg = Some(v.to_string());
            i += 1;
            continue;
        }
        if let Some(v) = a.strip_prefix("--reason=") {
            reason = Some(v.to_string());
            i += 1;
            continue;
        }
        if let Some(v) = a.strip_prefix("--name=") {
            name = v.to_string();
            i += 1;
            continue;
        }
        match a.as_str() {
            "-h" | "--help" => {
                outln!("usage: nib wake [-n NAME] [--at <ISO-8601> | --in <dur> | --clear] [--reason <text>] [--no-timer] [--json] [reason]");
                outln!();
                outln!("One-shot self-wake only (repeatable crons are intentionally disabled; use --at/--in or ping with `nib -n <name> \"msg\"`).");
                outln!("Any incoming external message cancels a pending wake automatically.");
                return 0;
            }
            "-n" | "--name" => {
                let Some(v) = args.get(i + 1) else {
                    return fail(&format!("missing value for {a}"));
                };
                name = v.clone();
                i += 2;
            }
            "--at" => {
                let Some(v) = args.get(i + 1) else {
                    return fail("missing value for --at");
                };
                at_arg = Some(v.clone());
                i += 2;
            }
            "--in" => {
                let Some(v) = args.get(i + 1) else {
                    return fail("missing value for --in");
                };
                in_arg = Some(v.clone());
                i += 2;
            }
            "-r" | "--reason" => {
                let Some(v) = args.get(i + 1) else {
                    return fail(&format!("missing value for {a}"));
                };
                reason = Some(v.clone());
                i += 2;
            }
            "--clear" => {
                clear = true;
                i += 1;
            }
            "--no-timer" => {
                no_timer = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            _ => {
                if !a.starts_with('-') {
                    if looks_like_cron_expr(a) {
                        return fail(NO_CRON_MSG);
                    }
                    positional_reason.push(a.clone());
                    i += 1;
                } else {
                    return fail(&format!("unexpected argument: {a}"));
                }
            }
        }
    }
    if !positional_reason.is_empty() && looks_like_cron_expr(&positional_reason.join(" ")) {
        return fail(NO_CRON_MSG);
    }
    if at_arg.as_deref().is_some_and(looks_like_cron_expr)
        || in_arg.as_deref().is_some_and(looks_like_cron_expr)
    {
        return fail(NO_CRON_MSG);
    }
    if let Err(e) = validate_agent_name(&name) {
        return fail(&e);
    }
    if reason.is_none() && !positional_reason.is_empty() {
        reason = Some(positional_reason.join(" "));
    }
    if clear && (at_arg.is_some() || in_arg.is_some() || reason.is_some()) {
        return fail("--clear cannot be combined with --at, --in, or --reason");
    }
    if at_arg.is_some() && in_arg.is_some() {
        return fail("--at and --in cannot be combined");
    }
    let launch_cwd = env::current_dir().unwrap_or_else(|_| root.to_path_buf());
    let state_dir = find_state_dir(root, &launch_cwd);
    let dir = agents_dir_in(&state_dir).join(&name);
    // Issue #85: never arm/clear a wake on a stray local copy of another box's agent.
    if let Some(msg) = cross_box_refusal(&name, Some(&dir), &local_box_id(), &owners_file_path()) {
        return fail(&msg);
    }

    if !clear && at_arg.is_none() && in_arg.is_none() {
        if reason.is_some() {
            return fail("--reason requires --at or --in");
        }
        let wake = read_wake_state(&dir);
        if json_out {
            outln!("{}", wake_rpc_payload(&name, wake.as_ref()));
        } else if let Some(w) = wake {
            outln!("{}", format_wake_line(&w, now_ms() as u64));
        } else {
            outln!("(no wake scheduled for {name})");
        }
        return 0;
    }

    if clear {
        if let Err(e) = clear_wake_state_in(root, &state_dir, &name, "cli") {
            return fail(&e);
        }
        if json_out {
            outln!("{}", wake_rpc_payload(&name, None));
        } else {
            outln!("nib: cleared wake for {name}");
        }
        return 0;
    }

    let now = now_ms() as u64;
    let wake_at_ms = if let Some(ts) = at_arg {
        let ms = match parse_iso8601_utc_ms(&ts) {
            Ok(ms) => ms,
            Err(e) => return fail(&e),
        };
        if ms <= now {
            return fail("wake time must be in the future");
        }
        ms
    } else if let Some(dur) = in_arg {
        let dur_ms = match parse_duration_ms(&dur) {
            Ok(ms) => ms,
            Err(e) => return fail(&e),
        };
        now.saturating_add(dur_ms)
    } else {
        unreachable!()
    };

    let wake = match set_wake_state_in(
        root,
        &state_dir,
        &name,
        wake_at_ms,
        reason.as_deref(),
        !no_timer,
        "cli",
    ) {
        Ok(w) => w,
        Err(e) => return fail(&e),
    };
    if json_out {
        println!("{}", wake_rpc_payload(&name, Some(&wake)));
    } else {
        println!("{}", format_wake_line(&wake, now_ms() as u64));
    }
    0
}

fn run_wake_wait(root: &Path, state_dir: &Path, name: &str, at_ms: u64, token: &str) -> i32 {
    if validate_agent_name(name).is_err() || token.is_empty() {
        return 1;
    }
    let dir = agents_dir_in(state_dir).join(name);
    loop {
        let now = now_ms() as u64;
        if now >= at_ms {
            break;
        }
        // Periodically verify our token is still active so cancelled timers exit promptly.
        match read_wake_state(&dir) {
            Some(w) if w.token == token => {}
            _ => return 0,
        }
        let rem = at_ms.saturating_sub(now);
        thread::sleep(Duration::from_millis(rem.min(2000)));
    }

    let fired: Option<(String, Option<String>, Option<String>)> = {
        let Ok(_lock) = Flock::acquire(&dir.join(WAKE_LOCK)) else {
            return 1;
        };
        let Some(cur) = read_wake_state(&dir) else {
            return 0;
        };
        if cur.token != token {
            return 0;
        }
        let saved_model = read_meta(&dir)["model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let _ = fs::remove_file(dir.join(WAKE_FILE));
        let now = now_ms() as u64;
        sync_wake_to_meta_and_registry(root, state_dir, &dir, name, None, now);
        if let Ok(mut ev) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("events.jsonl"))
        {
            let _ = writeln!(
                ev,
                "{}",
                json!({
                    "t": now,
                    "kind": "wake_fire",
                    "wake_at": cur.wake_at,
                    "wake_at_ms": cur.wake_at_ms,
                    "reason": cur.reason,
                    "token": token,
                })
            );
        }
        Some((cur.wake_at, cur.reason, saved_model))
    };

    let Some((wake_at, reason, saved_model)) = fired else {
        return 0;
    };
    let wake_msg = match reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => format!("[self-wake] {r}"),
        None => format!("[self-wake] scheduled wake reached ({wake_at})"),
    };
    let exe = resolve_wake_timer_exe().unwrap_or_else(|| PathBuf::from("nib"));
    let mut cmd = Command::new(&exe);
    cmd.arg("-n").arg(name);
    let cfg = load_config_in(root, state_dir, &[]);
    if cfg["model"].as_str().unwrap_or("").is_empty()
        && parse_model_cmd(&cfg["model_cmd"]).is_none()
    {
        if let Some(m) = saved_model.as_deref() {
            cmd.arg("-m").arg(m);
        }
    }
    cmd.arg(&wake_msg)
        .current_dir(root)
        .env("NIB_ROOT", root)
        .env("NIB_WAKE_FIRE", "1")
        .env_remove("NIB_AGENT")
        .stdin(Stdio::null());
    if state_dir != root.join(".nib") {
        cmd.env("NIB_STATE_DIR", state_dir);
    } else {
        cmd.env_remove("NIB_STATE_DIR");
    }
    let _ = fs::create_dir_all(dir.join("out"));
    if let Ok(log) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("out").join("nib.log"))
    {
        if let Ok(log2) = log.try_clone() {
            cmd.stdout(Stdio::from(log)).stderr(Stdio::from(log2));
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }
    match cmd.status() {
        Ok(st) => st.code().unwrap_or(0),
        Err(_) => 1,
    }
}

fn cmd_wake_wait(default_root: &Path, args: &[String]) -> i32 {
    let mut dir_arg: Option<PathBuf> = None;
    let mut root_arg: Option<PathBuf> = None;
    let mut name: Option<String> = None;
    let mut at_ms: Option<u64> = None;
    let mut token: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--dir" => {
                let Some(v) = args.get(i + 1) else {
                    die("missing value for --dir");
                };
                dir_arg = Some(PathBuf::from(v));
                i += 2;
            }
            "--root" => {
                let Some(v) = args.get(i + 1) else {
                    die("missing value for --root");
                };
                root_arg = Some(PathBuf::from(v));
                i += 2;
            }
            "-n" | "--name" => {
                let Some(v) = args.get(i + 1) else {
                    die(&format!("missing value for {a}"));
                };
                name = Some(v.clone());
                i += 2;
            }
            "--at-ms" => {
                let Some(v) = args.get(i + 1) else {
                    die("missing value for --at-ms");
                };
                at_ms = Some(v.parse::<u64>().unwrap_or_else(|_| die("invalid --at-ms")));
                i += 2;
            }
            "--token" => {
                let Some(v) = args.get(i + 1) else {
                    die("missing value for --token");
                };
                token = Some(v.clone());
                i += 2;
            }
            _ => die(&format!("unexpected argument: {a}")),
        }
    }
    let state_dir = dir_arg.unwrap_or_else(|| die("missing --dir"));
    let root = root_arg.unwrap_or_else(|| {
        if state_dir.file_name().and_then(|s| s.to_str()) == Some(".nib") {
            state_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| default_root.to_path_buf())
        } else {
            default_root.to_path_buf()
        }
    });
    let name = name.unwrap_or_else(|| die("missing -n NAME"));
    let at_ms = at_ms.unwrap_or_else(|| die("missing --at-ms"));
    let token = token.unwrap_or_else(|| die("missing --token"));
    run_wake_wait(&root, &state_dir, &name, at_ms, &token)
}

/// One advisor seat: an OpenAI-compatible bridge (the hub's :18794/:18796/:18797
/// pattern, one sleeping box per seat) plus the per-chat budget and the
/// advisor_learn.py logger. From `advisor` in config, then NIB_ADVISOR_* env.
#[derive(Clone, Debug, PartialEq)]
struct AdvisorCfg {
    seat: String,
    bridge: String,
    model: String,
    budget_usd: f64,
    org: String,
    learn: Vec<String>,
    timeout_s: u64,
}

fn advisor_cfg_with(cfg: &Value, get_env: &dyn Fn(&str) -> Option<String>) -> Option<AdvisorCfg> {
    let a = &cfg["advisor"];
    let pick = |key: &str, env_key: &str| -> String {
        get_env(env_key)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| a[key].as_str().map(String::from))
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    let bridge = pick("bridge", "NIB_ADVISOR_BRIDGE");
    let model = pick("model", "NIB_ADVISOR_MODEL");
    if bridge.is_empty() || model.is_empty() {
        return None;
    }
    // Model editions: `editions.advisors` lists the advisor models this agent may pick, each with the
    // subscription seat its usage counts against. When the list is present, any other model is refused.
    let edition = edition_seat(cfg, &model);
    if edition == Some(None) {
        return None;
    }
    let seat = Some(pick("seat", "NIB_ADVISOR_SEAT"))
        .filter(|s| !s.is_empty())
        .or(edition.flatten())
        .unwrap_or_else(|| model.split('/').next().unwrap_or("advisor").to_string());
    let budget_usd = get_env("NIB_ADVISOR_BUDGET_USD")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .or_else(|| a["budget_usd"].as_f64())
        .unwrap_or(0.0);
    let org = Some(pick("org", "NIB_ORG"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "nib".into());
    let learn = match get_env("NIB_ADVISOR_LEARN").filter(|s| !s.trim().is_empty()) {
        Some(path) => vec!["python3".to_string(), path.trim().to_string()],
        None => match &a["learn"] {
            Value::String(s) if !s.trim().is_empty() => {
                vec!["python3".to_string(), s.trim().to_string()]
            }
            Value::Array(v) => v
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect(),
            _ => vec![],
        },
    };
    Some(AdvisorCfg {
        seat,
        bridge,
        model,
        budget_usd,
        org,
        learn,
        timeout_s: a["timeout_s"].as_u64().unwrap_or(600).max(1),
    })
}

/// None: no editions configured. Some(None): editions exist but this model is not one of them.
/// Some(Some(seat)): an allowed edition and its subscription seat.
fn edition_seat(cfg: &Value, model: &str) -> Option<Option<String>> {
    let list = cfg["editions"]["advisors"].as_array()?;
    Some(
        list.iter()
            .find(|e| e["model"].as_str() == Some(model))
            .map(|e| e["seat"].as_str().unwrap_or("advisor").to_string()),
    )
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Ask an OpenAI-compatible advisor bridge once. Returns the answer text and the usage object.
fn advisor_bridge_ask(
    bridge: &str,
    model: &str,
    prompt: &str,
    timeout_s: u64,
) -> Result<(String, Value), String> {
    let base = bridge.trim_end_matches('/');
    let url = if base.ends_with("/chat/completions") {
        base.to_string()
    } else if base.ends_with("/v1") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    };
    let body =
        json!({"model": model, "stream": false, "messages": [{"role": "user", "content": prompt}]});
    let http = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(timeout_s))
        .build();
    let v: Value = match http.post(&url).send_json(&body) {
        Ok(r) => r
            .into_json()
            .map_err(|e| format!("advisor bridge body: {e}"))?,
        Err(ureq::Error::Status(code, r)) => {
            return Err(format!(
                "advisor bridge HTTP {code}: {}",
                truncate(&r.into_string().unwrap_or_default(), 300)
            ))
        }
        Err(e) => return Err(format!("advisor bridge: {e}")),
    };
    let answer = v["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .to_string();
    Ok((answer, v["usage"].clone()))
}

/// API-equivalent price of one advisor answer, from its token usage. None when the model has no list price.
fn advisor_api_cost(model: &str, usage: &Value) -> Option<f64> {
    let pi = usage["prompt_tokens"].as_u64().unwrap_or(0);
    let pc = usage["prompt_tokens_details"]["cached_tokens"]
        .as_u64()
        .unwrap_or(0);
    let po = usage["completion_tokens"].as_u64().unwrap_or(0);
    let (cw, cw5, cw1h) = usage_cache_write_breakdown(usage);
    compute_api_list_cost_detailed(model, pi, pc, cw, cw5, cw1h, po)
}

/// `nib __advisor-relay BRIDGE MODEL USAGE_FILE`: the advisor command that
/// advisor_learn.py runs. Prompt on stdin, answer on stdout, usage to the file.
fn cmd_advisor_relay(args: &[String]) -> i32 {
    let [bridge, model, usage_file, ..] = args else {
        eprintln!("usage: nib __advisor-relay BRIDGE MODEL USAGE_FILE");
        return 2;
    };
    let mut prompt = String::new();
    if io::stdin().read_to_string(&mut prompt).is_err() {
        return 2;
    }
    let timeout = runtime_env_var("NIB_ADVISOR_TIMEOUT_S")
        .and_then(|s| s.parse().ok())
        .unwrap_or(600);
    match advisor_bridge_ask(bridge, model, &prompt, timeout) {
        Ok((answer, usage)) => {
            let _ = fs::write(usage_file, usage.to_string());
            print!("{answer}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn stdout_line(s: &str) {
    outln!("{s}");
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    // Set by the agent whose bash tool started this process. Read now, before this agent names itself.
    let parent = runtime_env_var("NIB_AGENT").filter(|s| !s.trim().is_empty());
    let root = find_root();
    let code = match args.first().map(|s| s.as_str()) {
        None => {
            if io::stdin().is_terminal() && io::stdout().is_terminal() {
                cmd_interactive(&root, &[], parent)
            } else {
                cmd_task(&root, &[], parent)
            }
        }
        Some("-h") | Some("--help") => {
            stdout_line(HELP);
            0
        }
        Some("-i") | Some("--interactive") => cmd_interactive(&root, &args[1..], parent),
        Some("-p") | Some("--print") => cmd_task(&root, &args, parent),
        Some("goal") => cmd_goal(&root, &args[1..], parent),
        Some("wake") => cmd_wake(&root, &args[1..], parent),
        Some("eta") => cmd_external("nib-eta", &args[1..]),
        Some("scaffold") => cmd_external("nib-scaffold", &args[1..]),
        Some("__wake-wait") => cmd_wake_wait(&root, &args[1..]),
        Some("__advisor-relay") => cmd_advisor_relay(&args[1..]),
        Some("--acp") => cmd_acp(&root, parent),
        Some("-V") | Some("--version") => {
            stdout_line(&format!("nib {}", env!("CARGO_PKG_VERSION")));
            0
        }
        // Interactive when there is no task and a person is at the terminal; otherwise a task run.
        Some(_) => {
            if parse_run_args(&args).is_ok_and(|p| p.task.is_none() && !p.print_mode)
                && io::stdin().is_terminal()
                && io::stdout().is_terminal()
            {
                cmd_interactive(&root, &args, parent)
            } else {
                cmd_task(&root, &args, parent)
            }
        }
    };
    process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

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

    /// An agent that holds `msgs` as if it had read them from disk.
    fn test_agent(dir: PathBuf, mut cfg: Value, msgs: Vec<Value>) -> Agent {
        cfg["require_wake_decision"] = json!(false);
        fs::create_dir_all(&dir).unwrap();
        let disk = transcript_to_jsonl(&msgs);
        if !disk.is_empty() {
            fs::write(dir.join(TRANSCRIPT), &disk).unwrap();
        }
        // Under `.nib/agents/<name>` the root is three levels up.
        let is_nib_agents = dir
            .parent()
            .and_then(Path::file_name)
            .and_then(|f| f.to_str())
            == Some("agents")
            && dir
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|f| f.to_str())
                == Some(".nib");
        let root = if is_nib_agents {
            dir.parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        } else {
            dir.parent().map(Path::to_path_buf)
        }
        .unwrap_or_else(|| dir.clone());
        let cwd = root.clone();
        let state_dir = root.join(".nib");
        let name = dir
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("")
            .to_string();
        let codex_session_id = new_uuid_v4(&dir);
        Agent {
            dir,
            root,
            state_dir,
            cwd,
            name,
            registry: PathBuf::new(),
            cfg,
            msgs,
            disk,
            last_good_len: None,
            pending: vec![],
            turn: 0,
            timing: Timing::default(),
            queue_notice_ms: 0,
            run_queued_ms: 0,
            last_queue_wait_s: 0,
            tok_in: 0,
            tok_out: 0,
            tok_cached: 0,
            tok_cache_write: 0,
            empties: 0,
            schema_nudges: 0,
            unrun_cmd_nudges: 0,
            wake_decision_nudges: 0,
            last_pre_wake_nudge_content: String::new(),
            ctx: 0,
            compacted_since_usage: false,
            cost: 0.0,
            api_cost: 0.0,
            opencode_allowance_usd: 0.0,
            cost_basis: String::new(),
            opencode_account: None,
            opencode_5h_pct: None,
            opencode_wk_pct: None,
            opencode_burn_multiplier: None,
            last_opencode_meta: None,
            parent: None,
            task: String::new(),
            goal: None,
            goal_status: None,
            next_wake_at: None,
            next_wake_at_ms: None,
            next_wake_reason: None,
            started_ms: now_ms() as u64,
            last_error: String::new(),
            model_served: None,
            by_model: BTreeMap::new(),
            model_switches: vec![],
            edit_count: 0,
            edit_history: vec![],
            start: Instant::now(),
            bg: 0,
            quiet: true,
            interactive: false,
            ephemeral: false,
            single_shot: false,
            color: false,
            cancel: Arc::new(AtomicBool::new(false)),
            use_global_cancel: false,
            retry_base_ms: 1,
            last_cmd: String::new(),
            repeats: 0,
            acp_sink: None,
            work_dir: None,
            mcp: mcp::McpManager::default(),
            sub_session: None,
            agy_proc: None,
            codex_session_id,
            codex_turn_state: None,
            codex_cookies: BTreeMap::new(),
            codex_http: None,
            effort_escalation_logged: false,
        }
    }

    type MockResp = (u16, Vec<(&'static str, &'static str)>, Value);
    type MockServer = (
        String,
        std::sync::mpsc::Receiver<(String, Value, String)>,
        thread::JoinHandle<()>,
    );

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
        let ids: Vec<&str> = m
            .iter()
            .map(|x| x["tool_call_id"].as_str().unwrap_or("-"))
            .collect();
        assert_eq!(ids, vec!["-", "-", "a", "b", "-", "-"]);
        assert!(m[4].get("tool_calls").is_none());
        let mut ok = m.clone();
        repair_pairs(&mut ok);
        assert_eq!(ok, m);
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

        let cfg = load_config_env(
            &tmp.0,
            None,
            &[("model".into(), "claude-sonnet-5-5".into())],
            &|k| (k == "ANTHROPIC_API_KEY").then(|| "1".into()),
        );
        assert_eq!(cfg["max_turns"], 42);
        assert_eq!(cfg["api_base"], "https://api.anthropic.com/v1");
        assert_eq!(cfg["api_key_env"], "ANTHROPIC_API_KEY");
        assert_eq!(cfg["api_format"], "anthropic");

        let cfg_or = load_config_env(&tmp.0, None, &[], &|k| {
            (k == "OPENROUTER_API_KEY").then(|| "1".into())
        });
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
        assert_eq!(
            budget_request_timeout(300.0, 0.0, 999.0),
            Some(Duration::from_secs(300))
        );
        // plenty left: base timeout
        assert_eq!(
            budget_request_timeout(300.0, 8.0, 10.0),
            Some(Duration::from_secs(300))
        );
        // 60s left of an 8 min budget: capped to remaining
        assert_eq!(
            budget_request_timeout(300.0, 8.0, 420.0),
            Some(Duration::from_secs(60))
        );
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

        // Verify request_messages() -> canonicalize_transcript_msgs_with preserves image_url parts
        // across OpenAI, Anthropic, and subscription CLI formatting.
        let tmp = TempDir::new("img-preserve");
        let ag = test_agent(tmp.0.join(".nib/agents/main"), defaults(), msgs);
        let req_msgs = ag.request_messages();
        let oai_body = ag.openai_req_body();
        let oai_user = oai_body["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(
            oai_user["content"][0],
            json!({"type": "text", "text": "img"})
        );
        assert_eq!(
            oai_user["content"][1],
            json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}})
        );
        let ant_via_req =
            openai_to_anthropic_req("claude-sonnet-5-5", 1024, &req_msgs, false, false);
        let ant_last = ant_via_req["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(ant_last["content"][2]["type"], "image");
        assert_eq!(ant_last["content"][2]["source"]["data"], "AAAA");
        let cli_conv = format_cli_conv(&req_msgs);
        assert!(
            cli_conv.contains("[image attached]"),
            "cli conv missing image marker: {cli_conv}"
        );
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
        assert_eq!(
            req_nocache["messages"][2]["content"][0]["type"],
            "tool_result"
        );
        assert_eq!(req_nocache["messages"][2]["content"][1]["type"], "text");
        assert!(req_nocache["messages"][2]["content"][1]
            .get("cache_control")
            .is_none());
        assert_eq!(
            req_nocache["tools"][0]["input_schema"]["required"][0],
            "command"
        );
        assert!(req_nocache["tools"][0].get("cache_control").is_none());

        let req_cached = openai_to_anthropic_req("claude-sonnet-5-5", 2048, &msgs, true, false);
        assert_eq!(req_cached["system"][0]["text"], "sys prompt");
        assert_eq!(
            req_cached["system"][0]["cache_control"]["type"],
            "ephemeral"
        );
        assert_eq!(req_cached["tools"][1]["cache_control"]["type"], "ephemeral");
        assert_eq!(
            req_cached["messages"][2]["content"][1]["cache_control"]["type"],
            "ephemeral"
        );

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
        assert_eq!(
            anthropic_to_openai_resp(&max_tok_resp)["choices"][0]["finish_reason"],
            "length"
        );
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
        mk(
            &tmp.0,
            ".nib/skills/prove",
            "---\nname: prove\ndescription: Run the test before claiming.\n---\nbody\n",
        );
        mk(
            &tmp.0,
            ".nib/skills/plain",
            "# Title\n\nFirst line is the description.\n",
        );
        mk(
            &home.0,
            ".config/nib/skills/prove",
            "---\ndescription: home copy\n---\n",
        );
        mk(
            &home.0,
            ".config/nib/skills/extra",
            "---\ndescription: from home\n---\n",
        );
        fs::create_dir_all(tmp.0.join(".nib/skills/empty")).unwrap();
        let sk = find_skills(&tmp.0, Some(&home.0));
        let names: Vec<&str> = sk.iter().map(|s| s.0.as_str()).collect();
        assert_eq!(names, ["plain", "prove", "extra"]);
        assert_eq!(sk[0].1, "First line is the description.");
        assert_eq!(sk[1].1, "Run the test before claiming.");
        let block = skills_block(&sk);
        assert!(block.contains("- prove: Run the test before claiming. ("));
        assert!(block
            .replace('\\', "/")
            .contains(".nib/skills/prove/SKILL.md"));
        assert_eq!(skills_block(&[]), "");
    }

    #[test]
    fn test_write_nib_agents_md_no_clobber() {
        let tmp = TempDir::new("nib-agents-md");
        write_nib_agents_md(&tmp.0);
        let p = tmp.0.join(".nib/AGENTS.md");
        assert_eq!(fs::read_to_string(&p).unwrap(), NIB_AGENTS_MD);
        assert!(NIB_AGENTS_MD.contains("## Primitives"));
        assert!(NIB_AGENTS_MD.contains("## Concepts"));

        fs::write(&p, "# my rules\n").unwrap();
        write_nib_agents_md(&tmp.0);
        assert_eq!(fs::read_to_string(&p).unwrap(), "# my rules\n");
    }

    #[test]
    fn test_transcript_edit_is_adopted_or_rejected() {
        let tmp = TempDir::new("transcript-edit");
        let dir = tmp.0.join("agent");
        let mut agent = test_agent(
            dir.clone(),
            defaults(),
            vec![json!({"role": "user", "content": "first"})],
        );
        assert!(agent.save("running", None));

        // An edit made under the lock replaces what nib holds.
        fs::write(
            dir.join(TRANSCRIPT),
            "{\"role\":\"user\",\"content\":\"trimmed\"}\n",
        )
        .unwrap();
        assert!(agent.save("running", None));
        assert_eq!(agent.msgs.len(), 1);
        assert_eq!(agent.msgs[0]["content"], "trimmed");

        // A file that does not parse is left as written: nib keeps its own
        // view in `transcript.nib.jsonl` and is recorded as `errored`.
        fs::write(dir.join(TRANSCRIPT), "{not-json").unwrap();
        assert!(!agent.save("running", None));
        assert_eq!(read_meta(&dir)["status"], "errored");
        assert_eq!(read_meta(&dir)["reason"], "invalid_transcript");
        assert_eq!(
            fs::read_to_string(dir.join(TRANSCRIPT)).unwrap(),
            "{not-json"
        );
        assert_eq!(
            fs::read_to_string(dir.join("transcript.nib.jsonl")).unwrap(),
            transcript_to_jsonl(&agent.msgs)
        );
        assert_eq!(agent.msgs[0]["content"], "trimmed");

        let kinds: Vec<String> = fs::read_to_string(dir.join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|l| {
                serde_json::from_str::<Value>(l).unwrap()["kind"]
                    .as_str()
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "transcript_edited".to_string(),
                "transcript_edit_rejected".to_string()
            ]
        );
    }

    #[test]
    fn test_transcript_corrupt_edit_auto_recovers_from_last_good() {
        let tmp = TempDir::new("transcript-autorecover");
        let dir = tmp.0.join("agent");
        let mut agent = test_agent(
            dir.clone(),
            defaults(),
            vec![json!({"role": "user", "content": "first"})],
        );
        assert!(agent.save("running", None));

        // last-known-good snapshot exists; the transcript is then hand-edited
        // into invalid JSONL.
        let good = "{\"role\":\"user\",\"content\":\"from-last-good\"}\n";
        fs::write(dir.join(LAST_GOOD_TRANSCRIPT), good).unwrap();
        fs::write(dir.join(TRANSCRIPT), "{not-json").unwrap();

        // save() recovers instead of stopping: transcript is restored from
        // last_good, the corrupt file is kept aside, and the agent stays live.
        assert!(agent.save("running", None));
        assert_ne!(read_meta(&dir)["status"], "errored");
        assert_eq!(fs::read_to_string(dir.join(TRANSCRIPT)).unwrap(), good);
        assert_eq!(agent.msgs[0]["content"], "from-last-good");
        let corrupt: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("transcript.corrupt-"))
            .collect();
        assert_eq!(corrupt.len(), 1);
        assert_eq!(
            fs::read_to_string(dir.join(&corrupt[0])).unwrap(),
            "{not-json"
        );
        let kinds: Vec<String> = fs::read_to_string(dir.join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|l| {
                serde_json::from_str::<Value>(l).unwrap()["kind"]
                    .as_str()
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        assert_eq!(kinds.last().unwrap(), "transcript_autorecovered");
    }

    #[test]
    fn test_agent_run_openai_retries_and_tool_loop() {
        let tmp = TempDir::new("oai-run");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (base, rx, handle) = spawn_mock_http(vec![
            (429, json!({"error": "rate limit"})),
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "   "}}], "usage": {"prompt_tokens": 5, "completion_tokens": 0}}),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "length", "message": {"role": "assistant", "content": "partial"}}], "usage": {"prompt_tokens": 5, "completion_tokens": 10}}),
            ),
            (
                200,
                json!({
                    "choices": [{"finish_reason": "tool_calls", "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo nib_ok\"}"}}]
                    }}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5}
                }),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "finished"}}], "usage": {"prompt_tokens": 20, "completion_tokens": 4}}),
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![
                json!({"role": "system", "content": "sys"}),
                json!({"role": "user", "content": "run echo"}),
            ],
        );
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();

        let mut reqs = vec![];
        while let Ok(r) = rx.try_recv() {
            reqs.push(r);
        }
        assert_eq!(reqs.len(), 5);
        assert!(reqs[0].0.starts_with("POST /v1/chat/completions"));
        assert!(agent
            .msgs
            .iter()
            .any(|m| m["role"] == "tool" && m["content"].as_str().unwrap().contains("nib_ok")));
        assert_eq!(read_meta(&dir)["status"], "stopped");
    }

    #[test]
    fn test_agent_run_anthropic_loop() {
        let tmp = TempDir::new("anth-run");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (base, rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "stop_reason": "tool_use",
                    "content": [{"type": "tool_use", "id": "tu1", "name": "bash", "input": {"command": "printf anth_ok"}}],
                    "usage": {"input_tokens": 12, "output_tokens": 8}
                }),
            ),
            (
                200,
                json!({
                    "stop_reason": "end_turn",
                    "content": [{"type": "text", "text": "all good"}],
                    "usage": {"input_tokens": 25, "output_tokens": 6}
                }),
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("claude-sonnet-5-5");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("anthropic");
        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![
                json!({"role": "system", "content": "sys"}),
                json!({"role": "user", "content": "go"}),
            ],
        );
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();

        let r1 = rx.recv().unwrap();
        let r2 = rx.recv().unwrap();
        assert!(r1.0.starts_with("POST /v1/messages"));
        assert!(r1
            .2
            .to_ascii_lowercase()
            .contains("anthropic-version: 2023-06-01"));
        assert_eq!(r2.1["messages"][2]["content"][0]["type"], "tool_result");
        assert!(r2.1["messages"][2]["content"][0]["content"]
            .as_str()
            .unwrap()
            .contains("anth_ok"));
        assert_eq!(read_meta(&dir)["status"], "stopped");
    }

    #[test]
    fn test_agent_self_edits_transcript_via_bash() {
        let tmp = TempDir::new("self-edit");
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let tpath = dir.join(TRANSCRIPT);
        let py = test_python();
        let mut hex = String::new();
        for b in tpath.to_string_lossy().as_bytes() {
            use std::fmt::Write;
            let _ = write!(hex, "{b:02x}");
        }
        let edit_cmd = format!(
            "{py} -c \"import pathlib;p=pathlib.Path(bytes.fromhex('{hex}').decode());lines=[l for l in p.read_text().splitlines() if l.strip()];p.write_text(lines[0]+'\\n')\""
        );

        let (base, rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "choices": [{"finish_reason": "tool_calls", "message": {
                        "role": "assistant", "content": "",
                        "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo BIG_LOG_PAYLOAD\"}"}}]
                    }}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"finish_reason": "tool_calls", "message": {
                        "role": "assistant", "content": "",
                        "tool_calls": [{"id": "c2", "type": "function", "function": {"name": "bash", "arguments": json!({"command": edit_cmd}).to_string()}}]
                    }}],
                    "usage": {"prompt_tokens": 50, "completion_tokens": 5}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "compacted and done"}}],
                    "usage": {"prompt_tokens": 20, "completion_tokens": 4}
                }),
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "user", "content": "compact"})],
        );
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();

        let _r1 = rx.recv().unwrap();
        let r2 = rx.recv().unwrap();
        let r3 = rx.recv().unwrap();
        assert_eq!(r2.1["messages"].as_array().unwrap().len(), 4);
        assert_eq!(r3.1["messages"].as_array().unwrap().len(), 4);
        assert_eq!(r3.1["messages"][2]["tool_calls"][0]["id"], "c2");
        assert!(fs::read_to_string(dir.join("events.jsonl"))
            .unwrap()
            .contains("\"kind\":\"transcript_edited\""));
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
        let res = agent.bash(
            &json!({"command": format!("{py} -c \"import time; time.sleep(10)\""), "timeout_s": 1}),
        );
        assert!(
            res.contains("[killed after 1s timeout"),
            "unexpected output: {res}"
        );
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
            vec![json!({"role": "user", "content": "go"})],
        );
        assert_eq!(agent.run(), 0);
        let meta = read_meta(&dir);
        assert_eq!(meta["status"], "stopped");
        assert_eq!(meta["tok_cached"], 19);
        assert!(agent.meter().contains("(19 cached)"));

        // Exit code 2 stops immediately without retrying.
        let fail_script = tmp.0.join("fail.py");
        fs::write(
            &fail_script,
            "import sys\nsys.stderr.write('auth error')\nsys.exit(2)\n",
        )
        .unwrap();
        let mut cfg2 = defaults();
        cfg2["model_cmd"] = json!([py, fail_script.to_string_lossy()]);
        let mut agent2 = test_agent(
            dir.clone(),
            cfg2,
            vec![json!({"role": "user", "content": "go"})],
        );
        assert_eq!(agent2.run(), 1);
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert_eq!(
            evs.lines()
                .filter(|l| l.contains("\"kind\":\"model_error\""))
                .count(),
            1
        );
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
            (
                429,
                vec![("Retry-After", "1")],
                json!({"error": "slow down"}),
            ),
            (200, vec![], json!({"error": {"message": "overloaded"}})),
            (
                200,
                vec![],
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "ok"}}], "usage": {"prompt_tokens": 8, "completion_tokens": 2}}),
            ),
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
            vec![
                json!({"role": "system", "content": "sys"}),
                json!({"role": "user", "content": "go"}),
            ],
        );
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();

        let req = rx.recv().unwrap();
        assert_eq!(req.1["reasoning_effort"], "medium");
        assert_eq!(read_meta(&dir)["status"], "stopped");
        assert_eq!(read_meta(&dir)["turn"], 1);
    }

    #[test]
    fn eta_meta_field_survives_meter_save() {
        let tmp = TempDir::new("eta-meta");
        let mut a = test_agent(
            tmp.0.join("main"),
            defaults(),
            vec![json!({"role": "user", "content": "first"})],
        );
        let eta = json!({"id": "x1", "title": "demo", "eta_at": "2026-12-20T00:30:00Z", "cost_usd": 3.0, "status": "in_flight", "overdue": false});
        fs::create_dir_all(&a.dir).unwrap();
        fs::write(a.dir.join("meta.json"), json!({"eta": eta}).to_string()).unwrap();
        assert!(a.save("stopped", None));
        let meta = read_meta(&a.dir);
        assert_eq!(meta["eta"]["id"], json!("x1"));
        assert_eq!(meta["eta"]["cost_usd"], json!(3.0));
        assert_eq!(meta["status"], json!("stopped"));
    }

    fn auto_rearm_agent(tmp: &TempDir, cfg: Value) -> Agent {
        let dir = tmp.0.join(".nib").join("agents").join("main");
        let a = test_agent(dir, cfg, vec![json!({"role": "user", "content": "go"})]);
        fs::create_dir_all(&a.dir).unwrap();
        a
    }

    #[test]
    fn auto_rearm_arms_wake_when_none_armed() {
        // Audit RP-09: an abnormal stop (max_turns / budget / model_error) must leave a wake armed.
        let tmp = TempDir::new("auto-rearm");
        let mut a = auto_rearm_agent(&tmp, defaults());
        let before = now_ms() as u64;
        a.auto_rearm_wake("max_turns");
        let w = read_wake_state(&a.dir).expect("wake.json armed");
        assert!((before + 119_000..=before + 125_000).contains(&w.wake_at_ms), "{}", w.wake_at_ms);
        assert_eq!(w.reason.as_deref(), Some("auto-rearm after max_turns stop"));
        let ev = fs::read_to_string(a.dir.join("events.jsonl")).unwrap_or_default();
        assert!(ev.contains("\"kind\":\"auto_rearm\""), "{ev}");
        let meta = read_meta(&a.dir);
        assert_eq!(meta["next_wake_at"], json!(w.wake_at));
    }

    #[test]
    fn auto_rearm_keeps_existing_future_wake() {
        let tmp = TempDir::new("auto-rearm-keep");
        let mut a = auto_rearm_agent(&tmp, defaults());
        let wake_at = now_ms() as u64 + 3_600_000;
        set_wake_state_in(&a.root, &a.state_dir, &a.name, wake_at, Some("keep me"), false, "test").unwrap();
        a.auto_rearm_wake("model_error");
        let w = read_wake_state(&a.dir).unwrap();
        assert_eq!(w.wake_at_ms, wake_at);
        assert_eq!(w.reason.as_deref(), Some("keep me"));
    }

    #[test]
    fn auto_rearm_can_be_disabled_and_overflow_waits_longer() {
        let tmp = TempDir::new("auto-rearm-off");
        let mut cfg = defaults();
        cfg["auto_rearm"] = json!(false);
        let mut a = auto_rearm_agent(&tmp, cfg);
        a.auto_rearm_wake("max_turns");
        assert!(read_wake_state(&a.dir).is_none());

        let tmp2 = TempDir::new("auto-rearm-overflow");
        let mut cfg2 = defaults();
        cfg2["auto_rearm_overflow_s"] = json!(5);
        let mut b = auto_rearm_agent(&tmp2, cfg2);
        let before = now_ms() as u64;
        b.auto_rearm_wake("context_overflow");
        let w = read_wake_state(&b.dir).expect("wake.json armed");
        assert!((before + 4_900..=before + 8_000).contains(&w.wake_at_ms), "{}", w.wake_at_ms);
        assert_eq!(w.reason.as_deref(), Some("auto-rearm after context_overflow stop"));
    }

    #[test]
    fn auto_rearm_default_on_and_env_override() {
        let d = defaults_with(&|_| None);
        assert_eq!(d["auto_rearm"], json!(true));
        assert_eq!(d["auto_rearm_delay_s"], json!(120));
        assert_eq!(d["auto_rearm_overflow_s"], json!(1800));
        let tmp = TempDir::new("auto-rearm-env");
        let sd = tmp.0.join(".nib");
        let off = load_config_env_in(&tmp.0, &sd, None, &[], &|k| (k == "NIB_AUTO_REARM").then(|| "0".into()));
        assert_eq!(off["auto_rearm"], json!(false));
        let slow = load_config_env_in(&tmp.0, &sd, None, &[], &|k| (k == "NIB_AUTO_REARM_DELAY_S").then(|| "45".into()));
        assert_eq!(slow["auto_rearm_delay_s"], json!(45));
    }

    #[cfg(unix)]
    fn install_fake_nib_task(dir: &Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("nib-task.log");
        let bin = dir.join("nib-task");
        let script = format!(
            "#!/bin/sh\n{{ printf 'ARGS:%s\\n' \"$*\"; printf 'NIB_AGENT=%s\\nNIB_TASK_ID=%s\\nNIB_TURN_TEXT=%s\\n' \"$NIB_AGENT\" \"$NIB_TASK_ID\" \"$NIB_TURN_TEXT\"; }} >> '{}'\n",
            log.display()
        );
        fs::write(&bin, script).unwrap();
        let mut perm = fs::metadata(&bin).unwrap().permissions();
        perm.set_mode(0o755);
        fs::set_permissions(&bin, perm).unwrap();
        (bin, log)
    }

    #[cfg(unix)]
    fn wait_for_log(log: &Path) -> String {
        for _ in 0..40 {
            if let Ok(s) = fs::read_to_string(log) {
                if !s.trim().is_empty() {
                    return s;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        fs::read_to_string(log).unwrap_or_default()
    }

    #[cfg(unix)]
    #[test]
    fn task_heartbeat_turn_calls_helper_with_turn_context() {
        let tmp = TempDir::new("hb-turn");
        let dir = tmp.0.join("main");
        let (bin, log) = install_fake_nib_task(&tmp.0);
        let mut cfg = defaults();
        cfg["task_heartbeat_bin"] = json!(bin.to_str().unwrap());
        let agent = test_agent(
            dir,
            cfg,
            vec![
                json!({"role": "system", "content": "sys"}),
                json!({"role": "user", "content": "work on task_id=t-abc please"}),
            ],
        );
        agent.task_heartbeat_turn();
        let out = wait_for_log(&log);
        assert!(out.contains("ARGS:heartbeat --from-harness --agent main --chat main"), "log: {out}");
        assert!(out.contains("NIB_AGENT=main"), "log: {out}");
        assert!(out.contains("work on task_id=t-abc please"), "log: {out}");
    }

    #[test]
    fn task_heartbeat_turn_missing_helper_is_a_noop() {
        let tmp = TempDir::new("hb-missing");
        let dir = tmp.0.join("main");
        let mut cfg = defaults();
        cfg["task_heartbeat_bin"] = json!(tmp.0.join("no-such-nib-task").to_str().unwrap());
        let agent = test_agent(dir, cfg, vec![json!({"role": "user", "content": "hi"})]);
        agent.task_heartbeat_turn(); // must not panic
    }

    #[cfg(unix)]
    #[test]
    fn task_heartbeat_turn_can_be_disabled() {
        let tmp = TempDir::new("hb-off");
        let dir = tmp.0.join("main");
        let (bin, log) = install_fake_nib_task(&tmp.0);
        let mut cfg = defaults();
        cfg["task_heartbeat_bin"] = json!(bin.to_str().unwrap());
        cfg["task_heartbeat"] = json!(false);
        let agent = test_agent(dir, cfg, vec![json!({"role": "user", "content": "hi"})]);
        agent.task_heartbeat_turn();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!log.exists(), "helper must not run when disabled");
    }

    #[test]
    fn last_user_text_reads_string_and_block_content() {
        let tmp = TempDir::new("hb-text");
        let dir = tmp.0.join("main");
        let a = test_agent(
            dir.clone(),
            defaults(),
            vec![
                json!({"role": "user", "content": "first"}),
                json!({"role": "assistant", "content": "ok"}),
                json!({"role": "user", "content": [{"type": "text", "text": "second block"}]}),
            ],
        );
        assert_eq!(a.last_user_text().as_deref(), Some("second block"));
        let b = test_agent(dir, defaults(), vec![json!({"role": "assistant", "content": "none"})]);
        assert_eq!(b.last_user_text(), None);
    }

    #[test]
    fn cmd_external_missing_binary_returns_127() {
        assert_eq!(cmd_external("nib-definitely-not-installed-xyz", &["list".to_string()]), 127);
    }

    #[test]
    fn test_resume_preserves_counters_from_meta() {
        let tmp = TempDir::new("resume-meta");
        let mut a1 = test_agent(
            tmp.0.join("main"),
            defaults(),
            vec![json!({"role": "user", "content": "first"})],
        );
        a1.turn = 3;
        a1.tok_in = 100;
        a1.tok_out = 25;
        a1.tok_cached = 40;
        a1.ctx = 125;
        a1.cost = 0.015;
        assert!(a1.save("stopped", None));

        let prev = read_meta(&a1.dir);
        let (base, _rx, handle) = spawn_mock_http(vec![(
            200,
            json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "resumed ok"}}], "usage": {"prompt_tokens": 50, "completion_tokens": 10, "prompt_tokens_details": {"cached_tokens": 30}}}),
        )]);
        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut a2 = open_agent(&tmp.0, a1.dir.clone(), false, cfg, None, false, false).unwrap();
        a2.quiet = true;
        a2.push_msg(json!({"role": "user", "content": "follow up"}));
        assert_eq!(a2.run(), 0);
        handle.join().unwrap();
        let meta = read_meta(&a1.dir);
        assert_eq!(meta["turn"], 4);
        assert_eq!(meta["tok_in"], 150);
        assert_eq!(meta["tok_out"], 35);
        assert_eq!(meta["tok_cached"], 70);
        assert_eq!(prev["started"], meta["started"]);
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
        let (resp, cancelled) = parse_openai_sse(
            io::Cursor::new(sse.as_bytes()),
            &|| false,
            |t| streamed.push_str(t),
            |_| {},
        )
        .unwrap();
        assert!(!cancelled);
        assert_eq!(streamed, "Hello ");
        assert_eq!(resp["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(resp["choices"][0]["message"]["content"], "Hello ");
        assert_eq!(
            resp["choices"][0]["message"]["tool_calls"][0]["id"],
            "call_abc"
        );
        assert_eq!(
            resp["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "bash"
        );
        assert_eq!(
            resp["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"ls\"}"
        );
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
        let (resp, cancelled) = parse_anthropic_sse(
            io::Cursor::new(sse.as_bytes()),
            &|| false,
            |t| streamed.push_str(t),
            |_| {},
        )
        .unwrap();
        assert!(!cancelled);
        assert_eq!(streamed, "Check ");
        assert_eq!(resp["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(resp["choices"][0]["message"]["tool_calls"][0]["id"], "tu_1");
        assert_eq!(
            resp["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"pwd\"}"
        );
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
        assert_eq!(
            oa_resp["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"id\"}"
        );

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
        assert_eq!(
            ant_resp["choices"][0]["message"]["tool_calls"][0]["id"],
            "tu_r1"
        );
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
        assert!(
            res.contains("[interrupted by user while executing bash]"),
            "unexpected res: {res}"
        );
    }

    #[test]
    fn test_interactive_repl_slash_commands_and_multiturn_streaming() {
        let tmp = TempDir::new("repl");
        let root = &tmp.0;
        let dir = root.join(".nib/agents/main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        fs::create_dir_all(root.join(".nib/skills/demo")).unwrap();
        fs::write(
            root.join(".nib/skills/demo/SKILL.md"),
            "---\nname: demo\ndescription: Demo skill.\n---\nBody\n",
        )
        .unwrap();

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

        let script = "/help\nrun echo check\n/cost\nnow finish up\n/exit\n";
        let mut cursor = io::Cursor::new(script.as_bytes());
        let rc = run_interactive_loop(&mut agent, root, "main", &mut cursor);
        handle.join().unwrap();

        assert_eq!(rc, 0);
        assert_eq!(agent.turn, 3);
        assert_eq!(agent.tok_cached, 90);
        assert_eq!(read_meta(&dir)["status"], "stopped");
        assert!(agent
            .msgs
            .iter()
            .any(|m| m["role"] == "tool" && m["content"].as_str().unwrap().contains("repl_ok")));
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
        let rc = run_interactive_loop(&mut agent, root, "main", &mut cursor);
        handle.join().unwrap();

        assert_eq!(rc, 0);
        assert_eq!(agent.turn, 1);
        assert_eq!(fs::read_to_string(root.join("bang.txt")).unwrap(), "ok");
        let req_json: Value = serde_json::from_str(&rx.recv().unwrap()).unwrap();
        let user_msg = req_json["messages"][1]["content"].as_str().unwrap();
        assert!(
            user_msg.contains("first line\nsecond line"),
            "missing multiline prompt: {user_msg}"
        );
    }

    #[test]
    fn test_prompt_and_schema_timeout_defaults() {
        let tmp = TempDir::new("timeout-prompt");
        let dir = tmp.0.join(".nib/agents/main");

        let agent = test_agent(
            dir.clone(),
            defaults(),
            vec![json!({"role": "user", "content": "check"})],
        );
        let msgs = agent.request_messages();
        assert_eq!(msgs[0]["role"], "system");
        let sys = msgs[0]["content"].as_str().unwrap();
        assert!(
            sys.contains("default timeout is 120s (pass timeout_s up to 3600 or background=true"),
            "unexpected sys: {sys}"
        );

        let mut custom_cfg = defaults();
        custom_cfg["timeout_s"] = json!(180);
        custom_cfg["max_timeout_s"] = json!(7200);
        let custom = test_agent(
            dir,
            custom_cfg,
            vec![json!({"role": "user", "content": "check"})],
        );
        let custom_sys = custom.system_message();
        assert!(
            custom_sys
                .contains("default timeout is 180s (pass timeout_s up to 7200 or background=true"),
            "unexpected custom sys: {custom_sys}"
        );

        let ant_req = openai_to_anthropic_req("claude-sonnet-5-5", 2048, &msgs, false, false);
        let ant_desc = ant_req["tools"][0]["input_schema"]["properties"]["timeout_s"]
            ["description"]
            .as_str()
            .unwrap();
        assert!(
            ant_desc.contains("default 120"),
            "unexpected anthropic schema desc: {ant_desc}"
        );

        let oai_req = agent.openai_req_body();
        let oai_desc = oai_req["tools"][0]["function"]["parameters"]["properties"]["timeout_s"]
            ["description"]
            .as_str()
            .unwrap();
        assert!(
            oai_desc.contains("default 120"),
            "unexpected openai schema desc: {oai_desc}"
        );
    }

    #[test]
    fn test_parse_run_args_and_resolve_task() {
        let s = |xs: &[&str]| xs.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();

        let p = parse_run_args(&s(&[
            "-m",
            "gpt-6.2-astra",
            "--fresh",
            "model_extra=1",
            "fix tests",
            "-n",
            "rev",
        ]))
        .unwrap();
        assert_eq!(
            p,
            ParsedRunArgs {
                name: "rev".into(),
                name_explicit: true,
                fresh: true,
                print_mode: false,
                task: Some("fix tests".into()),
                over: vec![
                    ("model".into(), "gpt-6.2-astra".into()),
                    ("model_extra".into(), "1".into())
                ],
            }
        );

        // No name: the agent is `main`.
        assert_eq!(
            parse_run_args(&[]).unwrap(),
            ParsedRunArgs {
                name: "main".into(),
                name_explicit: false,
                fresh: false,
                print_mode: false,
                task: None,
                over: vec![]
            }
        );

        let before = parse_run_args(&s(&["model=gpt-6.2-astra", "fix tests"])).unwrap();
        assert_eq!(before.task.as_deref(), Some("fix tests"));
        assert_eq!(before.over, vec![("model".into(), "gpt-6.2-astra".into())]);

        let bare = parse_run_args(&s(&["--no-tools", "-n", "quick", "answer"])).unwrap();
        assert_eq!(bare.name, "quick");
        assert_eq!(bare.over, vec![("no_tools".into(), "true".into())]);

        let dashdash = parse_run_args(&s(&["--model", "claude-sonnet-5-5", "--", "a=b"])).unwrap();
        assert_eq!(dashdash.task.as_deref(), Some("a=b"));
        assert_eq!(
            dashdash.over,
            vec![("model".into(), "claude-sonnet-5-5".into())]
        );

        let leading_dash = parse_run_args(&s(&["--", "-literal-task"])).unwrap();
        assert_eq!(leading_dash.task.as_deref(), Some("-literal-task"));

        let with_file = parse_run_args(&s(&["@prompt.md"])).unwrap();
        assert_eq!(with_file.task.as_deref(), Some("@prompt.md"));

        assert_eq!(
            parse_run_args(&s(&["-d", "go"])).unwrap_err(),
            "unknown option: -d"
        );
        assert_eq!(
            parse_run_args(&s(&["-m"])).unwrap_err(),
            "missing value for -m"
        );
        assert_eq!(
            parse_run_args(&s(&["--model"])).unwrap_err(),
            "missing value for --model"
        );
        assert_eq!(
            parse_run_args(&s(&["--bogus", "go"])).unwrap_err(),
            "unknown option: --bogus"
        );
        assert_eq!(
            parse_run_args(&s(&["one", "two"])).unwrap_err(),
            "unexpected argument: two"
        );

        let mut pipe = io::Cursor::new(b"summarize diff\n");
        assert_eq!(
            resolve_task_text("-", &mut pipe).unwrap(),
            "summarize diff\n"
        );
        let mut pipe2 = io::Cursor::new(b"check bug");
        assert_eq!(resolve_task_text("@-", &mut pipe2).unwrap(), "check bug");
        let mut empty_pipe = io::Cursor::new(b"   \n");
        assert_eq!(
            resolve_task_text("-", &mut empty_pipe).unwrap_err(),
            "empty task on stdin"
        );
        assert_eq!(
            resolve_task_text("check bug", &mut empty_pipe).unwrap(),
            "check bug"
        );
    }

    #[test]
    fn test_interactive_resume_banner_and_fresh() {
        let tmp = TempDir::new("resume-fresh");
        let dir = tmp.0.join("main");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("meta.json"), r#"{"turn":3,"ctx":1400}"#).unwrap();

        let p = parse_run_args(&["--fresh".into()]).unwrap();
        assert!(p.fresh);
        assert!(p.task.is_none());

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
        assert!(!dir.join(TRANSCRIPT).exists());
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
        fs::write(
            tmp.0.join(".nib/config.json"),
            serde_json::to_string_pretty(&blank_init).unwrap(),
        )
        .unwrap();

        let kept_global = load_config_env(&tmp.0, Some(&home.0), &[], &|_| None);
        assert_eq!(kept_global["model"], "global-model");
        assert_eq!(kept_global["api_base"], "http://127.0.0.1:11434/v1");
        assert_eq!(kept_global["api_key_env"], "CUSTOM_KEY");
        assert_eq!(kept_global["max_turns"], 15);
        assert_eq!(kept_global["max_cost_usd"], 2.5);

        let mut edited_init = blank_init.clone();
        edited_init["max_turns"] = json!(50);
        fs::write(
            tmp.0.join(".nib/config.json"),
            serde_json::to_string_pretty(&edited_init).unwrap(),
        )
        .unwrap();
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

        fs::write(
            tmp.0.join(".nib/config.json"),
            serde_json::to_string_pretty(&blank_init).unwrap(),
        )
        .unwrap();
        let env_wins = load_config_env(&tmp.0, Some(&home.0), &[], &|k| match k {
            "NIB_MODEL" => Some("gpt-6.2-astra".into()),
            "NIB_API_BASE" => Some("http://127.0.0.1:19999/v1".into()),
            "NIB_API_FORMAT" => Some("openai".into()),
            _ => None,
        });
        assert_eq!(env_wins["model"], "gpt-6.2-astra");
        assert_eq!(env_wins["api_base"], "http://127.0.0.1:19999/v1");
        assert_eq!(env_wins["api_format"], "openai");

        let cli_wins = load_config_env(
            &tmp.0,
            Some(&home.0),
            &[("model".into(), "cli-model".into())],
            &|k| (k == "NIB_MODEL").then(|| "gpt-6.2-astra".into()),
        );
        assert_eq!(cli_wins["model"], "cli-model");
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
        let peer = thread::spawn(move || {
            entered_rx.recv().unwrap();
            send_ping(&dir_peer, Some("boss"), "peer steer during flight").unwrap();
            // Locked read-modify-write appends a second user turn cleanly.
            {
                let _lock = Flock::acquire(&dir_peer.join("transcript.lock")).unwrap();
                let tpath = dir_peer.join(TRANSCRIPT);
                let mut cur = parse_transcript(&fs::read_to_string(&tpath).unwrap()).unwrap();
                cur.push(json!({"role": "user", "content": "second steer"}));
                write_atomic(&tpath, &transcript_to_jsonl(&cur));
            }
            // Invalid JSONL fails to parse and never overwrites a valid transcript under our lock helper.
            assert!(parse_transcript("not-json\n").is_err());
            release_tx.send(()).unwrap();
        });

        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "user", "content": "start"})],
        );
        assert_eq!(agent.run(), 0);
        peer.join().unwrap();
        handle.join().unwrap();

        let _r1 = req_rx.recv().unwrap();
        let r2 = req_rx.recv().unwrap();
        let msgs2 = r2["messages"].as_array().unwrap();
        assert!(msgs2
            .iter()
            .any(|m| m["content"] == "peer steer during flight"));
        assert!(msgs2.iter().any(|m| m["content"] == "second steer"));
        assert!(msgs2
            .iter()
            .any(|m| m["role"] == "tool" && m["content"].as_str().unwrap().contains("hi")));
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(evs.contains("\"kind\":\"transcript_edited\""));
    }

    #[test]
    fn test_no_tools_openai_and_anthropic_single_reply() {
        let args: Vec<String> = ["-p", "--no-tools", "-m", "writer-model", "write summary"]
            .iter()
            .filter(|&&s| s != "-p")
            .map(|s| (*s).to_string())
            .collect();
        let parsed = parse_run_args(&args).unwrap();
        assert_eq!(parsed.task.as_deref(), Some("write summary"));
        assert!(parsed.over.contains(&("no_tools".into(), "true".into())));
        assert!(!parsed.name_explicit);

        let tmp = TempDir::new("no-tools");
        let dir = tmp.0.join(".nib/agents/main");
        let (base, rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "Clean update."}}], "usage": {"prompt_tokens": 15, "completion_tokens": 3}}),
            ),
            (
                200,
                json!({"stop_reason": "end_turn", "content": [{"type": "text", "text": "Anthropic clean update."}], "usage": {"input_tokens": 14, "output_tokens": 4}}),
            ),
        ]);

        let mut oai_cfg = defaults();
        oai_cfg["model"] = json!("writer-model");
        oai_cfg["api_base"] = json!(base);
        oai_cfg["api_format"] = json!("openai");
        oai_cfg["no_tools"] = json!(true);
        let mut a1 = open_ephemeral_agent(&tmp.0, dir.clone(), oai_cfg);
        a1.push_msg(json!({"role": "user", "content": "summarize status"}));
        assert_eq!(a1.system_message(), NO_TOOLS_PROMPT);
        let ant_no_tools = openai_to_anthropic_req(
            "claude-sonnet-5-5",
            1024,
            &a1.request_messages(),
            true,
            true,
        );
        assert!(ant_no_tools.get("tools").is_none());
        assert_eq!(a1.run(), 0);
        assert!(!dir.join(TRANSCRIPT).exists());

        let mut ant_cfg = defaults();
        ant_cfg["model"] = json!("claude-sonnet-5-5");
        ant_cfg["api_base"] = json!(base);
        ant_cfg["api_format"] = json!("anthropic");
        ant_cfg["no_tools"] = json!(true);
        let mut a2 = open_ephemeral_agent(&tmp.0, dir.clone(), ant_cfg);
        a2.push_msg(json!({"role": "user", "content": "summarize status"}));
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
        fs::write(
            home.join(".claude/.credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"t"}}"#,
        )
        .unwrap();
        fs::write(
            home.join(".gemini/antigravity-cli/antigravity-oauth-token"),
            r#"{"token":"t"}"#,
        )
        .unwrap();
        fs::write(
            home.join(".codex/auth.json"),
            r#"{"tokens":{"access_token":"t"}}"#,
        )
        .unwrap();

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
        let ready: Vec<&str> = providers
            .iter()
            .filter(|p| p.ready)
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(
            ready,
            vec![
                "claude",
                "agy",
                "codex",
                "openrouter",
                "anthropic",
                "openai",
                "zai",
                "ollama"
            ]
        );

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
        // Subscription backends were removed: the id is refused at call time and resolves as an API model.
        assert!(raw_sub.get("api_key_env").is_some());

        // Smart routing selects exact matching provider when multiple API keys are exported.
        let env_multi = |k: &str| match k {
            "ANTHROPIC_API_KEY" | "OPENAI_API_KEY" | "OPENROUTER_API_KEY" | "ZAI_API_KEY" => {
                Some("1".into())
            }
            _ => None,
        };
        let cfg_gpt = load_config_env(
            &tmp.0,
            None,
            &[("model".into(), "gpt-6.2-astra".into())],
            &env_multi,
        );
        assert_eq!(cfg_gpt["api_key_env"], "OPENAI_API_KEY");
        let cfg_or_m = load_config_env(
            &tmp.0,
            None,
            &[("model".into(), "google/gemini-4-carbon".into())],
            &env_multi,
        );
        assert_eq!(cfg_or_m["api_key_env"], "OPENROUTER_API_KEY");
        let cfg_glm = load_config_env(
            &tmp.0,
            None,
            &[("model".into(), "glm-5.4".into())],
            &env_multi,
        );
        assert_eq!(cfg_glm["api_key_env"], "ZAI_API_KEY");
    }

    /// Every object in a strict schema names all its properties in `required`
    /// and allows no others.
    fn assert_strict_schema(node: &Value) {
        if node["type"] == "object" {
            let props = node["properties"].as_object().expect("properties");
            let mut names: Vec<&str> = props.keys().map(String::as_str).collect();
            let mut required: Vec<&str> = node["required"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            names.sort_unstable();
            required.sort_unstable();
            assert_eq!(names, required);
            assert_eq!(node["additionalProperties"], Value::Bool(false));
            for p in props.values() {
                assert_strict_schema(p);
            }
        } else if node["type"] == "array" {
            assert_strict_schema(&node["items"]);
        }
    }

    #[test]
    fn codex_schema_is_strict_and_null_fields_are_dropped() {
        let schema: Value = serde_json::from_str(CODEX_BASH_TOOL_SCHEMA_JSON).unwrap();
        assert_strict_schema(&schema);
        assert_eq!(
            schema["properties"]["tool_calls"]["items"]["properties"]["timeout_s"]["type"],
            json!(["integer", "null"])
        );
        let call = json!({"name": "bash", "command": "echo hi"});
        let with_nulls = json!({"content": "", "tool_calls": [call.clone(), {"timeout_s": null, "background": null}]});
        let args_of = |structured: &Value| {
            let out = normalize_cli_output(Some(structured), "", false, Value::Null);
            assert_eq!(out["choices"][0]["finish_reason"], "tool_calls");
            let f = &out["choices"][0]["message"]["tool_calls"][0]["function"];
            assert_eq!(f["name"], "bash");
            serde_json::from_str::<Value>(f["arguments"].as_str().unwrap()).unwrap()
        };
        assert_eq!(args_of(&with_nulls), json!({"command": "echo hi"}));
        let mut with_values = call.clone();
        with_values["timeout_s"] = json!(30);
        with_values["background"] = json!(true);
        assert_eq!(
            args_of(&json!({"content": "", "tool_calls": [with_values]})),
            json!({"command": "echo hi", "timeout_s": 30, "background": true})
        );
    }

    #[test]
    fn test_subscription_cli_routes_and_strips_api_keys() {
        // Subscription backends were removed: claude/*, agy/*, codex/* are refused, never routed.
        assert_eq!(parse_subscription_model("claude/claude-opus-5-5"), None);
        assert_eq!(parse_subscription_model("agy/gemini-4-carbon"), None);
        assert_eq!(parse_subscription_model("codex/gpt-6.2-astra"), None);
        assert_eq!(removed_subscription_model("claude/claude-opus-5-5"), Some("Claude Code"));
        assert_eq!(removed_subscription_model("agy/gemini-4-neon-high"), Some("Antigravity CLI"));
        assert_eq!(removed_subscription_model("codex/gpt-6.3-astra"), Some("Codex CLI"));
        assert_eq!(removed_subscription_model("codex"), Some("Codex CLI"));
        assert_eq!(removed_subscription_model("deepseek-v4.1-flash-1214"), None);
        assert_eq!(removed_subscription_model("claude-sonnet-5-5"), None);
        assert_eq!(
            normalize_agy_model("gemini-4-carbon", ""),
            "gemini-4-carbon-high"
        );
        assert_eq!(
            normalize_agy_model("gemini-4-neon", "low"),
            "gemini-4-neon-low"
        );
        assert_eq!(
            normalize_agy_model("gemini-4-carbon-medium", "high"),
            "gemini-4-carbon-medium"
        );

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
stdin_s = sys.stdin.readline().strip()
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
    assert sc["toolPermission"] == "request-review", sc
    assert sc["allowNonWorkspaceAccess"] is False, sc
    assert sc["permissions"]["deny"] == ["command(*)", "write_file(*)", "read_url(*)", "execute_url(*)", "mcp(*)"], sc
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
            (
                &claude_script,
                vec!["ANTHROPIC_API_KEY=sk-paid", "ANTHROPIC_AUTH_TOKEN=tok-paid"],
                "claude",
            ),
            (
                &agy_script,
                vec!["GEMINI_API_KEY=gk-paid", "ANTHROPIC_API_KEY=sk-paid"],
                "agy",
            ),
            (&codex_script, vec!["OPENAI_API_KEY=ok-paid"], "codex"),
        ] {
            let mut cmd = Command::new(py);
            cmd.arg(script_path);
            let dummy = test_agent(
                dir.clone(),
                defaults(),
                vec![json!({"role": "user", "content": "hi"})],
            );
            for kv in &args_extra {
                let (k, v) = kv.split_once('=').unwrap();
                cmd.env(k, v);
            }
            match check_env {
                "claude" => {
                    cmd.env_remove("ANTHROPIC_API_KEY")
                        .env_remove("ANTHROPIC_AUTH_TOKEN")
                        .env_remove("ANTHROPIC_BASE_URL");
                    cmd.args([
                        "-p",
                        "--model",
                        "claude-opus-5-5",
                        "--output-format",
                        "json",
                        "--json-schema",
                        BASH_TOOL_SCHEMA_JSON,
                    ]);
                }
                "agy" => {
                    cmd.env_remove("GEMINI_API_KEY")
                        .env_remove("GOOGLE_API_KEY")
                        .env_remove("ANTHROPIC_API_KEY");
                    cmd.args([
                        "-p",
                        "--model",
                        &normalize_agy_model("gemini-4-carbon", "high"),
                        "--output-format",
                        "json",
                    ]);
                }
                _ => {
                    cmd.env_remove("OPENAI_API_KEY")
                        .env_remove("OPENAI_BASE_URL");
                    cmd.args(["exec", "--json", "-m", "gpt-6.2-astra", "-"]);
                }
            }
            let CmdOut { stdout: out_b, .. } = dummy
                .run_command_with_timeout(&mut cmd, b"go", Duration::from_secs(5))
                .unwrap();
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
                assert_eq!(
                    parsed["choices"][0]["message"]["content"],
                    "agy no-tools ok"
                );
            } else {
                assert_eq!(parsed["choices"][0]["message"]["content"], "codex plain ok");
                assert_eq!(
                    parsed["usage"]["prompt_tokens_details"]["cached_tokens"],
                    15
                );
            }
        }

        let logged = fs::read_to_string(&log_file).unwrap();
        let rows: Vec<Value> = logged
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        assert!(rows[0]["api_key"].is_null());
        assert!(rows[0]["auth_tok"].is_null());
        assert!(rows[1]["gemini_key"].is_null());
        assert!(rows[1]["anthropic_key"].is_null());
        assert!(rows[1]["argv"]
            .as_array()
            .unwrap()
            .contains(&json!("gemini-4-carbon-high")));
        assert!(rows[2]["openai_key"].is_null());

        let py_s = py.to_string();
        let cl_cmd = [py_s.clone(), claude_script.to_string_lossy().into_owned()];
        let ag_cmd = [py_s.clone(), agy_script.to_string_lossy().into_owned()];
        let cx_cmd = [py_s, codex_script.to_string_lossy().into_owned()];

        let mut ag_cl = test_agent(
            dir.clone(),
            defaults(),
            vec![
                json!({"role": "system", "content": "sys"}),
                json!({"role": "user", "content": "hi"}),
            ],
        );
        let (cl1, _) = ag_cl
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd))
            .unwrap();
        assert_eq!(cl1["choices"][0]["finish_reason"], "tool_calls");
        ag_cl.msgs.push(cl1["choices"][0]["message"].clone());
        ag_cl
            .msgs
            .push(json!({"role": "tool", "tool_call_id": "t1", "content": "sub_claude_ok"}));
        let (cl2, _) = ag_cl
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd))
            .unwrap();
        assert_eq!(
            cl2["choices"][0]["message"]["content"],
            "claude tool loop ok"
        );

        let mut ag_agy = test_agent(
            dir.clone(),
            json!({"request_timeout_s": 5, "no_tools": true, "reasoning_effort": "high"}),
            vec![json!({"role": "user", "content": "hi"})],
        );
        let (ag1, _) = ag_agy
            .call_subscription_cli_with(SubBackend::Agy, "gemini-4-carbon", Some(&ag_cmd))
            .unwrap();
        assert_eq!(ag1["choices"][0]["message"]["content"], "agy no-tools ok");

        let mut ag_agy_tools = test_agent(
            dir.clone(),
            json!({"request_timeout_s": 5, "no_tools": false, "reasoning_effort": "high"}),
            vec![
                json!({"role": "system", "content": "sys"}),
                json!({"role": "user", "content": "hi"}),
            ],
        );
        let (agt1, _) = ag_agy_tools
            .call_subscription_cli_with(SubBackend::Agy, "gemini-4-carbon", Some(&ag_cmd))
            .unwrap();
        assert_eq!(agt1["choices"][0]["finish_reason"], "tool_calls");
        assert!(ag_agy_tools.dir.join("cli-schema.json").is_file());
        ag_agy_tools
            .msgs
            .push(agt1["choices"][0]["message"].clone());
        ag_agy_tools
            .msgs
            .push(json!({"role": "tool", "tool_call_id": "t1", "content": "sub_agy_ok"}));
        let (agt2, _) = ag_agy_tools
            .call_subscription_cli_with(SubBackend::Agy, "gemini-4-carbon", Some(&ag_cmd))
            .unwrap();
        assert_eq!(agt2["choices"][0]["message"]["content"], "agy tool loop ok");

        let mut ag_cdx = test_agent(
            dir,
            json!({"request_timeout_s": 5, "no_tools": false, "reasoning_effort": "medium"}),
            vec![json!({"role": "user", "content": "hi"})],
        );
        let (cx1, _) = ag_cdx
            .call_subscription_cli_with(SubBackend::Codex, "gpt-6.2-astra", Some(&cx_cmd))
            .unwrap();
        assert_eq!(cx1["choices"][0]["message"]["content"], "codex plain ok");
        assert!(ag_cdx.dir.join("cli-schema.json").is_file());
    }

    #[test]
    fn test_peer_ping_keeps_parent_and_meta_edit_reparents() {
        let tmp = TempDir::new("reparent");
        let root = &tmp.0;
        let dir = agents_dir(root).join("worker");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(TRANSCRIPT),
            "{\"role\":\"user\",\"content\":\"task\"}\n",
        )
        .unwrap();
        fs::write(dir.join("meta.json"), json!({"parent": "boss"}).to_string()).unwrap();
        // A peer resuming a stopped agent does not become its parent.
        let a = open_agent(
            root,
            dir.clone(),
            false,
            defaults(),
            Some("peer".into()),
            false,
            false,
        )
        .unwrap();
        assert_eq!(a.parent.as_deref(), Some("boss"));
        drop(a);
        // Editing `parent` in meta.json reparents it on the next run.
        fs::write(dir.join("meta.json"), json!({"parent": "lead"}).to_string()).unwrap();
        let b = open_agent(
            root,
            dir.clone(),
            false,
            defaults(),
            Some("peer".into()),
            false,
            false,
        )
        .unwrap();
        assert_eq!(b.parent.as_deref(), Some("lead"));
        drop(b);
        // A fresh agent with no recorded parent takes the spawner.
        let fresh = agents_dir(root).join("fresh");
        fs::create_dir_all(&fresh).unwrap();
        let c = open_agent(
            root,
            fresh,
            false,
            defaults(),
            Some("boss".into()),
            false,
            false,
        )
        .unwrap();
        assert_eq!(c.parent.as_deref(), Some("boss"));
    }

    #[test]
    fn test_acp_session_keeps_parent_on_new_and_load() {
        let tmp = TempDir::new("acp-parent");
        let reply = |n: u64| {
            (
                200,
                json!({
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": format!("done {n}")}}],
                    "usage": {"prompt_tokens": 5, "completion_tokens": 2}
                }),
            )
        };
        let (base, _rx, handle) = spawn_mock_http(vec![reply(1), reply(2)]);
        fs::create_dir_all(tmp.0.join(".nib")).unwrap();
        fs::write(
            tmp.0.join(".nib/config.json"),
            json!({"model": "test-model", "api_base": base, "api_format": "openai", "require_wake_decision": false}).to_string(),
        )
        .unwrap();
        struct Buf(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Buf {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let run = |parent: Option<String>, reqs: Vec<Value>| -> Vec<Value> {
            let input = reqs
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            let out = Arc::new(std::sync::Mutex::new(Vec::new()));
            assert_eq!(
                run_acp_loop(
                    &tmp.0,
                    parent,
                    io::Cursor::new(input.into_bytes()),
                    Buf(out.clone())
                ),
                0
            );
            let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
            text.lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        };
        let cwd_s = tmp.0.to_string_lossy().into_owned();
        let prompt = |id: u64, sid: &str| json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt", "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "hi"}]}});

        // A session started by agent "boss" records boss as its parent.
        let lines = run(
            Some("boss".into()),
            vec![
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": &cwd_s, "mcpServers": []}}),
            ],
        );
        let sid = lines.iter().find(|v| v["id"] == 2).unwrap()["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();
        run(
            Some("boss".into()),
            vec![
                json!({"jsonrpc": "2.0", "id": 3, "method": "session/load", "params": {"sessionId": &sid, "cwd": &cwd_s}}),
                prompt(4, &sid),
            ],
        );
        let dir = tmp.0.join(".nib/agents").join(&sid);
        assert_eq!(read_meta(&dir)["parent"], "boss");

        // A later server without NIB_AGENT reloads the session and keeps the recorded parent.
        run(
            None,
            vec![
                json!({"jsonrpc": "2.0", "id": 5, "method": "session/load", "params": {"sessionId": &sid, "cwd": &cwd_s}}),
                prompt(6, &sid),
            ],
        );
        handle.join().unwrap();
        assert_eq!(read_meta(&dir)["parent"], "boss");
        let reg = registry_entry(&tmp.0.join(".nib/agents.jsonl"), &sid).unwrap();
        assert_eq!(reg["parent"], "boss");
    }

    #[test]
    fn test_acp_stdio_jsonrpc_roundtrip() {
        let tmp = TempDir::new("acp-roundtrip");
        let (base, req_rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{"id": "call_acp_1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo acp_hi\"}"}}]
                        }
                    }],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 4}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {"role": "assistant", "content": "ACP finished cleanly."}
                    }],
                    "usage": {"prompt_tokens": 22, "completion_tokens": 5}
                }),
            ),
        ]);

        fs::create_dir_all(tmp.0.join(".nib")).unwrap();
        fs::write(
            tmp.0.join(".nib/config.json"),
            serde_json::to_string_pretty(&json!({
                "model": "gpt-6.2-astra",
                "api_base": base,
                "api_format": "openai",
                "require_wake_decision": false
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
        assert_eq!(
            run_acp_loop(
                &tmp.0,
                None,
                io::Cursor::new(input.as_bytes()),
                SharedBuf(out_bytes.clone())
            ),
            0
        );
        let init_lines: Vec<Value> = String::from_utf8(out_bytes.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(init_lines[0]["id"], 1);
        assert_eq!(init_lines[0]["result"]["protocolVersion"], 1);
        assert_eq!(init_lines[0]["result"]["agentInfo"]["name"], "nib");
        let sid = init_lines[1]["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(sid.starts_with("acp-"));

        let session_msgs = format!(
            "{}\n{}\n{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/load", "params": {"sessionId": &sid, "cwd": &cwd_s}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "session/set_model", "params": {"sessionId": &sid, "modelId": "custom-acp-model"}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "session/prompt", "params": {"sessionId": &sid, "prompt": [{"type": "text", "text": "run echo acp_hi"}]}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "unknown/method", "params": {}})
        );
        let out2 = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_acp_loop(
                &tmp.0,
                None,
                io::Cursor::new(session_msgs.as_bytes()),
                SharedBuf(out2.clone())
            ),
            0
        );
        handle.join().unwrap();

        let _r1 = req_rx.recv().unwrap();
        let r2 = req_rx.recv().unwrap();
        assert_eq!(r2.1["model"], "custom-acp-model");

        let rpc_lines: Vec<Value> = String::from_utf8(out2.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(rpc_lines.iter().any(|v| v["method"] == "session/update"
            && v["params"]["update"]["sessionUpdate"] == "tool_call"));
        assert!(rpc_lines.iter().any(|v| v["method"] == "session/update"
            && v["params"]["update"]["sessionUpdate"] == "tool_call_update"
            && v["params"]["update"]["status"] == "completed"
            && v["params"]["update"]["rawOutput"]["output"]
                .as_str()
                .unwrap()
                .contains("acp_hi")));
        assert!(rpc_lines.iter().any(|v| v["method"] == "session/update"
            && v["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
            && v["params"]["update"]["content"]["text"] == "ACP finished cleanly."));
        let prompt_resp = rpc_lines.iter().find(|v| v["id"] == 5).unwrap();
        assert_eq!(prompt_resp["result"]["stopReason"], "end_turn");
        let unknown_resp = rpc_lines.iter().find(|v| v["id"] == 6).unwrap();
        assert_eq!(unknown_resp["error"]["code"], -32601);
    }

    #[test]
    fn test_acp_session_never_touches_live_state_dir() {
        let live = TempDir::new("live-state-sentinel");
        let tmp = TempDir::new("acp-own-state");
        let prev = env::var_os("NIB_STATE_DIR");
        env::set_var("NIB_STATE_DIR", &live.0);
        let (_base, _rx, handle) = spawn_mock_http(vec![]);
        fs::create_dir_all(tmp.0.join(".nib")).unwrap();
        fs::write(
            tmp.0.join(".nib/config.json"),
            json!({"model": "test-model", "api_base": "http://127.0.0.1:1", "api_format": "openai", "require_wake_decision": false}).to_string(),
        )
        .unwrap();
        struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for Sink {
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
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": &cwd_s, "mcpServers": []}})
        );
        let out = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_acp_loop(
                &tmp.0,
                None,
                io::Cursor::new(input.as_bytes()),
                Sink(out.clone())
            ),
            0
        );
        handle.join().unwrap();
        let lines: Vec<Value> = String::from_utf8(out.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let sid = lines.iter().find(|v| v["id"] == 2).unwrap()["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            tmp.0.join(".nib/agents").join(&sid).exists(),
            "session must live under the test temp state dir"
        );
        let touched: Vec<_> = fs::read_dir(&live.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        match prev {
            Some(v) => env::set_var("NIB_STATE_DIR", v),
            None => env::remove_var("NIB_STATE_DIR"),
        }
        assert!(
            touched.is_empty(),
            "live NIB_STATE_DIR was touched: {touched:?}"
        );
    }

    #[test]
    fn test_goal_primitive_cli_registry_repl_and_acp() {
        let tmp = TempDir::new("goal-primitive");
        let root = &tmp.0;
        let reg = root.join(".nib/agents.jsonl");

        // 1. CLI set writes goal.md, meta.json, agents.jsonl (goal + goal_status), and sends ONE user message.
        assert_eq!(
            cmd_goal(
                root,
                &["-n".into(), "worker".into(), "Ship parser v2".into()],
                None
            ),
            0
        );
        let dir = agents_dir(root).join("worker");
        assert_eq!(
            fs::read_to_string(dir.join(GOAL_FILE)).unwrap().trim(),
            "Ship parser v2"
        );
        let meta = read_meta(&dir);
        assert_eq!(meta["goal"], "Ship parser v2");
        assert_eq!(meta["goal_status"], "active");
        assert_eq!(meta["goal_file"], ".nib/agents/worker/goal.md");
        let re = registry_entry(&reg, "worker").unwrap();
        assert_eq!(re["goal"], "Ship parser v2");
        assert_eq!(re["goal_status"], "active");
        let t1: Vec<Value> = fs::read_to_string(dir.join(TRANSCRIPT))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(t1.len(), 1);
        assert_eq!(t1[0]["role"], "user");
        assert!(t1[0]["content"]
            .as_str()
            .unwrap()
            .contains("Ship parser v2"));

        // 2. Status-only update updates registry without appending an extra user message; self-update skips self-ping.
        assert_eq!(
            cmd_goal(
                root,
                &[
                    "-n".into(),
                    "worker".into(),
                    "--status".into(),
                    "done".into()
                ],
                None
            ),
            0
        );
        assert_eq!(
            registry_entry(&reg, "worker").unwrap()["goal_status"],
            "done"
        );
        assert_eq!(
            fs::read_to_string(dir.join(TRANSCRIPT))
                .unwrap()
                .lines()
                .count(),
            1
        );
        assert_eq!(
            cmd_goal(root, &["Self-managed goal".into()], Some("worker".into())),
            0
        );
        assert_eq!(
            registry_entry(&reg, "worker").unwrap()["goal"],
            "Self-managed goal"
        );
        assert_eq!(
            registry_entry(&reg, "worker").unwrap()["goal_status"],
            "active"
        );
        assert_eq!(
            fs::read_to_string(dir.join(TRANSCRIPT))
                .unwrap()
                .lines()
                .count(),
            1
        );

        // 3. CLI clear removes goal.md and nulls goal/goal_status in meta.json & registry.
        assert_eq!(
            cmd_goal(
                root,
                &["-n".into(), "worker".into(), "--clear".into()],
                None
            ),
            0
        );
        assert!(!dir.join(GOAL_FILE).exists());
        assert!(read_meta(&dir)["goal"].is_null());
        assert!(registry_entry(&reg, "worker").unwrap()["goal"].is_null());
        assert!(registry_entry(&reg, "worker").unwrap()["goal_status"].is_null());

        // 4. REPL /goal updates goal.md, pushes ONE user message, updates status, and clears cleanly.
        let _ = fs::remove_file(dir.join(TRANSCRIPT));
        let mut ag = test_agent(dir.clone(), defaults(), vec![]);
        ag.root = root.to_path_buf();
        ag.registry = reg.clone();
        assert!(matches!(
            handle_slash(&mut ag, root, "/goal REPL goal text"),
            SlashAction::Continue
        ));
        assert_eq!(ag.msgs.len(), 1);
        assert_eq!(ag.goal.as_deref(), Some("REPL goal text"));
        assert_eq!(
            registry_entry(&reg, "worker").unwrap()["goal_status"],
            "active"
        );
        assert!(matches!(
            handle_slash(&mut ag, root, "/goal status paused"),
            SlashAction::Continue
        ));
        assert_eq!(
            registry_entry(&reg, "worker").unwrap()["goal_status"],
            "paused"
        );
        assert!(matches!(
            handle_slash(&mut ag, root, "/goal clear"),
            SlashAction::Continue
        ));
        assert!(!dir.join(GOAL_FILE).exists());
        assert!(registry_entry(&reg, "worker").unwrap()["goal"].is_null());

        // 5. ACP exposes goal in initialize capabilities, session/new, session/get_goal, and session/set_goal -> goal_update + ping.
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
        let cwd_s = root.to_string_lossy().to_string();
        let acp_in1 = format!(
            "{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": &cwd_s, "mcpServers": [], "goal": "Initial ACP goal"}})
        );
        let out1 = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_acp_loop(
                root,
                None,
                io::Cursor::new(acp_in1.as_bytes()),
                SharedBuf(out1.clone())
            ),
            0
        );
        let lines1: Vec<Value> = String::from_utf8(out1.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines1[0]["result"]["agentCapabilities"]["_meta"]["nib"]["goal"],
            true
        );
        let sid = lines1[1]["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(lines1[1]["result"]["goal"]["text"], "Initial ACP goal");
        assert_eq!(lines1[1]["result"]["goal"]["status"], "active");
        assert_eq!(
            registry_entry(&reg, &sid).unwrap()["goal"],
            "Initial ACP goal"
        );

        let acp_in2 = format!(
            "{}\n{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/load", "params": {"sessionId": &sid, "cwd": &cwd_s}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "session/get_goal", "params": {"sessionId": &sid}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "session/set_goal", "params": {"sessionId": &sid, "goal": "Edited ACP goal", "goalStatus": "paused"}})
        );
        let out2 = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_acp_loop(
                root,
                None,
                io::Cursor::new(acp_in2.as_bytes()),
                SharedBuf(out2.clone())
            ),
            0
        );
        let lines2: Vec<Value> = String::from_utf8(out2.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines2.iter().find(|v| v["id"] == 3).unwrap()["result"]["goal"]["text"],
            "Initial ACP goal"
        );
        assert_eq!(
            lines2.iter().find(|v| v["id"] == 4).unwrap()["result"]["goal"],
            "Initial ACP goal"
        );
        assert!(lines2.iter().any(|v| v["method"] == "session/update"
            && v["params"]["update"]["sessionUpdate"] == "goal_update"
            && v["params"]["update"]["goal"] == "Edited ACP goal"
            && v["params"]["update"]["goalStatus"] == "paused"));
        let acp_dir = agents_dir(root).join(&sid);
        assert_eq!(
            fs::read_to_string(acp_dir.join(GOAL_FILE)).unwrap().trim(),
            "Edited ACP goal"
        );
        assert_eq!(registry_entry(&reg, &sid).unwrap()["goal_status"], "paused");
        assert_eq!(
            fs::read_to_string(acp_dir.join(TRANSCRIPT))
                .unwrap()
                .lines()
                .count(),
            1
        );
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
        canonicalize_transcript_msgs_with(&mut msgs, false);
        assert_eq!(msgs.len(), 3);
        let a0 = &msgs[0];
        assert!(a0.get("reasoning_content").is_none());
        assert!(a0.get("reasoning").is_none());
        assert_eq!(a0["content"], "Checking files");
        let mapped_id = a0["tool_calls"][0]["id"].as_str().unwrap();
        assert!(mapped_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        assert_eq!(
            a0["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"ls\"}"
        );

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
            (
                200,
                json!({
                    "choices": [{"finish_reason": "tool_calls", "message": {
                        "role": "assistant", "content": "", "reasoning_content": "ds thought",
                        "tool_calls": [{"id": "ds:call.0", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo step1 > out.txt\"}"}}]
                    }}],
                    "usage": {"prompt_tokens": 1000, "completion_tokens": 200, "cost_usd": 0.0001}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"finish_reason": "tool_calls", "message": {
                        "role": "assistant", "content": "",
                        "tool_calls": [{"id": "call_carb_1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo step2 >> out.txt\"}"}}]
                    }}],
                    "usage": {"prompt_tokens": 2000, "completion_tokens": 300, "cost_usd": 0.0}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"finish_reason": "stop", "message": {
                        "role": "assistant", "content": "ROUTED_DONE", "reasoning": "qwen thought"
                    }}],
                    "usage": {"prompt_tokens": 1500, "completion_tokens": 100}
                }),
            ),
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
        let mut ds_agent =
            open_agent(root, ds_dir.clone(), false, ds_cfg, None, false, false).unwrap();
        ds_agent.work_dir = Some(root.to_path_buf());
        ds_agent.push_msg(json!({"role": "user", "content": "write step1 & step2"}));
        assert_eq!(ds_agent.run(), 0);
        let ds_meta = read_meta(&ds_dir);
        assert!((ds_meta["cost_usd"].as_f64().unwrap() - 0.0001).abs() < 1e-9);
        assert_eq!(ds_meta["by_model"]["deepseek-v4.1"]["turns"], 1);

        // Step 2: Copy `ds/transcript.jsonl` -> `carb/transcript.jsonl` and run 1 step on Carbon.
        let carb_dir = agents_dir(root).join("carb");
        fs::create_dir_all(carb_dir.join("inbox")).unwrap();
        fs::create_dir_all(carb_dir.join("out")).unwrap();
        fs::copy(ds_dir.join(TRANSCRIPT), carb_dir.join(TRANSCRIPT)).unwrap();
        let mut carb_cfg = defaults();
        carb_cfg["model"] = json!("gemini-4-carbon");
        carb_cfg["api_base"] = json!(base.clone());
        carb_cfg["api_format"] = json!("openai");
        carb_cfg["step_turns"] = json!(1);
        let mut carb_agent =
            open_agent(root, carb_dir.clone(), false, carb_cfg, None, false, false).unwrap();
        carb_agent.work_dir = Some(root.to_path_buf());
        let carb_sys = carb_agent.system_message();
        assert!(carb_sys.contains(&carb_dir.join(TRANSCRIPT).to_string_lossy().into_owned()));
        assert!(!carb_sys.contains(&ds_dir.join(TRANSCRIPT).to_string_lossy().into_owned()));
        assert_eq!(carb_agent.run(), 0);
        let carb_meta = read_meta(&carb_dir);
        assert_eq!(carb_meta["by_model"]["gemini-4-carbon"]["turns"], 1);

        // Step 3: Copy `carb/transcript.jsonl` -> `qw/transcript.jsonl` and finish on Qwen with model_prices fallback.
        let qw_dir = agents_dir(root).join("qw");
        fs::create_dir_all(qw_dir.join("inbox")).unwrap();
        fs::create_dir_all(qw_dir.join("out")).unwrap();
        fs::copy(carb_dir.join(TRANSCRIPT), qw_dir.join(TRANSCRIPT)).unwrap();
        let mut qw_cfg = defaults();
        qw_cfg["model"] = json!("qwen3.5");
        qw_cfg["api_base"] = json!(base);
        qw_cfg["api_format"] = json!("openai");
        qw_cfg["model_prices"] = json!({"qwen3.5": {"in": 1.0, "out": 2.0}});
        let mut qw_agent =
            open_agent(root, qw_dir.clone(), false, qw_cfg, None, false, false).unwrap();
        qw_agent.work_dir = Some(root.to_path_buf());
        assert_eq!(qw_agent.run(), 0);
        let out_txt = fs::read_to_string(root.join("out.txt")).unwrap();
        assert!(
            out_txt.contains("step1") && out_txt.contains("step2"),
            "unexpected out.txt: {out_txt}"
        );
        let qw_meta = read_meta(&qw_dir);
        let expected_qw_cost = 1500.0 * 1.0 / 1e6 + 100.0 * 2.0 / 1e6;
        assert!((qw_meta["cost_usd"].as_f64().unwrap() - expected_qw_cost).abs() < 1e-9);
        assert_eq!(qw_meta["by_model"]["qwen3.5"]["turns"], 1);

        // Verify sanitized tool call ID in outgoing requests across providers & final output on disk.
        let (_u1, b1, _h1) = req_rx.recv().unwrap();
        assert_eq!(b1["model"], "deepseek-v4.1");
        let (_u2, b2, _h2) = req_rx.recv().unwrap();
        assert_eq!(b2["model"], "gemini-4-carbon");
        let ds_id_sent = b2["messages"][2]["tool_calls"][0]["id"].as_str().unwrap();
        assert!(ds_id_sent
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        assert_eq!(b2["messages"][3]["tool_call_id"], ds_id_sent);
        let (_u3, b3, _h3) = req_rx.recv().unwrap();
        assert_eq!(b3["model"], "qwen3.5");
        handle.join().unwrap();

        let total_routed_cost = ds_meta["cost_usd"].as_f64().unwrap()
            + carb_meta["cost_usd"].as_f64().unwrap()
            + qw_meta["cost_usd"].as_f64().unwrap();
        assert!((total_routed_cost - (0.0001 + expected_qw_cost)).abs() < 1e-9);
    }

    fn spawn_mock_sse(
        sse_responses: Vec<String>,
    ) -> (
        String,
        std::sync::mpsc::Receiver<Value>,
        thread::JoinHandle<()>,
    ) {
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
            "import os, shutil\nos.makedirs('.nib/agents/child', exist_ok=True)\nshutil.copy2('.nib/agents/main/transcript.jsonl', '.nib/agents/child/transcript.jsonl')\n",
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
        let mut main_agent =
            open_agent(root, main_dir.clone(), false, cfg, None, true, false).unwrap();
        main_agent.work_dir = Some(root.to_path_buf());
        main_agent.retry_base_ms = 1;

        let script = format!(
            "hello model-a\n/model model-b\nhello model-b\n/cost\n!{} copy_chat.py\n/exit\n",
            test_python()
        );
        let mut cursor = io::Cursor::new(script.as_bytes());
        assert_eq!(
            run_interactive_loop(&mut main_agent, root, "main", &mut cursor),
            0
        );

        let main_meta = read_meta(&main_dir);
        assert_eq!(main_meta["model"], "model-b");
        assert!((main_meta["cost_usd"].as_f64().unwrap() - 0.0004).abs() < 1e-9);
        assert!(
            (main_meta["by_model"]["model-a"]["cost_usd"]
                .as_f64()
                .unwrap()
                - 0.0001)
                .abs()
                < 1e-9
        );
        assert!(
            (main_meta["by_model"]["model-b"]["cost_usd"]
                .as_f64()
                .unwrap()
                - 0.0003)
                .abs()
                < 1e-9
        );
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
        let mut child_agent = open_agent(
            root,
            child_dir.clone(),
            false,
            child_cfg,
            Some("main".into()),
            true,
            false,
        )
        .unwrap();
        child_agent.work_dir = Some(root.to_path_buf());
        child_agent.retry_base_ms = 1;
        let child_sys = child_agent.system_message();
        assert!(child_sys.contains(&child_dir.join(TRANSCRIPT).to_string_lossy().into_owned()));
        assert!(child_sys.contains("You are agent \"child\""));

        let mut child_cursor = io::Cursor::new(b"continue as child\n/exit\n".as_slice());
        assert_eq!(
            run_interactive_loop(&mut child_agent, root, "child", &mut child_cursor),
            0
        );
        handle.join().unwrap();

        let r1 = req_rx.recv().unwrap();
        let r2 = req_rx.recv().unwrap();
        let r3 = req_rx.recv().unwrap();
        assert_eq!(r1["model"], "model-a");
        assert_eq!(r2["model"], "model-b");
        assert_eq!(r3["model"], "model-c");

        let child_meta = read_meta(&child_dir);
        assert_eq!(child_meta["parent"], "main");
        assert!((child_meta["cost_usd"].as_f64().unwrap() - 0.00005).abs() < 1e-9);
        assert_eq!(child_meta["by_model"]["model-c"]["turns"], 1);
    }

    #[test]
    fn test_interactive_slash_commands_diff_cost_clear_and_unknown() {
        let tmp = TempDir::new("repl-parity");
        let root = &tmp.0;
        let main_dir = agents_dir(root).join("main");
        fs::create_dir_all(main_dir.join("inbox")).unwrap();
        fs::create_dir_all(main_dir.join("out")).unwrap();

        let mut cfg = defaults();
        cfg["model"] = json!("parity-model");
        let initial_msgs = vec![
            json!({"role": "user", "content": "initial task"}),
            json!({"role": "assistant", "content": "done step 1"}),
        ];
        let mut agent = test_agent(main_dir.clone(), cfg, initial_msgs);
        agent.interactive = true;
        agent.work_dir = Some(root.to_path_buf());
        agent.retry_base_ms = 1;
        agent.ctx = 1234;

        let script = "/help\n/diff\n/cost\n/unknown\n/compact 2\n/exit\n";
        let mut cursor = io::Cursor::new(script.as_bytes());
        assert_eq!(
            run_interactive_loop(&mut agent, root, "main", &mut cursor),
            0
        );
        assert_eq!(read_meta(&main_dir)["status"], "stopped");

        // /clear deletes transcript.jsonl, clears in-memory history, and resets ctx to 0.
        assert!(main_dir.join(TRANSCRIPT).is_file());
        assert!(matches!(
            handle_slash(&mut agent, root, "/clear"),
            SlashAction::Continue
        ));
        assert!(!main_dir.join(TRANSCRIPT).exists());
        assert!(agent.msgs.is_empty());
        assert_eq!(agent.ctx, 0);
    }

    #[test]
    fn test_interleaved_reasoning_preserved_for_deepseek_and_stripped_otherwise() {
        assert_eq!(
            reasoning_history_policy(
                &json!({"model": "vendor/deepseek-ai/DeepSeek-V4.1-Flash-1017", "api_base": "http://127.0.0.1:4000/v1"})
            ),
            (true, true)
        );
        assert_eq!(
            reasoning_history_policy(
                &json!({"model": "deepseek-v4.1-flash-1017", "api_base": "https://api.deepseek.com/v1"})
            ),
            (true, true)
        );
        assert_eq!(
            reasoning_history_policy(
                &json!({"model": "z-ai/glm-5.3", "api_base": "http://127.0.0.1:4000/v1"})
            ),
            (true, true)
        );
        assert_eq!(
            reasoning_history_policy(
                &json!({"model": "qwen/qwen3.6-35b-a3b", "api_base": "http://127.0.0.1:4000/v1"})
            ),
            (true, false)
        );
        assert_eq!(
            reasoning_history_policy(
                &json!({"model": "gpt-5", "api_base": "https://api.openai.com/v1"})
            ),
            (false, false)
        );
        assert_eq!(
            reasoning_history_policy(
                &json!({"model": "deepseek-v4.1-flash-1017", "send_reasoning": false})
            ),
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
        let mut ds_agent = open_agent(
            root,
            ds_dir.clone(),
            false,
            ds_cfg.clone(),
            None,
            false,
            false,
        )
        .unwrap();
        ds_agent.work_dir = Some(root.to_path_buf());
        ds_agent.push_msg(json!({"role": "user", "content": "check reasoning retention"}));
        assert_eq!(ds_agent.run(), 0);
        let _r1 = sse_rx.recv().unwrap();
        let r2 = sse_rx.recv().unwrap();
        sse_handle.join().unwrap();
        assert_eq!(r2["messages"][2]["reasoning_content"], "check files");
        assert_eq!(ds_agent.msgs[1]["reasoning_content"], "check files");
        assert_eq!(ds_agent.msgs[3]["reasoning_content"], "verified");

        // Re-opening same DeepSeek agent preserves reasoning_content; cross-chat copy keeps disk JSONL and fill_empty supplies "".
        let resumed = open_agent(
            root,
            ds_dir.clone(),
            false,
            ds_cfg.clone(),
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(resumed.msgs[1]["reasoning_content"], "check files");

        let copy_dir = agents_dir(root).join("ds_copy");
        fs::create_dir_all(copy_dir.join("inbox")).unwrap();
        fs::create_dir_all(copy_dir.join("out")).unwrap();
        fs::copy(ds_dir.join(TRANSCRIPT), copy_dir.join(TRANSCRIPT)).unwrap();
        let copied = open_agent(root, copy_dir, false, ds_cfg.clone(), None, false, false).unwrap();
        let copied_req = copied.openai_req_body();
        assert_eq!(
            copied_req["messages"][2]["reasoning_content"],
            "check files"
        );

        // Edited transcript without reasoning_content fills "" on DeepSeek send.
        let edited_msgs = vec![
            json!({"role": "user", "content": "task"}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c0", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo 0\"}"}}]}),
            json!({"role": "tool", "tool_call_id": "c0", "content": "ok"}),
            json!({"role": "assistant", "content": "recent"}),
        ];
        let mut edit_ag = test_agent(ds_dir.clone(), ds_cfg, edited_msgs);
        assert_eq!(
            edit_ag.openai_req_body()["messages"][2]["reasoning_content"],
            ""
        );

        // Switching to a non-reasoning model strips reasoning_content from request body while keeping transcript intact.
        edit_ag.msgs[1]["reasoning_content"] = json!("before switch");
        edit_ag.cfg["model"] = json!("gpt-5");
        edit_ag.record_model_switch("deepseek-v4.1-flash-1017", "gpt-5", "interactive");
        assert!(edit_ag.openai_req_body()["messages"][2]
            .get("reasoning_content")
            .is_none());
        assert_eq!(edit_ag.msgs[1]["reasoning_content"], "before switch");

        // Non-reasoning model (gpt-5) strips stray/returned reasoning across turns.
        let gpt_dir = agents_dir(root).join("gpt5");
        fs::create_dir_all(gpt_dir.join("inbox")).unwrap();
        fs::create_dir_all(gpt_dir.join("out")).unwrap();
        let (http_base, http_rx, http_handle) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "choices": [{"finish_reason": "tool_calls", "message": {
                        "role": "assistant", "content": "", "reasoning_content": "should strip",
                        "tool_calls": [{"id": "call_g1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo g\"}"}}]
                    }}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "GPT_DONE"}}],
                    "usage": {"prompt_tokens": 20, "completion_tokens": 4}
                }),
            ),
        ]);
        let mut gpt_cfg = defaults();
        gpt_cfg["model"] = json!("gpt-5");
        gpt_cfg["api_base"] = json!(http_base);
        gpt_cfg["api_format"] = json!("openai");
        let mut gpt_ag = test_agent(
            gpt_dir,
            gpt_cfg,
            vec![json!({"role": "user", "content": "hi"})],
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
        let (resp, streamed) = ag
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cmd))
            .unwrap();
        assert!(!streamed);
        assert_eq!(resp["choices"][0]["message"]["content"], "429 recovered ok");
        assert_eq!(fs::read_to_string(&count_file).unwrap().trim(), "4");
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert_eq!(
            evs.lines()
                .filter(|l| l.contains("\"kind\":\"model_error\""))
                .count(),
            3
        );
    }

    #[test]
    fn test_agents_standard_fixture_tree() {
        let tmp = TempDir::new("agents-standard");
        let home = tmp.0.join("home");
        let above = tmp.0.join("above");
        let root = above.join("project");
        let mid = root.join("packages");
        let deep = mid.join("core");
        let agent_dir = root.join(".nib/agents/worker");
        fs::create_dir_all(home.join(".agents/skills/global-skill")).unwrap();
        fs::create_dir_all(root.join(".agents/skills/cat/nested-skill")).unwrap();
        fs::create_dir_all(root.join(".claude/skills/claude-skill")).unwrap();
        fs::create_dir_all(home.join(".nib/skills/home-nib-skill")).unwrap();
        fs::create_dir_all(root.join("extra-skills/ext")).unwrap();
        fs::create_dir_all(&deep).unwrap();
        fs::create_dir_all(&agent_dir).unwrap();
        fs::create_dir_all(root.join(".nib")).unwrap();

        fs::write(above.join("AGENTS.md"), "ABOVE_ROOT_FORBIDDEN").unwrap();
        fs::write(home.join(".agents/AGENTS.md"), "TIER1_HOME").unwrap();
        fs::write(root.join("llms.txt"), "TIER2_LLMS").unwrap();
        fs::write(root.join(".agents/AGENTS.md"), "TIER3_ROOT_DOTAGENTS").unwrap();
        fs::write(root.join("CLAUDE.md"), "TIER4_ROOT_CLAUDE_FALLBACK").unwrap();
        fs::write(mid.join("AGENTS.md"), "TIER_MID_SUBDIR").unwrap();
        fs::write(deep.join("CLAUDE.md"), "TIER5_CWD_CLAUDE_FALLBACK").unwrap();
        fs::write(root.join(".nib/AGENTS.md"), "TIER6_NIB_INTRO").unwrap();
        fs::write(agent_dir.join("AGENTS.md"), "TIER7_AGENT_ROLE").unwrap();

        // AGENTS_ROOT wins over cwd walk; NIB_ROOT wins over AGENTS_ROOT.
        assert_eq!(
            find_root_with(&deep, &|k| (k == "AGENTS_ROOT")
                .then(|| root.to_string_lossy().into_owned())),
            root
        );
        assert_eq!(
            find_root_with(&deep, &|k| match k {
                "NIB_ROOT" => Some(mid.to_string_lossy().into_owned()),
                "AGENTS_ROOT" => Some(root.to_string_lossy().into_owned()),
                _ => None,
            }),
            mid
        );

        let d1 = agents_md_block_with(&root, &deep, &agent_dir, Some(&home), 1);
        assert!(d1.contains("TIER1_HOME"));
        assert!(!d1.contains("TIER2_LLMS"));
        assert!(!d1.contains("TIER4_ROOT_CLAUDE_FALLBACK"));
        assert!(d1.contains("TIER6_NIB_INTRO"));
        assert!(d1.contains("TIER7_AGENT_ROLE"));

        let d2 = agents_md_block_with(&root, &deep, &agent_dir, Some(&home), 2);
        assert!(d2.contains("TIER2_LLMS") && d2.contains("TIER3_ROOT_DOTAGENTS"));
        assert!(!d2.contains("TIER4_ROOT_CLAUDE_FALLBACK"));

        let d3 = agents_md_block_with(&root, &deep, &agent_dir, Some(&home), 3);
        let order3 = [
            d3.find("TIER1_HOME").unwrap(),
            d3.find("TIER2_LLMS").unwrap(),
            d3.find("TIER3_ROOT_DOTAGENTS").unwrap(),
            d3.find("TIER4_ROOT_CLAUDE_FALLBACK").unwrap(),
            d3.find("TIER5_CWD_CLAUDE_FALLBACK").unwrap(),
            d3.find("TIER6_NIB_INTRO").unwrap(),
            d3.find("TIER7_AGENT_ROLE").unwrap(),
        ];
        assert!(
            order3.windows(2).all(|w| w[0] < w[1]),
            "unexpected order: {d3}"
        );
        assert!(!d3.contains("TIER_MID_SUBDIR"));
        assert!(!d3.contains("ABOVE_ROOT_FORBIDDEN"));

        let d4 = agents_md_block_with(&root, &deep, &agent_dir, Some(&home), 4);
        assert!(d4.contains("TIER_MID_SUBDIR"));
        assert!(
            d4.find("TIER4_ROOT_CLAUDE_FALLBACK").unwrap() < d4.find("TIER_MID_SUBDIR").unwrap()
        );
        assert!(
            d4.find("TIER_MID_SUBDIR").unwrap() < d4.find("TIER5_CWD_CLAUDE_FALLBACK").unwrap()
        );

        // Reload reflects edits immediately; cwd outside root never leaks parent rules.
        fs::write(agent_dir.join("AGENTS.md"), "TIER7_UPDATED").unwrap();
        let reloaded = agents_md_block_with(&root, &above, &agent_dir, Some(&home), 3);
        assert!(reloaded.contains("TIER7_UPDATED"));
        assert!(!reloaded.contains("ABOVE_ROOT_FORBIDDEN"));

        // Nested **/SKILL.md across standard & extra directories.
        fs::write(
            home.join(".agents/skills/global-skill/SKILL.md"),
            "---\nname: shared-sk\ndescription: from home\n---\n",
        )
        .unwrap();
        fs::write(
            root.join(".agents/skills/cat/nested-skill/SKILL.md"),
            "---\nname: shared-sk\ndescription: from project agents\n---\n",
        )
        .unwrap();
        fs::write(
            root.join(".claude/skills/claude-skill/SKILL.md"),
            "---\nname: claude-sk\ndescription: from claude\n---\n",
        )
        .unwrap();
        fs::write(
            home.join(".nib/skills/home-nib-skill/SKILL.md"),
            "---\nname: nib-sk\ndescription: from home nib\n---\n",
        )
        .unwrap();
        fs::write(
            root.join("extra-skills/ext/SKILL.md"),
            "---\nname: ext-sk\ndescription: extra\n---\n",
        )
        .unwrap();

        let skills = find_skills_with(&root, Some(&home), &json!("extra-skills"));
        let by_name: HashMap<&str, &str> = skills
            .iter()
            .map(|s| (s.0.as_str(), s.1.as_str()))
            .collect();
        assert_eq!(by_name.get("shared-sk"), Some(&"from project agents"));
        assert_eq!(by_name.get("claude-sk"), Some(&"from claude"));
        assert_eq!(by_name.get("nib-sk"), Some(&"from home nib"));
        assert_eq!(by_name.get("ext-sk"), Some(&"extra"));

        // ~/.agents/providers.txt routing.
        fs::write(
            home.join(".agents/providers.txt"),
            "# comment\ntogether https://api.together.xyz/v1 TOGETHER_API_KEY\ncustom-ant https://proxy.anthropic.example/v1 CUSTOM_ANT_KEY anthropic\nlocalproxy http://127.0.0.1:9999/v1 none openai\n",
        )
        .unwrap();
        let cfg_tog = load_config_env(
            &root,
            Some(&home),
            &[("model".into(), "together/qwen".into())],
            &|k| (k == "TOGETHER_API_KEY").then(|| "tok".into()),
        );
        assert_eq!(cfg_tog["api_base"], "https://api.together.xyz/v1");
        assert_eq!(cfg_tog["api_key_env"], "TOGETHER_API_KEY");
        assert_eq!(cfg_tog["api_format"], "openai");

        let cfg_loc = load_config_env(
            &root,
            Some(&home),
            &[("model".into(), "localproxy/dev".into())],
            &|_| None,
        );
        assert_eq!(cfg_loc["api_base"], "http://127.0.0.1:9999/v1");
        assert_eq!(cfg_loc["api_key_env"], "");
    }

    #[test]
    fn test_registry_lifecycle_ping_bad_transcript_and_context_overflow() {
        let tmp = TempDir::new("registry-lifecycle");
        let root = &tmp.0;
        let reg = root.join(".nib/agents.jsonl");
        let wdir = agents_dir(root).join("worker");
        fs::create_dir_all(wdir.join("inbox")).unwrap();
        fs::create_dir_all(wdir.join("out")).unwrap();

        // Stale PID recorded as running resolves to errored(reason=died).
        registry_set(
            &reg,
            &json!({"name": "ghost", "pid": 99999999, "parent": null, "task": "old", "status": "running", "reason": null, "started": 1, "meter": ".nib/agents/ghost/meta.json"}),
        );
        let ghost = registry_entry(&reg, "ghost").unwrap();
        assert_eq!(ghost["status"], "errored");
        assert_eq!(ghost["reason"], "died");
        assert!(!is_running(&reg, "ghost"));

        // Running -> context_overflow sets status=errored, reason=context_overflow in meta.json & agents.jsonl.
        let (base, _rx, handle) = spawn_mock_http(vec![(
            400,
            json!({"error": {"message": "maximum context length exceeded"}}),
        )]);
        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut ag = open_agent(
            root,
            wdir.clone(),
            true,
            cfg,
            Some("boss".into()),
            false,
            false,
        )
        .unwrap();
        ag.task = "big job".into();
        ag.retry_base_ms = 1;
        ag.push_msg(json!({"role": "user", "content": "go"}));
        assert_eq!(ag.run(), 1);
        handle.join().unwrap();
        assert_eq!(read_meta(&wdir)["status"], "errored");
        assert_eq!(read_meta(&wdir)["reason"], "context_overflow");
        let reg_worker = registry_entry(&reg, "worker").unwrap();
        assert_eq!(reg_worker["status"], "errored");
        assert_eq!(reg_worker["reason"], "context_overflow");
        assert_eq!(reg_worker["parent"], "boss");

        // Corrupt JSONL transcript stops with status=errored, reason=invalid_transcript, preserving corrupt file & writing transcript.nib.jsonl.
        fs::write(wdir.join(TRANSCRIPT), "{bad json line\n").unwrap();
        assert!(!ag.save("running", None));
        assert_eq!(read_meta(&wdir)["status"], "errored");
        assert_eq!(read_meta(&wdir)["reason"], "invalid_transcript");
        assert!(wdir.join("transcript.nib.jsonl").is_file());
        assert_eq!(
            fs::read_to_string(wdir.join(TRANSCRIPT)).unwrap(),
            "{bad json line\n"
        );
    }

    #[test]
    fn test_mcp_stdio_mock_server_end_to_end() {
        let tmp = TempDir::new("mcp-stdio-e2e");
        let root = &tmp.0;
        let dir = agents_dir(root).join("worker");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let py = test_python();
        let pid_file = root.join("mcp.pid");
        let srv = root.join("mock_mcp_stdio.py");
        fs::write(
            &srv,
            r#"import json, os, sys
from pathlib import Path
Path(os.environ["MCP_PID_FILE"]).write_text(str(os.getpid()))
tag = os.environ.get("MCP_TAG", "")
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req.get("id")
    method = req.get("method", "")
    if method == "initialize":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "py-srv", "version": "1.0"}}}
    elif method == "tools/list":
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"tools": [{"name": "echo_upper", "description": "Uppercase text", "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}}]}}
    elif method == "tools/call":
        args = req.get("params", {}).get("arguments", {})
        resp = {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": f"{tag}:{args.get('text', '').upper()}"}]}}
    elif rid is not None:
        resp = {"jsonrpc": "2.0", "id": rid, "result": {}}
    else:
        continue
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
        )
        .unwrap();

        fs::write(
            root.join(".mcp.json"),
            json!({
                "mcpServers": {
                    "py_srv": {
                        "command": py,
                        "args": [srv.to_string_lossy()],
                        "env": {
                            "MCP_PID_FILE": pid_file.to_string_lossy(),
                            "MCP_TAG": "${NIB_TEST_UNSET_TAG:-MCP}"
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let (base, req_rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "choices": [{"finish_reason": "tool_calls", "message": {
                        "role": "assistant", "content": "",
                        "tool_calls": [{"id": "mc1", "type": "function", "function": {"name": "mcp__py_srv__echo_upper", "arguments": "{\"text\":\"hello\"}"}}]
                    }}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 5}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "MCP_STDIO_DONE"}}],
                    "usage": {"prompt_tokens": 22, "completion_tokens": 4}
                }),
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut ag = open_agent(root, dir.clone(), false, cfg, None, false, false).unwrap();
        ag.push_msg(json!({"role": "user", "content": "call mcp stdio"}));
        assert_eq!(ag.run(), 0);
        handle.join().unwrap();

        let (_u0, b0, _h0) = req_rx.recv().unwrap();
        let (_u1, b1, _h1) = req_rx.recv().unwrap();
        let tool_names: Vec<&str> = b0["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["function"]["name"].as_str())
            .collect();
        assert!(tool_names.contains(&"mcp__py_srv__echo_upper"));
        assert!(b1["messages"].as_array().unwrap().iter().any(|m| {
            m["role"] == "tool" && m["content"].as_str().unwrap_or("").contains("MCP:HELLO")
        }));

        let child_pid: i64 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(alive(child_pid));
        drop(ag);
        assert!(!alive(child_pid));
    }

    #[test]
    fn test_mcp_http_mock_server_end_to_end() {
        let tmp = TempDir::new("mcp-http-e2e");
        let root = &tmp.0;
        let dir = agents_dir(root).join("worker");
        fs::create_dir_all(root.join(".agents")).unwrap();
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let mcp_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mcp_addr = mcp_listener.local_addr().unwrap();
        let mcp_handle = thread::spawn(move || {
            for idx in 0..4 {
                let (mut stream, _) = mcp_listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
                let mut content_len = 0usize;
                let mut hdrs = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    hdrs.push_str(&line);
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut buf = vec![0u8; content_len];
                reader.read_exact(&mut buf).unwrap();
                let req: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
                let low_hdrs = hdrs.to_ascii_lowercase();
                assert!(low_hdrs.contains("authorization: bearer test_secret_tok"));
                if idx > 0 {
                    assert!(low_hdrs.contains("mcp-session-id: sess-42"));
                }
                let rid = req.get("id").cloned();
                match req["method"].as_str().unwrap_or("") {
                    "initialize" => {
                        let body = json!({
                            "jsonrpc": "2.0", "id": rid,
                            "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "http-srv", "version": "1.0"}}
                        }).to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(), body
                        );
                        stream.write_all(resp.as_bytes()).unwrap();
                    }
                    "notifications/initialized" => {
                        stream.write_all(b"HTTP/1.1 202 Accepted\r\nMcp-Session-Id: sess-42\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    }
                    "tools/list" => {
                        let body = json!({
                            "jsonrpc": "2.0", "id": rid,
                            "result": {"tools": [{"name": "lookup", "description": "Lookup key", "inputSchema": {"type": "object", "properties": {"key": {"type": "string"}}, "required": ["key"]}}]}
                        }).to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(), body
                        );
                        stream.write_all(resp.as_bytes()).unwrap();
                    }
                    "tools/call" => {
                        assert_eq!(req["params"]["name"], "lookup");
                        assert_eq!(req["params"]["arguments"]["key"], "alpha");
                        let sse = format!(
                            "event: message\ndata: {}\n\n",
                            json!({"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "VAL=42"}]}})
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            sse.len(), sse
                        );
                        stream.write_all(resp.as_bytes()).unwrap();
                    }
                    other => panic!("unexpected MCP HTTP method: {other}"),
                }
            }
        });

        fs::write(
            root.join(".agents/mcp-settings.json"),
            json!({
                "mcpServers": {
                    "http_srv": {
                        "type": "http",
                        "url": format!("http://{mcp_addr}/mcp"),
                        "headers": {"Authorization": "Bearer ${NIB_TEST_UNSET_HTTP:-test_secret_tok}"}
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let (base, req_rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "choices": [{"finish_reason": "tool_calls", "message": {
                        "role": "assistant", "content": "",
                        "tool_calls": [{"id": "mh1", "type": "function", "function": {"name": "mcp__http_srv__lookup", "arguments": "{\"key\":\"alpha\"}"}}]
                    }}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 5}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "MCP_HTTP_DONE"}}],
                    "usage": {"prompt_tokens": 22, "completion_tokens": 4}
                }),
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut ag = open_agent(root, dir, false, cfg, None, false, false).unwrap();
        ag.push_msg(json!({"role": "user", "content": "call mcp http"}));

        let ant_req = openai_to_anthropic_req_with_mcp(
            "claude-sonnet-5-5",
            1024,
            &ag.request_messages(),
            true,
            false,
            ag.mcp.tools(),
        );
        assert_eq!(ant_req["tools"][2]["name"], "mcp__http_srv__lookup");
        assert!(ant_req["tools"][1].get("cache_control").is_none());
        assert_eq!(
            ant_req["tools"][2]["cache_control"],
            json!({"type": "ephemeral"})
        );

        assert_eq!(ag.run(), 0);
        mcp_handle.join().unwrap();
        handle.join().unwrap();

        let _r0 = req_rx.recv().unwrap();
        let r1 = req_rx.recv().unwrap();
        assert!(r1.1["messages"].as_array().unwrap().iter().any(|m| {
            m["role"] == "tool" && m["content"].as_str().unwrap_or("").contains("VAL=42")
        }));
    }

    #[test]
    fn test_mcp_sse_mock_server_end_to_end_and_http_fallback() {
        fn run_sse_case(cfg_type: &str, expect_initial_400: bool) {
            let tmp = TempDir::new(&format!("mcp-sse-e2e-{cfg_type}"));
            let root = &tmp.0;
            let dir = agents_dir(root).join("worker");
            fs::create_dir_all(root.join(".agents")).unwrap();
            fs::create_dir_all(dir.join("inbox")).unwrap();
            fs::create_dir_all(dir.join("out")).unwrap();

            let mcp_listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let mcp_addr = mcp_listener.local_addr().unwrap();
            let mcp_handle = thread::spawn(move || {
                // Keep the persistent GET /sse socket open while servicing POST /sse?sessionId=... requests.
                let mut sse_stream: Option<std::net::TcpStream> = None;
                let mut handled_calls = 0usize;
                let mut saw_missing_session_400 = false;

                while handled_calls < 4 {
                    let (mut stream, _) = mcp_listener.accept().unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut req_line = String::new();
                    reader.read_line(&mut req_line).unwrap();
                    let mut content_len = 0usize;
                    let mut hdrs = String::new();
                    loop {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap();
                        if line.trim().is_empty() {
                            break;
                        }
                        hdrs.push_str(&line);
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut buf = vec![0u8; content_len];
                    if content_len > 0 {
                        reader.read_exact(&mut buf).unwrap();
                    }
                    let low_hdrs = hdrs.to_ascii_lowercase();
                    assert!(
                        low_hdrs.contains("authorization: bearer sse_tok_99"),
                        "missing auth header: {hdrs}"
                    );

                    let parts: Vec<&str> = req_line.split_whitespace().collect();
                    let method = parts.first().copied().unwrap_or("");
                    let target = parts.get(1).copied().unwrap_or("");

                    if method == "GET" && target == "/sse" {
                        let init = concat!(
                            "HTTP/1.1 200 OK\r\n",
                            "Content-Type: text/event-stream\r\n",
                            "Cache-Control: no-cache\r\n",
                            "Connection: keep-alive\r\n\r\n",
                            ": keepalive comment\n\n",
                            "event: endpoint\n",
                            "data: /sse?sessionId=pw-sess-99\n\n"
                        );
                        stream.write_all(init.as_bytes()).unwrap();
                        stream.flush().unwrap();
                        sse_stream = Some(stream);
                        continue;
                    }

                    if method == "POST" && target == "/sse" {
                        saw_missing_session_400 = true;
                        let body = "Missing sessionId";
                        let resp = format!(
                            "HTTP/1.1 400 Bad Request\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        stream.write_all(resp.as_bytes()).unwrap();
                        continue;
                    }

                    assert_eq!(method, "POST");
                    assert_eq!(target, "/sse?sessionId=pw-sess-99");
                    let req: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
                    let rid = req.get("id").cloned();

                    // Respond 202 Accepted on the POST and deliver the JSON-RPC reply over GET /sse.
                    let acc = "HTTP/1.1 202 Accepted\r\nContent-Type: text/plain\r\nContent-Length: 8\r\nConnection: close\r\n\r\nAccepted";
                    stream.write_all(acc.as_bytes()).unwrap();
                    stream.flush().unwrap();

                    handled_calls += 1;
                    let sse = sse_stream.as_mut().expect("SSE stream must be open");
                    match req["method"].as_str().unwrap_or("") {
                        "initialize" => {
                            let ev = format!(
                                "event: message\ndata: {}\n\n",
                                json!({
                                    "jsonrpc": "2.0", "id": rid,
                                    "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "playwright-mock", "version": "1.0"}}
                                })
                            );
                            sse.write_all(ev.as_bytes()).unwrap();
                            sse.flush().unwrap();
                        }
                        "notifications/initialized" => {}
                        "tools/list" => {
                            let ev = format!(
                                "event: message\ndata: {}\n\n",
                                json!({
                                    "jsonrpc": "2.0", "id": rid,
                                    "result": {"tools": [{
                                        "name": "browser_navigate",
                                        "description": "Navigate browser to URL",
                                        "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"]}
                                    }]}
                                })
                            );
                            sse.write_all(ev.as_bytes()).unwrap();
                            sse.flush().unwrap();
                        }
                        "tools/call" => {
                            assert_eq!(req["params"]["name"], "browser_navigate");
                            assert_eq!(
                                req["params"]["arguments"]["url"],
                                "http://example.test/app"
                            );
                            // Emit a server-initiated ping with the same id first to verify response filtering.
                            let noise = format!(
                                "event: message\ndata: {}\n\n",
                                json!({"jsonrpc": "2.0", "id": rid, "method": "ping"})
                            );
                            let ev = format!(
                                "event: message\ndata: {}\n\n",
                                json!({
                                    "jsonrpc": "2.0", "id": rid,
                                    "result": {"content": [{"type": "text", "text": "NAV_OK:example.test"}]}
                                })
                            );
                            sse.write_all(noise.as_bytes()).unwrap();
                            sse.write_all(ev.as_bytes()).unwrap();
                            sse.flush().unwrap();
                        }
                        other => panic!("unexpected MCP SSE method: {other}"),
                    }
                }
                assert_eq!(saw_missing_session_400, expect_initial_400);
            });

            fs::write(
                root.join(".agents/mcp-settings.json"),
                json!({
                    "mcpServers": {
                        "playwright": {
                            "type": cfg_type,
                            "url": format!("http://{mcp_addr}/sse"),
                            "headers": {"Authorization": "Bearer ${NIB_TEST_UNSET_SSE:-sse_tok_99}"}
                        }
                    }
                })
                .to_string(),
            )
            .unwrap();

            let (base, req_rx, handle) = spawn_mock_http(vec![
                (
                    200,
                    json!({
                        "choices": [{"finish_reason": "tool_calls", "message": {
                            "role": "assistant", "content": "",
                            "tool_calls": [{"id": "ms1", "type": "function", "function": {"name": "mcp__playwright__browser_navigate", "arguments": "{\"url\":\"http://example.test/app\"}"}}]
                        }}],
                        "usage": {"prompt_tokens": 12, "completion_tokens": 5}
                    }),
                ),
                (
                    200,
                    json!({
                        "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "MCP_SSE_DONE"}}],
                        "usage": {"prompt_tokens": 22, "completion_tokens": 4}
                    }),
                ),
            ]);

            let mut cfg = defaults();
            cfg["model"] = json!("test-model");
            cfg["api_base"] = json!(base);
            cfg["api_format"] = json!("openai");
            let mut ag = open_agent(root, dir, false, cfg, None, false, false).unwrap();
            assert!(ag.mcp.has_tool("mcp__playwright__browser_navigate"));
            ag.push_msg(json!({"role": "user", "content": "navigate via mcp sse"}));
            assert_eq!(ag.run(), 0);
            mcp_handle.join().unwrap();
            handle.join().unwrap();

            let _r0 = req_rx.recv().unwrap();
            let r1 = req_rx.recv().unwrap();
            assert!(r1.1["messages"].as_array().unwrap().iter().any(|m| {
                m["role"] == "tool"
                    && m["content"]
                        .as_str()
                        .unwrap_or("")
                        .contains("NAV_OK:example.test")
            }));
        }

        // 1. Explicit type: "sse" connects via GET /sse directly (zero 400).
        run_sse_case("sse", false);
        // 2. Misconfigured type: "http" against a /sse server falls back cleanly after HTTP 400 Missing sessionId.
        run_sse_case("http", true);
    }

    #[test]
    #[ignore = "subscription backends (claude/*, agy/*, codex/*) were removed from the nib harness 2026-12-20"]
    fn test_subscription_cli_mcp_schema_and_normalization() {
        let mcp_tools = vec![
            mcp::McpToolSpec {
                exposed_name: "mcp__playwright__browser_navigate".into(),
                server: "playwright".into(),
                tool_name: "browser_navigate".into(),
                description: "Navigate to a URL".into(),
                input_schema: json!({"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"]}),
            },
            mcp::McpToolSpec {
                exposed_name: "mcp__playwright__browser_snapshot".into(),
                server: "playwright".into(),
                tool_name: "browser_snapshot".into(),
                description: "Take accessibility snapshot".into(),
                input_schema: json!({"type": "object", "properties": {}}),
            },
        ];

        // Empty MCP tools keeps exact original schemas.
        assert_eq!(
            build_cli_tool_schema(SubBackend::Codex, &[]),
            CODEX_BASH_TOOL_SCHEMA_JSON
        );
        assert_eq!(
            build_cli_tool_schema(SubBackend::Claude, &[]),
            BASH_TOOL_SCHEMA_JSON
        );
        assert_eq!(
            build_cli_tool_schema(SubBackend::Agy, &[]),
            BASH_TOOL_SCHEMA_JSON
        );

        // Codex strict schema with MCP tools: every property in required, additionalProperties=false, enum includes MCP tools.
        let codex_schema: Value =
            serde_json::from_str(&build_cli_tool_schema(SubBackend::Codex, &mcp_tools)).unwrap();
        let item = &codex_schema["properties"]["tool_calls"]["items"];
        assert_eq!(item["additionalProperties"], json!(false));
        let props = item["properties"].as_object().unwrap();
        let reqs: Vec<&str> = item["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for k in props.keys() {
            assert!(
                reqs.contains(&k.as_str()),
                "codex strict schema missing required key {k}"
            );
        }
        let enum_vals: Vec<&str> = item["properties"]["name"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            enum_vals,
            vec![
                "bash",
                "view_image",
                "mcp__playwright__browser_navigate",
                "mcp__playwright__browser_snapshot"
            ]
        );

        // System prompt includes MCP tool catalog.
        let (sys, _) = format_cli_messages_with_mcp(
            &[json!({"role": "user", "content": "hi"})],
            false,
            &mcp_tools,
        );
        assert!(sys.contains("mcp__playwright__browser_navigate"));
        assert!(sys.contains("arguments_json"));
        assert!(build_agy_bridge_agent_md(&mcp_tools).contains("arguments_json"));

        // normalize_cli_output parses flat bash + flat MCP calls (arguments_json string, null args, object args).
        let structured = json!({
            "content": "",
            "tool_calls": [
                {"name": "bash", "command": "echo hi", "timeout_s": null, "background": null, "arguments_json": null},
                {"name": "mcp__playwright__browser_navigate", "command": null, "timeout_s": null, "background": null, "arguments_json": "{\"url\":\"http://example.test/app\"}"},
                {"name": "mcp__playwright__browser_snapshot", "command": null, "timeout_s": null, "background": null, "arguments_json": null}
            ]
        });
        let out = normalize_cli_output(Some(&structured), "", false, Value::Null);
        let tcs = out["choices"][0]["message"]["tool_calls"]
            .as_array()
            .unwrap();
        assert_eq!(tcs.len(), 3);
        assert_eq!(tcs[0]["function"]["name"], "bash");
        assert_eq!(tcs[0]["function"]["arguments"], "{\"command\":\"echo hi\"}");
        assert_eq!(
            tcs[1]["function"]["name"],
            "mcp__playwright__browser_navigate"
        );
        assert_eq!(
            tcs[1]["function"]["arguments"],
            "{\"url\":\"http://example.test/app\"}"
        );
        assert_eq!(
            tcs[2]["function"]["name"],
            "mcp__playwright__browser_snapshot"
        );
        assert_eq!(tcs[2]["function"]["arguments"], "{}");

        // End-to-end subscription CLI (codex) calling an SSE MCP tool via dynamic --output-schema.
        let py = test_python();
        let tmp = TempDir::new("sub-cli-mcp-sse");
        let root = &tmp.0;
        let dir = agents_dir(root).join("worker");
        fs::create_dir_all(root.join(".agents")).unwrap();
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let mcp_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mcp_addr = mcp_listener.local_addr().unwrap();
        let mcp_handle = thread::spawn(move || {
            let mut sse_stream: Option<std::net::TcpStream> = None;
            let mut handled = 0usize;
            while handled < 4 {
                let (mut stream, _) = mcp_listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                reader.read_line(&mut req_line).unwrap();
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
                if content_len > 0 {
                    reader.read_exact(&mut buf).unwrap();
                }
                let parts: Vec<&str> = req_line.split_whitespace().collect();
                if parts.first().copied() == Some("GET") {
                    stream.write_all(concat!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: keep-alive\r\n\r\n",
                        "event: endpoint\ndata: /messages?sessionId=cli-sse-1\n\n"
                    ).as_bytes()).unwrap();
                    stream.flush().unwrap();
                    sse_stream = Some(stream);
                    continue;
                }
                assert_eq!(parts.get(1).copied(), Some("/messages?sessionId=cli-sse-1"));
                let req: Value = serde_json::from_slice(&buf).unwrap();
                let rid = req.get("id").cloned();
                stream
                    .write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                handled += 1;
                let sse = sse_stream.as_mut().unwrap();
                match req["method"].as_str().unwrap_or("") {
                    "initialize" => {
                        let ev = format!(
                            "event: message\ndata: {}\n\n",
                            json!({
                                "jsonrpc": "2.0", "id": rid,
                                "result": {"protocolVersion": "2024-11-05", "capabilities": {"tools": {}}, "serverInfo": {"name": "demo", "version": "1.0"}}
                            })
                        );
                        sse.write_all(ev.as_bytes()).unwrap();
                        sse.flush().unwrap();
                    }
                    "notifications/initialized" => {}
                    "tools/list" => {
                        let ev = format!(
                            "event: message\ndata: {}\n\n",
                            json!({
                                "jsonrpc": "2.0", "id": rid,
                                "result": {"tools": [{"name": "ping", "description": "Echo msg", "inputSchema": {"type": "object", "properties": {"msg": {"type": "string"}}, "required": ["msg"]}}]}
                            })
                        );
                        sse.write_all(ev.as_bytes()).unwrap();
                        sse.flush().unwrap();
                    }
                    "tools/call" => {
                        let msg_val = req["params"]["arguments"]["msg"].as_str().unwrap_or("");
                        let ev = format!(
                            "event: message\ndata: {}\n\n",
                            json!({
                                "jsonrpc": "2.0", "id": rid,
                                "result": {"content": [{"type": "text", "text": format!("PONG:{msg_val}")}]}
                            })
                        );
                        sse.write_all(ev.as_bytes()).unwrap();
                        sse.flush().unwrap();
                    }
                    other => panic!("unexpected method {other}"),
                }
            }
        });

        fs::write(
            root.join(".agents/mcp-settings.json"),
            json!({"mcpServers": {"demo": {"type": "sse", "url": format!("http://{mcp_addr}/sse")}}}).to_string(),
        ).unwrap();

        let mock_cli = root.join("mock_codex_mcp.py");
        fs::write(
            &mock_cli,
            r#"import json, sys
from pathlib import Path
args = sys.argv[1:]
schema_path = args[args.index("--output-schema") + 1]
schema = json.loads(Path(schema_path).read_text())
enum_vals = schema["properties"]["tool_calls"]["items"]["properties"]["name"]["enum"]
assert "mcp__demo__ping" in enum_vals, f"missing mcp tool in schema enum: {enum_vals}"
prompt = sys.stdin.read()
if "PONG:hello" not in prompt:
    out = {"content": "", "tool_calls": [{"name": "mcp__demo__ping", "command": None, "timeout_s": None, "background": None, "arguments_json": json.dumps({"msg": "hello"})}]}
else:
    out = {"content": "CLI_SSE_MCP_OK", "tool_calls": []}
print(json.dumps({"type": "thread.started", "thread_id": "t_mcp_1"}))
print(json.dumps({"type": "item.completed", "item": {"type": "agent_message", "text": json.dumps(out)}}))
print(json.dumps({"type": "turn.completed", "usage": {"input_tokens": 20, "cached_input_tokens": 0, "output_tokens": 10}}))
"#,
        ).unwrap();

        let mut cfg = defaults();
        cfg["model"] = json!("codex/gpt-5.3-codex");
        cfg["codex_direct"] = json!(false);
        cfg["sub_cli_cmd"] = json!([py, mock_cli.to_string_lossy().to_string()]);
        let mut ag = open_agent(root, dir, false, cfg, None, false, false).unwrap();
        assert!(ag.mcp.has_tool("mcp__demo__ping"));
        ag.push_msg(json!({"role": "user", "content": "ping demo mcp"}));
        assert_eq!(ag.run(), 0);
        mcp_handle.join().unwrap();
        let tx = ag.request_messages();
        assert!(tx
            .iter()
            .any(|m| m["role"] == "tool"
                && m["content"].as_str().unwrap_or("").contains("PONG:hello")));
        assert!(tx.iter().any(|m| m["role"] == "assistant"
            && m["content"]
                .as_str()
                .unwrap_or("")
                .contains("CLI_SSE_MCP_OK")));
    }

    #[test]
    fn test_subscription_cli_session_resume_invalidation_and_fallback() {
        let py = test_python();
        let tmp = TempDir::new("sub-resume");
        let root = &tmp.0;
        let dir = agents_dir(root).join("worker");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let claude_log = root.join("claude_calls.jsonl");
        let claude_fail_flag = root.join("claude_fail_resume");
        let claude_mock = root.join("mock_claude_resume.py");
        fs::write(
            &claude_mock,
            format!(
                r#"import json, os, pathlib, sys
stdin_s = sys.stdin.read()
with open({:?}, "a") as f:
    f.write(json.dumps({{"argv": sys.argv[1:], "stdin": stdin_s}}) + "\n")
if "--resume" in sys.argv and pathlib.Path({:?}).exists():
    sys.stderr.write("session not found\n")
    sys.exit(1)
sid = sys.argv[sys.argv.index("--resume") + 1] if "--resume" in sys.argv else "cl-sid-1"
is_first = "--resume" not in sys.argv and "first task" in stdin_s and "after " not in stdin_s
if is_first:
    print(json.dumps({{"session_id": sid, "result": "", "structured_output": {{"content": "", "tool_calls": [{{"name": "bash", "command": "echo hi"}}]}}, "usage": {{"input_tokens": 10, "cache_read_input_tokens": 0, "output_tokens": 4}}}}))
else:
    print(json.dumps({{"session_id": sid, "result": "", "structured_output": {{"content": "ok", "tool_calls": []}}, "usage": {{"input_tokens": 10, "cache_read_input_tokens": 50, "output_tokens": 4}}}}))
"#,
                claude_log.display(),
                claude_fail_flag.display(),
            ),
        )
        .unwrap();

        let py_s = py.to_string();
        let cl_cmd = [py_s.clone(), claude_mock.to_string_lossy().into_owned()];
        let mut ag_cl = test_agent(
            dir.clone(),
            json!({"request_timeout_s": 5, "no_tools": false}),
            vec![json!({"role": "user", "content": "first task"})],
        );
        ag_cl.retry_base_ms = 1;
        let (r1, _) = ag_cl
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd))
            .unwrap();
        let tc1_id = r1["choices"][0]["message"]["tool_calls"][0]["id"]
            .as_str()
            .unwrap()
            .to_string();
        ag_cl.msgs.push(r1["choices"][0]["message"].clone());
        ag_cl
            .msgs
            .push(json!({"role": "tool", "tool_call_id": tc1_id, "content": "delta_tool_1"}));
        let (r2, _) = ag_cl
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd))
            .unwrap();
        ag_cl.msgs.push(r2["choices"][0]["message"].clone());

        // Mutating an earlier user turn breaks prefix -> forces fresh session.
        ag_cl.msgs[0]["content"] = json!("edited first task");
        ag_cl
            .msgs
            .push(json!({"role": "user", "content": "after edit"}));
        let (r3, _) = ag_cl
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd))
            .unwrap();
        ag_cl.msgs.push(r3["choices"][0]["message"].clone());

        // Updating AGENTS.md changes system prompt -> forces fresh session.
        fs::write(root.join("AGENTS.md"), "PROJECT_RULE_V2").unwrap();
        ag_cl
            .msgs
            .push(json!({"role": "user", "content": "after agents edit"}));
        let (r4, _) = ag_cl
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd))
            .unwrap();
        ag_cl.msgs.push(r4["choices"][0]["message"].clone());

        // Simulated --resume error falls back transparently to fresh call and logs event.
        fs::write(&claude_fail_flag, "1").unwrap();
        ag_cl
            .msgs
            .push(json!({"role": "user", "content": "trigger fallback"}));
        let _ = ag_cl
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd))
            .unwrap();

        let cl_rows: Vec<Value> = fs::read_to_string(&claude_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(cl_rows.len(), 6);
        let argv0: Vec<&str> = cl_rows[0]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(!argv0.contains(&"--no-session-persistence"));
        assert!(argv0.contains(&"--system-prompt"));
        let argv1: Vec<&str> = cl_rows[1]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(argv1.windows(2).any(|w| w == ["--resume", "cl-sid-1"]));
        assert!(!argv1.contains(&"--system-prompt"));
        assert!(cl_rows[1]["stdin"]
            .as_str()
            .unwrap()
            .contains("delta_tool_1"));
        assert!(!cl_rows[1]["stdin"].as_str().unwrap().contains("first task"));
        assert!(!cl_rows[2]["argv"]
            .as_array()
            .unwrap()
            .contains(&json!("--resume")));
        assert!(cl_rows[2]["stdin"]
            .as_str()
            .unwrap()
            .contains("edited first task"));
        assert!(!cl_rows[3]["argv"]
            .as_array()
            .unwrap()
            .contains(&json!("--resume")));
        assert!(cl_rows[4]["argv"]
            .as_array()
            .unwrap()
            .contains(&json!("--resume")));
        assert!(!cl_rows[5]["argv"]
            .as_array()
            .unwrap()
            .contains(&json!("--resume")));
        assert!(fs::read_to_string(dir.join("events.jsonl"))
            .unwrap()
            .contains("\"kind\":\"cli_resume_fallback\""));

        // Codex resume: developer_instructions on turn 1, thread_id captured, turn 2 uses
        // `exec resume <sid>` without `--sandbox`, and cumulative usage is converted to turn deltas.
        let codex_log = root.join("codex_calls.jsonl");
        let codex_mock = root.join("mock_codex_resume.py");
        fs::write(
            &codex_mock,
            format!(
                r#"import json, sys
stdin_s = sys.stdin.read()
is_resume = len(sys.argv) > 2 and sys.argv[2] == "resume"
with open({:?}, "a") as f:
    f.write(json.dumps({{"argv": sys.argv[1:], "stdin": stdin_s}}) + "\n")
print(json.dumps({{"type": "thread.started", "thread_id": "cx-tid-1"}}))
print(json.dumps({{"type": "item.completed", "item": {{"type": "agent_message", "text": "cx ok"}}}}))
usage = {{"input_tokens": 250, "cached_input_tokens": 115, "output_tokens": 14}} if is_resume else {{"input_tokens": 120, "cached_input_tokens": 0, "output_tokens": 6}}
print(json.dumps({{"type": "turn.completed", "usage": usage}}))
"#,
                codex_log.display(),
            ),
        )
        .unwrap();
        let cx_cmd = [py_s.clone(), codex_mock.to_string_lossy().into_owned()];
        let mut ag_cx = test_agent(
            dir.clone(),
            json!({"request_timeout_s": 5, "no_tools": false}),
            vec![json!({"role": "user", "content": "cx turn 1"})],
        );
        let (c1, _) = ag_cx
            .call_subscription_cli_with(SubBackend::Codex, "gpt-6.3-astra", Some(&cx_cmd))
            .unwrap();
        assert_eq!(c1["usage"]["prompt_tokens"], 120);
        assert_eq!(c1["usage"]["prompt_tokens_details"]["cached_tokens"], 0);
        assert_eq!(c1["usage"]["completion_tokens"], 6);
        ag_cx.msgs.push(c1["choices"][0]["message"].clone());
        ag_cx
            .msgs
            .push(json!({"role": "user", "content": "cx delta 2"}));
        let (c2, _) = ag_cx
            .call_subscription_cli_with(SubBackend::Codex, "gpt-6.3-astra", Some(&cx_cmd))
            .unwrap();
        assert_eq!(c2["usage"]["prompt_tokens"], 130);
        assert_eq!(c2["usage"]["prompt_tokens_details"]["cached_tokens"], 115);
        assert_eq!(c2["usage"]["completion_tokens"], 8);
        let cx_rows: Vec<Value> = fs::read_to_string(&codex_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(cx_rows.len(), 2);
        let cx_argv0: Vec<&str> = cx_rows[0]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(cx_argv0.contains(&"approval_policy=\"never\""));
        assert!(cx_argv0
            .iter()
            .any(|a| a.starts_with("developer_instructions=")));
        assert!(!cx_rows[0]["stdin"]
            .as_str()
            .unwrap()
            .contains("nib's shell-relay JSON schema"));
        assert!(cx_rows[0]["stdin"].as_str().unwrap().contains("cx turn 1"));
        let cx_argv1: Vec<&str> = cx_rows[1]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(cx_argv1.starts_with(&["exec", "resume", "cx-tid-1"]));
        assert!(cx_argv1.contains(&"approval_policy=\"never\""));
        assert!(!cx_argv1.contains(&"--sandbox"));
        assert!(cx_argv1.contains(&"--output-schema"));
        assert!(!cx_rows[1]["stdin"].as_str().unwrap().contains("cx turn 1"));
        assert!(cx_rows[1]["stdin"].as_str().unwrap().contains("cx delta 2"));

        // AGY resume: stable agy-ws cwd, `--conversation agy-cid-1`, and cumulative -> delta usage math.
        let agy_log = root.join("agy_calls.jsonl");
        let agy_mock = root.join("mock_agy_resume.py");
        fs::write(
            &agy_mock,
            format!(
                r#"import json, os, sys
stdin_s = sys.stdin.read().strip()
is_resume = "--conversation" in sys.argv
with open({:?}, "a") as f:
    f.write(json.dumps({{"argv": sys.argv[1:], "cwd": os.getcwd(), "stdin": stdin_s}}) + "\n")
usage = {{"input_tokens": 115, "cache_read_tokens": 90, "output_tokens": 35}} if is_resume else {{"input_tokens": 100, "cache_read_tokens": 0, "output_tokens": 20}}
print(json.dumps({{"event": "result", "conversation_id": "agy-cid-1", "result": {{"status": "SUCCESS", "conversation_id": "agy-cid-1", "response": "agy ok", "usage": usage}}}}))
"#,
                agy_log.display(),
            ),
        )
        .unwrap();
        let ag_cmd = [py_s, agy_mock.to_string_lossy().into_owned()];
        let mut ag_agy = test_agent(
            dir.clone(),
            json!({"request_timeout_s": 5, "no_tools": true, "reasoning_effort": "medium", "agy_persistent": false}),
            vec![json!({"role": "user", "content": "agy turn 1"})],
        );
        let (a1, _) = ag_agy
            .call_subscription_cli_with(SubBackend::Agy, "gemini-4-neon", Some(&ag_cmd))
            .unwrap();
        assert_eq!(a1["usage"]["prompt_tokens"], 100);
        ag_agy.msgs.push(a1["choices"][0]["message"].clone());
        ag_agy
            .msgs
            .push(json!({"role": "user", "content": "agy delta 2"}));
        let (a2, _) = ag_agy
            .call_subscription_cli_with(SubBackend::Agy, "gemini-4-neon", Some(&ag_cmd))
            .unwrap();
        assert_eq!(a2["usage"]["prompt_tokens"], 105);
        assert_eq!(a2["usage"]["prompt_tokens_details"]["cached_tokens"], 90);
        assert_eq!(a2["usage"]["completion_tokens"], 15);
        let ag_rows: Vec<Value> = fs::read_to_string(&agy_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ag_rows.len(), 2);
        assert_eq!(ag_rows[0]["cwd"], ag_rows[1]["cwd"]);
        assert!(ag_rows[0]["cwd"].as_str().unwrap().ends_with("agy-ws"));
        let ag_argv1: Vec<&str> = ag_rows[1]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(ag_argv1
            .windows(2)
            .any(|w| w == ["--conversation", "agy-cid-1"]));
        let st1: Value = serde_json::from_str(ag_rows[1]["stdin"].as_str().unwrap()).unwrap();
        let body1 = st1["message"]["content"].as_str().unwrap();
        assert!(body1.contains("agy delta 2"));
        assert!(!body1.contains("agy turn 1"));
    }

    #[test]
    fn test_agy_persistent_stream_reuse_respawn_and_edit_invalidation() {
        let tmp = TempDir::new("agy_persist");
        let root = tmp.0.clone();
        let dir = root.join(".nib/agents/a");
        fs::create_dir_all(&dir).unwrap();
        let py = if cfg!(windows) { "python" } else { "python3" };
        let spawn_log = root.join("agy_persist_spawns.jsonl");
        let mock = root.join("mock_agy_persist.py");
        fs::write(
            &mock,
            format!(
                r#"import json, os, sys
pid = os.getpid()
argv = sys.argv[1:]
is_resume = "--conversation" in argv
turn_idx = 0
with open({:?}, "a") as f:
    f.write(json.dumps({{"event": "spawn", "pid": pid, "argv": argv}}) + "\n")
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    turn_idx += 1
    obj = json.loads(raw)
    content = obj["message"]["content"]
    with open({:?}, "a") as f:
        f.write(json.dumps({{"event": "turn", "pid": pid, "turn": turn_idx, "is_resume": is_resume, "content": content}}) + "\n")
    if "CRASH_AFTER_THIS" in content and not is_resume and "EDITED" not in content:
        # Simulate unexpected worker exit right before replying on turn 3
        sys.exit(1)
    usage = {{
        "input_tokens": 100 + 20 * turn_idx,
        "cache_read_tokens": 80 * (turn_idx - 1),
        "output_tokens": 10 * turn_idx,
    }}
    if is_resume:
        usage = {{"input_tokens": 170, "cache_read_tokens": 180, "output_tokens": 35}}
    out = {{
        "event": "result",
        "conversation_id": "agy-p-1",
        "result": {{
            "status": "SUCCESS",
            "conversation_id": "agy-p-1",
            "response": f"reply pid={{pid}} t={{turn_idx}}",
            "usage": usage,
        }},
    }}
    print(json.dumps(out), flush=True)
"#,
                spawn_log.display(),
                spawn_log.display(),
            ),
        )
        .unwrap();

        let cmd = [py.to_string(), mock.to_string_lossy().into_owned()];
        let mut ag = test_agent(
            dir.clone(),
            json!({"request_timeout_s": 5, "no_tools": true, "reasoning_effort": "medium"}),
            vec![json!({"role": "user", "content": "turn 1 prompt"})],
        );

        // Turn 1: spawns persistent worker with --print-timeout 0s
        let (r1, _) = ag
            .call_subscription_cli_with(SubBackend::Agy, "gemini-4-neon", Some(&cmd))
            .unwrap();
        assert_eq!(r1["usage"]["prompt_tokens"], 120);
        assert!(ag.agy_proc.as_mut().is_some_and(|p| p.is_alive()));

        // Turn 2: reuses SAME live persistent process (zero respawn), sends delta only, computes delta usage
        ag.msgs.push(r1["choices"][0]["message"].clone());
        ag.msgs
            .push(json!({"role": "user", "content": "turn 2 delta"}));
        let (r2, _) = ag
            .call_subscription_cli_with(SubBackend::Agy, "gemini-4-neon", Some(&cmd))
            .unwrap();
        assert_eq!(r2["usage"]["prompt_tokens"], 100); // (140+80) - (120+0)
        assert_eq!(r2["usage"]["prompt_tokens_details"]["cached_tokens"], 80);
        assert_eq!(r2["usage"]["completion_tokens"], 10);

        // Turn 3: persistent worker crashes -> transparently respawns WITH --conversation agy-p-1 & delta only
        ag.msgs.push(r2["choices"][0]["message"].clone());
        ag.msgs
            .push(json!({"role": "user", "content": "turn 3 CRASH_AFTER_THIS"}));
        let (r3, _) = ag
            .call_subscription_cli_with(SubBackend::Agy, "gemini-4-neon", Some(&cmd))
            .unwrap();
        assert_eq!(r3["usage"]["prompt_tokens"], 130); // (170+180) - (140+80)
        assert_eq!(r3["usage"]["prompt_tokens_details"]["cached_tokens"], 100);
        assert_eq!(r3["usage"]["completion_tokens"], 15);

        // Turn 4: transcript edited (first message mutated) -> drops persistent worker, spawns fresh WITHOUT --conversation
        ag.msgs[0] = json!({"role": "user", "content": "EDITED turn 1 prompt"});
        ag.msgs.push(r3["choices"][0]["message"].clone());
        ag.msgs
            .push(json!({"role": "user", "content": "turn 4 after edit"}));
        let (_r4, _) = ag
            .call_subscription_cli_with(SubBackend::Agy, "gemini-4-neon", Some(&cmd))
            .unwrap();

        // Drop agent cleanly (verifies Drop terminates child promptly)
        drop(ag);

        let rows: Vec<Value> = fs::read_to_string(&spawn_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let spawns: Vec<&Value> = rows.iter().filter(|r| r["event"] == "spawn").collect();
        let turns: Vec<&Value> = rows.iter().filter(|r| r["event"] == "turn").collect();

        // Exactly 3 spawns total:
        //   spawn 0: Turn 1 + Turn 2 (reused!) + Turn 3 crash attempt
        //   spawn 1: Turn 3 automatic --conversation agy-p-1 respawn
        //   spawn 2: Turn 4 fresh spawn after transcript edit (no --conversation)
        assert_eq!(spawns.len(), 3, "spawns={spawns:?}");
        let argv0: Vec<&str> = spawns[0]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            argv0.windows(2).any(|w| w == ["--print-timeout", "0s"]),
            "argv0={argv0:?}"
        );
        assert!(!argv0.contains(&"--conversation"));
        let argv1: Vec<&str> = spawns[1]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            argv1.windows(2).any(|w| w == ["--conversation", "agy-p-1"]),
            "argv1={argv1:?}"
        );
        let argv2: Vec<&str> = spawns[2]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(!argv2.contains(&"--conversation"), "argv2={argv2:?}");

        // Turn 1 and Turn 2 ran in the EXACT same PID!
        assert_eq!(turns[0]["pid"], turns[1]["pid"]);
        assert!(turns[1]["content"]
            .as_str()
            .unwrap()
            .contains("turn 2 delta"));
        assert!(!turns[1]["content"]
            .as_str()
            .unwrap()
            .contains("turn 1 prompt"));
        // Respawned Turn 3 got delta only, not full history
        let t3_respawn = turns.iter().find(|t| t["is_resume"] == true).unwrap();
        assert!(t3_respawn["content"]
            .as_str()
            .unwrap()
            .contains("turn 3 CRASH_AFTER_THIS"));
        assert!(!t3_respawn["content"]
            .as_str()
            .unwrap()
            .contains("turn 1 prompt"));
        // Post-edit Turn 4 got full edited history
        let t4 = turns.last().unwrap();
        assert!(t4["content"]
            .as_str()
            .unwrap()
            .contains("EDITED turn 1 prompt"));
        assert!(t4["content"]
            .as_str()
            .unwrap()
            .contains("turn 4 after edit"));
    }

    #[test]
    fn test_observability_meta_meter_status_bar_edit_history_and_resume() {
        // 1. Standard NIST SHA-256 test vectors.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        // 2. Age formatting helpers.
        assert_eq!(fmt_age(0), "0s");
        assert_eq!(fmt_age(59), "59s");
        assert_eq!(fmt_age(125), "2m5s");
        assert_eq!(fmt_age(3665), "1h1m");

        // 3. Zero-denominator safety for ctx_pct and cache_hit_pct.
        let tmp = TempDir::new("obs-meta");
        let dir = tmp.0.join(".nib/agents/main");
        let mut zero_cfg = defaults();
        zero_cfg["context_window"] = json!(0);
        let zero_ag = test_agent(dir.join("zero"), zero_cfg, vec![]);
        assert!(zero_ag.ctx_pct().abs() < 1e-6);
        assert!(zero_ag.cache_hit_pct().abs() < 1e-6);

        // 4. Live agent observability & external transcript edit tracking.
        let mut cfg = defaults();
        cfg["model"] = json!("obs-model");
        cfg["context_window"] = json!(200_000);
        let initial_msgs = vec![
            json!({"role": "user", "content": "one"}),
            json!({"role": "assistant", "content": "two"}),
            json!({"role": "user", "content": "three"}),
        ];
        let mut ag = test_agent(dir.clone(), cfg.clone(), initial_msgs);
        let fixed_started = (now_ms() as u64).saturating_sub(125_000);
        ag.started_ms = fixed_started;
        ag.turn = 4;
        ag.ctx = 50_000;
        ag.tok_in = 800;
        ag.tok_cached = 600;
        ag.tok_out = 120;
        ag.cost = 0.0123;

        let before_raw = ag.disk.clone();
        let before_bytes = before_raw.len();
        let before_sha = sha256_hex(before_raw.as_bytes());
        let compacted_msgs = vec![json!({"role": "user", "content": "compacted summary 1"})];
        let after_raw_1 = transcript_to_jsonl(&compacted_msgs);
        let after_bytes_1 = after_raw_1.len();
        let after_sha_1 = sha256_hex(after_raw_1.as_bytes());
        assert_ne!(before_sha, after_sha_1);
        fs::write(dir.join(TRANSCRIPT), &after_raw_1).unwrap();
        assert!(ag.save("stopped", None));

        let meta1 = read_meta(&dir);
        assert!(meta1["age_s"].as_u64().unwrap() >= 124);
        assert!((meta1["ctx_pct"].as_f64().unwrap() - 25.0).abs() < 1e-6);
        assert!((meta1["cache_hit_pct"].as_f64().unwrap() - 75.0).abs() < 1e-6);
        assert_eq!(meta1["edit_count"], 1);
        let hist1 = meta1["edit_history"].as_array().unwrap();
        assert_eq!(hist1.len(), 1);
        let h0 = &hist1[0];
        assert!(h0["t"].as_u64().unwrap() > 0);
        assert_eq!(h0["turn"], 4);
        assert_eq!(h0["before_msgs"], 3);
        assert_eq!(h0["after_msgs"], 1);
        assert_eq!(h0["before_bytes"], before_bytes);
        assert_eq!(h0["after_bytes"], after_bytes_1);
        assert_eq!(h0["before_sha"], before_sha);
        assert_eq!(h0["after_sha"], after_sha_1);

        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        let edited_ev: Value = evs
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .rfind(|v| v["kind"] == "transcript_edited")
            .unwrap();
        assert_eq!(edited_ev["before"], 3);
        assert_eq!(edited_ev["after"], 1);
        assert_eq!(edited_ev["before_msgs"], 3);
        assert_eq!(edited_ev["after_msgs"], 1);
        assert_eq!(edited_ev["before_bytes"], before_bytes);
        assert_eq!(edited_ev["after_bytes"], after_bytes_1);
        assert_eq!(edited_ev["before_sha"], before_sha);
        assert_eq!(edited_ev["after_sha"], after_sha_1);

        let meter_s = ag.meter();
        assert!(meter_s.contains("age 2m"));
        assert!(meter_s.contains("(25%)"));
        assert!(meter_s.contains("(600 cached)"));
        assert!(meter_s.contains("cached 75%"));
        assert!(meter_s.contains("edits 1"));

        let bar_s = ag.status_bar();
        assert!(bar_s.contains("age 2m"));
        assert!(bar_s.contains("(25%)"));
        assert!(bar_s.contains("cached 75%"));
        assert!(bar_s.contains("edits 1"));

        // 5. Bounded edit_history cap (MAX_EDIT_HISTORY = 20 across 25 total edits).
        let mut last_sha = after_sha_1;
        for i in 2..=25 {
            let raw =
                transcript_to_jsonl(&[json!({"role": "user", "content": format!("edit #{i}")})]);
            last_sha = sha256_hex(raw.as_bytes());
            fs::write(dir.join(TRANSCRIPT), &raw).unwrap();
            assert!(ag.save("stopped", None));
        }
        let meta25 = read_meta(&dir);
        assert_eq!(meta25["edit_count"], 25);
        let hist25 = meta25["edit_history"].as_array().unwrap();
        assert_eq!(hist25.len(), MAX_EDIT_HISTORY);
        assert_eq!(hist25.last().unwrap()["after_sha"], last_sha);

        // 6. Resume persistence via open_agent preserves started, age_s, edit_count, and bounded edit_history.
        let mut resumed = open_agent(&tmp.0, dir.clone(), false, cfg, None, false, false).unwrap();
        assert_eq!(resumed.started_ms, fixed_started);
        assert!(resumed.age_s() >= 124);
        assert_eq!(resumed.edit_count, 25);
        assert_eq!(resumed.edit_history.len(), MAX_EDIT_HISTORY);
        assert!((resumed.ctx_pct() - 25.0).abs() < 1e-6);
        assert!((resumed.cache_hit_pct() - 75.0).abs() < 1e-6);

        let raw26 =
            transcript_to_jsonl(&[json!({"role": "user", "content": "edit #26 post-resume"})]);
        let sha26 = sha256_hex(raw26.as_bytes());
        fs::write(dir.join(TRANSCRIPT), &raw26).unwrap();
        assert!(resumed.save("stopped", None));

        let meta26 = read_meta(&dir);
        assert_eq!(meta26["started"], fixed_started);
        assert!(meta26["age_s"].as_u64().unwrap() >= 124);
        assert_eq!(meta26["edit_count"], 26);
        let hist26 = meta26["edit_history"].as_array().unwrap();
        assert_eq!(hist26.len(), MAX_EDIT_HISTORY);
        assert_eq!(hist26.last().unwrap()["after_sha"], sha26);
    }

    #[test]
    fn test_builtin_api_list_pricing_and_subscription_meter() {
        // 1. Built-in list-pricing table across all frontier families, long-context tiers, & cache writes.
        let p_fable = builtin_api_pricing("claude-fable-5-2").unwrap();
        assert_eq!(
            (
                p_fable.input,
                p_fable.cached,
                p_fable.write_5m,
                p_fable.write_1h,
                p_fable.output
            ),
            (8.0, 0.20, 10.0, 16.0, 40.0)
        );
        assert_eq!(builtin_api_pricing("claude-ultra/fable"), Some(p_fable));

        let p_opus55 = builtin_api_pricing("claude/claude-opus-5-5").unwrap();
        assert_eq!(
            (
                p_opus55.input,
                p_opus55.cached,
                p_opus55.write_5m,
                p_opus55.write_1h,
                p_opus55.output
            ),
            (4.0, 0.20, 5.0, 8.0, 20.0)
        );

        let p_sonnet55 = builtin_api_pricing("claude/claude-sonnet-5-5").unwrap();
        assert_eq!(
            (
                p_sonnet55.input,
                p_sonnet55.cached,
                p_sonnet55.write_5m,
                p_sonnet55.write_1h,
                p_sonnet55.output
            ),
            (2.0, 0.20, 2.50, 4.0, 10.0)
        );

        let p_gpt63 = builtin_api_pricing("codex/gpt-6.3-astra").unwrap();
        assert_eq!(
            (
                p_gpt63.input,
                p_gpt63.cached,
                p_gpt63.output,
                p_gpt63.long_threshold,
                p_gpt63.long_input,
                p_gpt63.long_cached,
                p_gpt63.long_output
            ),
            (8.0, 0.40, 40.0, 272_000, 16.0, 0.80, 60.0)
        );
        assert_eq!(builtin_api_pricing("gpt-6.2-astra"), Some(p_gpt63));
        assert_eq!(builtin_api_pricing("gpt-6.2-sol"), Some(p_gpt63));

        let p_gpt6 = builtin_api_pricing("gpt-6-astra").unwrap();
        assert_eq!(
            (
                p_gpt6.input,
                p_gpt6.cached,
                p_gpt6.output,
                p_gpt6.long_threshold,
                p_gpt6.long_input,
                p_gpt6.long_cached,
                p_gpt6.long_output
            ),
            (10.0, 1.0, 50.0, 272_000, 20.0, 2.0, 75.0)
        );

        let p_neon = builtin_api_pricing("agy/gemini-4-neon-medium").unwrap();
        assert_eq!(
            (p_neon.input, p_neon.cached, p_neon.output),
            (3.0, 0.15, 15.0)
        );
        assert_eq!(
            builtin_api_pricing("agy/gemini-pro-orchestrator-neon"),
            Some(p_neon)
        );

        let p_carbon = builtin_api_pricing("gemini-4-carbon").unwrap();
        assert_eq!(
            (p_carbon.input, p_carbon.cached, p_carbon.output),
            (2.0, 0.10, 10.0)
        );
        assert_eq!(
            builtin_api_pricing("deepseek/deepseek-v4.1-flash-1017")
                .map(|p| (p.input, p.cached, p.output)),
            Some((0.15, 0.003, 0.60))
        );
        assert_eq!(
            builtin_api_pricing("opencode-go/deepseek-v4-pro")
                .map(|p| (p.input, p.cached, p.output)),
            Some((0.66, 0.022, 1.98))
        );
        assert_eq!(
            builtin_api_pricing("deepseek/deepseek-chat").map(|p| (p.input, p.cached, p.output)),
            Some((0.28, 0.028, 0.42))
        );
        assert_eq!(
            builtin_api_pricing("glm/auto:glm-5.4").map(|p| (p.input, p.cached, p.output)),
            Some((0.5, 0.05, 2.0))
        );
        assert_eq!(builtin_api_pricing("local-llama"), None);

        // 2. Cache-read & 5m/1h cache-write math without double-counting:
        // claude-opus-5-5: 200k uncached * $4 + 800k cached * $0.20 + 100k out * $20 = $0.80 + $0.16 + $2.00 = $2.96
        let list_cost =
            compute_api_list_cost("claude/claude-opus-5-5", 1_000_000, 800_000, 100_000).unwrap();
        assert!(
            (list_cost - 2.96).abs() < 1e-9,
            "unexpected list_cost: {list_cost}"
        );
        // claude-fable-5-2: 500k total in = 100k cached ($0.02) + 200k 1h-write ($3.20) + 100k 5m-write ($1.00) + 100k uncached ($0.80) + 50k out ($2.00) = $7.02
        let fable_cost = compute_api_list_cost_detailed(
            "claude/claude-fable-5-2",
            500_000,
            100_000,
            300_000,
            100_000,
            200_000,
            50_000,
        )
        .unwrap();
        assert!(
            (fable_cost - 7.02).abs() < 1e-9,
            "unexpected fable_cost: {fable_cost}"
        );

        // 3. Long-context tier (>272K) & precedence (provider -> config -> built-in list):
        let base_cfg = defaults();
        let empty_u = json!({});
        // <=272K on gpt-6.3-astra: 50k * $8 + 150k * $0.40 + 10k * $40 = 0.40 + 0.06 + 0.40 = $0.86
        let (c_std, api_std, b_std) = compute_turn_cost_with_basis(
            &base_cfg,
            "codex/gpt-6.3-astra",
            &empty_u,
            200_000,
            150_000,
            10_000,
        );
        assert!((c_std - 0.86).abs() < 1e-9);
        assert!((api_std - 0.86).abs() < 1e-9);
        // Historical subscription ids keep the api_equivalent pricing basis (see historically_subscription_model).
        assert_eq!(b_std, "api_equivalent");
        // >272K on gpt-6.3-astra: 100k * $16 + 900k * $0.80 + 10k * $60 = 1.60 + 0.72 + 0.60 = $2.92
        let (c_sub, api_sub, b_sub) = compute_turn_cost_with_basis(
            &base_cfg,
            "codex/gpt-6.3-astra",
            &empty_u,
            1_000_000,
            900_000,
            10_000,
        );
        assert!((c_sub - 2.92).abs() < 1e-9);
        assert!((api_sub - 2.92).abs() < 1e-9);
        assert_eq!(b_sub, "api_equivalent");

        let mut ovr_cfg = defaults();
        ovr_cfg["price_in_per_m"] = json!(1.0);
        ovr_cfg["price_out_per_m"] = json!(2.0);
        let (c_cfg, api_cfg, b_cfg) = compute_turn_cost_with_basis(
            &ovr_cfg,
            "codex/gpt-6.3-astra",
            &empty_u,
            1_000_000,
            900_000,
            10_000,
        );
        assert!((c_cfg - 1.02).abs() < 1e-9);
        assert!((api_cfg - 2.92).abs() < 1e-9);
        assert_eq!(b_cfg, "config");

        let zero_u = json!({"cost_usd": 0.0});
        // agy/gemini-4-neon: 1M uncached * $3 + 100k out * $15 = $4.50
        let (c_prov, api_prov, b_prov) = compute_turn_cost_with_basis(
            &base_cfg,
            "agy/gemini-4-neon",
            &zero_u,
            1_000_000,
            0,
            100_000,
        );
        assert_eq!(c_prov, 0.0);
        assert!((api_prov - 4.50).abs() < 1e-9);
        assert_eq!(b_prov, "provider");

        // 4. End-to-end subscription CLI run populates meta.json (cost_usd, api_cost_usd, cost_basis,
        // tok_cache_write, by_model), meter(), status_bar(), and persists across open_agent resume.
        let tmp = TempDir::new("sub-api-cost");
        let root = &tmp.0;
        let py = test_python();
        let claude_mock = root.join("mock_claude_cost.py");
        fs::write(
            &claude_mock,
            r#"import json, sys
s = sys.stdin.read()
if "step1_ok" in s:
    print(json.dumps({"session_id": "cl-cost-1", "result": "", "structured_output": {"content": "all done", "tool_calls": []}, "usage": {"input_tokens": 100000, "cache_read_input_tokens": 900000, "output_tokens": 20000}}))
else:
    print(json.dumps({"session_id": "cl-cost-1", "result": "", "structured_output": {"content": "", "tool_calls": [{"name": "bash", "command": "echo step1_ok"}]}, "usage": {"input_tokens": 400000, "cache_creation_input_tokens": 100000, "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 100000}, "cache_read_input_tokens": 0, "output_tokens": 10000}}))
"#,
        )
        .unwrap();
        let cl_cmd = [py.to_string(), claude_mock.to_string_lossy().into_owned()];
        let dir = agents_dir(root).join("subcost");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        let mut cfg = defaults();
        cfg["model"] = json!("claude/claude-opus-5-5");
        let mut ag = open_agent(root, dir.clone(), false, cfg.clone(), None, false, false).unwrap();
        ag.push_msg(json!({"role": "user", "content": "run check"}));

        let (r1, _) = ag
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd))
            .unwrap();
        ag.turn += 1;
        ag.record_usage("claude/claude-opus-5-5", &r1["usage"]);
        ag.push_msg(r1["choices"][0]["message"].clone());
        ag.push_msg(json!({"role": "tool", "tool_call_id": r1["choices"][0]["message"]["tool_calls"][0]["id"], "content": "step1_ok"}));
        assert!(ag.save("running", None));

        let (r2, _) = ag
            .call_subscription_cli_with(SubBackend::Claude, "claude-opus-5-5", Some(&cl_cmd))
            .unwrap();
        ag.turn += 1;
        ag.record_usage("claude/claude-opus-5-5", &r2["usage"]);
        ag.push_msg(r2["choices"][0]["message"].clone());
        assert!(ag.save("stopped", None));

        // Turn 1: 400k uncached * $4 ($1.60) + 100k 1h-write * $8 ($0.80) + 10k out * $20 ($0.20) = $2.60
        // Turn 2: 100k uncached * $4 ($0.40) + 900k cached * $0.20 ($0.18) + 20k out * $20 ($0.40) = $0.98
        // Total = $3.58
        let meta = read_meta(&dir);
        assert!(
            (meta["cost_usd"].as_f64().unwrap() - 3.58).abs() < 1e-6,
            "meta={meta}"
        );
        assert!((meta["api_cost_usd"].as_f64().unwrap() - 3.58).abs() < 1e-6);
        assert_eq!(meta["tok_cache_write"], 100_000);
        assert_eq!(meta["cost_basis"], "api_equivalent");
        assert!(
            (meta["by_model"]["claude/claude-opus-5-5"]["api_cost_usd"]
                .as_f64()
                .unwrap()
                - 3.58)
                .abs()
                < 1e-6
        );
        assert_eq!(
            meta["by_model"]["claude/claude-opus-5-5"]["tok_cache_write"],
            100_000
        );
        assert!(
            ag.meter().contains("$3.5800 api-eq"),
            "meter={}",
            ag.meter()
        );
        assert!(
            ag.status_bar().contains("$3.5800 api-eq"),
            "bar={}",
            ag.status_bar()
        );

        let resumed = open_agent(root, dir, false, cfg, None, false, false).unwrap();
        assert!((resumed.cost - 3.58).abs() < 1e-6);
        assert!((resumed.api_cost - 3.58).abs() < 1e-6);
        assert_eq!(resumed.tok_cache_write, 100_000);
        assert_eq!(resumed.cost_basis, "api_equivalent");
        assert!(resumed.meter().contains("$3.5800 api-eq"));
    }

    type RawMockResp = (u16, &'static str, Vec<(&'static str, &'static str)>, String);

    fn spawn_mock_raw_http(responses: Vec<RawMockResp>) -> MockServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            for (status, ctype, extra_headers, body) in responses {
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
                if content_len > 0 {
                    reader.read_exact(&mut buf).unwrap();
                }
                let req_json: Value = serde_json::from_slice(&buf).unwrap_or(Value::Null);
                let _ = tx.send((req_line.trim().to_string(), req_json, headers));
                let reason = match status {
                    200 => "OK",
                    401 => "Unauthorized",
                    429 => "Too Many Requests",
                    _ => "Error",
                };
                let mut extra = String::new();
                for (k, v) in extra_headers {
                    extra.push_str(&format!("{k}: {v}\r\n"));
                }
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });
        (format!("http://{addr}/codex/responses"), rx, handle)
    }

    #[test]
    #[ignore = "subscription backends (claude/*, agy/*, codex/*) were removed from the nib harness 2026-12-20"]
    fn test_codex_direct_responses_sse_and_fallback() {
        let tmp = TempDir::new("codex-direct");
        let root = &tmp.0;
        let auth_path = root.join("auth.json");
        fs::write(
            &auth_path,
            r#"{"tokens":{"access_token":"tok_abc","account_id":"acct_123"}}"#,
        )
        .unwrap();

        let sse_turn1 = [
            json!({"type": "response.reasoning_summary_text.delta", "delta": "thinking..."}),
            json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "reasoning", "id": "rs_srv_1", "encrypted_content": "enc_blob_1", "summary": []}}),
            json!({"type": "response.output_item.done", "output_index": 1, "item": {"type": "function_call", "id": "fc_srv_1", "call_id": "call_1", "name": "bash", "arguments": "{\"command\":\"echo direct_ok\"}"}}),
            json!({"type": "response.completed", "response": {"status": "completed", "usage": {"input_tokens": 2000, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 40}}}),
        ]
        .iter()
        .map(|v| format!("data: {v}\n\n"))
        .collect::<String>()
            + "data: [DONE]\n\n";

        let sse_turn2 = [
            json!({"type": "response.output_text.delta", "delta": "done direct"}),
            json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "message", "id": "msg_srv_2", "role": "assistant", "content": [{"type": "output_text", "text": "done direct"}]}}),
            json!({"type": "response.completed", "response": {"status": "completed", "usage": {"input_tokens": 2100, "input_tokens_details": {"cached_tokens": 1920}, "output_tokens": 15}}}),
        ]
        .iter()
        .map(|v| format!("data: {v}\n\n"))
        .collect::<String>()
            + "data: [DONE]\n\n";

        let (url, rx, handle) = spawn_mock_raw_http(vec![
            (
                200,
                "text/event-stream",
                vec![
                    ("x-codex-turn-state", "ts_turn1_opaque"),
                    ("Set-Cookie", "__oailb=lb_tok_1; Path=/; HttpOnly"),
                ],
                sse_turn1,
            ),
            (200, "text/event-stream", vec![], sse_turn2),
        ]);

        let dir = agents_dir(root).join("cdx_direct");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        let mut cfg = defaults();
        cfg["model"] = json!("codex/gpt-6.3-astra");
        cfg["context_window"] = json!(inferred_context_window("codex/gpt-6.3-astra"));
        cfg["codex_auth_json_path"] = json!(auth_path.to_string_lossy().into_owned());
        cfg["codex_responses_url"] = json!(url);

        let mut agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "user", "content": "run direct check"})],
        );
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();

        let r1 = rx.recv().unwrap();
        let r2 = rx.recv().unwrap();
        assert!(r1.0.starts_with("POST /codex/responses"));
        let h1 = r1.2.to_ascii_lowercase();
        let h2 = r2.2.to_ascii_lowercase();
        assert!(h1.contains("authorization: bearer tok_abc"), "h1={}", r1.2);
        assert!(h1.contains("chatgpt-account-id: acct_123"), "h1={}", r1.2);
        assert!(h1.contains("originator: codex_cli_rs"), "h1={}", r1.2);
        assert!(
            h1.contains("user-agent: codex_cli_rs/0.177.3"),
            "h1={}",
            r1.2
        );
        assert!(!h1.contains("x-codex-turn-state:"), "h1={}", r1.2);
        assert!(
            h2.contains("x-codex-turn-state: ts_turn1_opaque"),
            "h2={}",
            r2.2
        );
        assert!(!h1.contains("cookie:"), "h1={}", r1.2);
        assert!(h2.contains("cookie: __oailb=lb_tok_1"), "h2={}", r2.2);

        let b1 = &r1.1;
        assert_eq!(b1["model"], "gpt-6.3-astra");
        assert_eq!(b1["store"], false);
        assert_eq!(b1["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(b1["stream"], true);
        assert_eq!(b1["parallel_tool_calls"], true);
        assert!(b1.get("max_output_tokens").is_none());
        assert_eq!(b1["tools"][0]["type"], "function");
        assert_eq!(b1["tools"][0]["strict"], false);
        assert_eq!(b1["instructions"], "");
        assert_eq!(b1["input"][0]["role"], "developer");
        assert!(!b1["input"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("You are agent"));
        assert_eq!(b1["input"][1]["role"], "developer");
        assert!(b1["input"][1]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("You are agent"));

        let b2_input = r2.1["input"].as_array().unwrap();
        let r_item = b2_input
            .iter()
            .find(|it| it["type"] == "reasoning")
            .expect("encrypted reasoning preserved");
        assert_eq!(r_item["encrypted_content"], "enc_blob_1");
        assert!(
            r_item.get("id").is_none(),
            "unsent reasoning id must be stripped: {r_item}"
        );
        let fc_item = b2_input
            .iter()
            .find(|it| it["type"] == "function_call")
            .expect("function_call preserved");
        assert!(
            fc_item.get("id").is_none(),
            "unsent function_call id must be stripped: {fc_item}"
        );
        let fco_item = b2_input
            .iter()
            .find(|it| it["type"] == "function_call_output")
            .expect("tool output included");
        assert_eq!(fco_item["call_id"], "call_1");
        assert!(fco_item["output"].as_str().unwrap().contains("direct_ok"));

        let meta = read_meta(&dir);
        assert_eq!(meta["context_window"], 1_050_000);
        assert_eq!(meta["tok_cached"], 1920);
        assert_eq!(meta["cost_basis"], "api_equivalent");
        assert!(meta["api_cost_usd"].as_f64().unwrap() > 0.0);
        assert!(meta["codex_session_id"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));

        // Fallback on HTTP 401 -> codex_direct_fallback + codex CLI path.
        let (fb_url, _fb_rx, fb_handle) = spawn_mock_raw_http(vec![(
            401,
            "application/json",
            vec![],
            json!({"error": {"message": "expired token"}}).to_string(),
        )]);
        let py = test_python();
        let mock_cli = root.join("mock_codex_fb.py");
        fs::write(
            &mock_cli,
            r#"import json, sys
_ = sys.stdin.read()
print(json.dumps({"type": "thread.started", "thread_id": "thr_fb_1"}))
print(json.dumps({"type": "item.completed", "item": {"type": "agent_message", "text": "cli_fb_done"}}))
print(json.dumps({"type": "turn.completed", "usage": {"input_tokens": 500, "cached_input_tokens": 100, "output_tokens": 20}}))
"#,
        )
        .unwrap();
        let fb_dir = agents_dir(root).join("cdx_fb");
        fs::create_dir_all(fb_dir.join("inbox")).unwrap();
        fs::create_dir_all(fb_dir.join("out")).unwrap();
        let mut fb_cfg = defaults();
        fb_cfg["model"] = json!("codex/gpt-6.3-astra");
        fb_cfg["codex_auth_json_path"] = json!(auth_path.to_string_lossy().into_owned());
        fb_cfg["codex_responses_url"] = json!(fb_url);
        fb_cfg["sub_cli_cmd"] = json!([py.to_string(), mock_cli.to_string_lossy().into_owned()]);
        let mut fb_agent = test_agent(
            fb_dir.clone(),
            fb_cfg,
            vec![json!({"role": "user", "content": "hi"})],
        );
        assert_eq!(fb_agent.run(), 0);
        fb_handle.join().unwrap();
        let evs = fs::read_to_string(fb_dir.join("events.jsonl")).unwrap();
        assert!(
            evs.contains("\"kind\":\"codex_direct_fallback\""),
            "events={evs}"
        );
        assert_eq!(fb_agent.msgs.last().unwrap()["content"], "cli_fb_done");
    }

    #[test]
    fn test_inferred_context_window_and_output_cap() {
        let defs = defaults_with(&|_| None);
        assert_eq!(defs["output_max_chars"], 32000);

        let tmp = TempDir::new("ctx-infer");
        let root = &tmp.0;
        let cases = [
            ("codex/gpt-6.3-astra", 1_050_000u64),
            ("gpt-5.4", 1_050_000),
            ("claude/claude-fable-5-2", 1_000_000),
            ("claude/claude-opus-5-5", 1_000_000),
            ("claude/claude-sonnet-5-5", 1_000_000),
            ("claude-sonnet-4-6", 1_000_000),
            ("agy/gemini-4-neon-medium", 1_048_576),
            ("gemini-2.5-pro", 1_048_576),
            ("deepseek/deepseek-v4.1-flash-1017", 1_000_000),
            ("opencode-go/deepseek-v4.1-flash", 1_000_000),
            ("opencode-go/deepseek-v4-pro", 1_000_000),
            ("opencode/deepseek-v4.1-flash-free", 200_000),
            ("opencode/deepseek-v4-flash-free", 200_000),
            ("deepseek/deepseek-chat", 200_000),
            ("", 200_000),
        ];
        for (model, expected) in cases {
            let cfg = load_config_env(root, None, &[("model".into(), model.into())], &|_| None);
            assert_eq!(cfg["context_window"], expected, "model={model}");
        }

        // Explicit CLI override and explicit config file override are preserved.
        let cli_ovr = load_config_env(
            root,
            None,
            &[
                ("model".into(), "codex/gpt-6.3-astra".into()),
                ("context_window".into(), "123456".into()),
            ],
            &|_| None,
        );
        assert_eq!(cli_ovr["context_window"], 123456);

        let cfg_dir = root.join(".nib");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("config.json"),
            r#"{"model":"claude/claude-fable-5-2","context_window":0}"#,
        )
        .unwrap();
        let file_ovr = load_config_env(root, None, &[], &|_| None);
        assert_eq!(file_ovr["context_window"], 0);

        // apply_model_choice refreshes inferred window when not explicitly overridden.
        let mut sw = defaults();
        sw["model"] = json!("claude/claude-opus-5-5");
        sw["context_window"] = json!(1_000_000);
        apply_model_choice(
            &mut sw,
            &DetectedModel {
                id: "codex/gpt-6.3-astra".into(),
                provider: "codex".into(),
                label: "GPT-6.3-astra".into(),
                api_base: None,
                api_key_env: None,
                api_format: None,
            },
        );
        assert_eq!(sw["context_window"], 1_050_000);
    }

    #[test]
    fn test_transcript_last_good_auto_revert_on_http_400() {
        let tmp = TempDir::new("revert-400");
        let root = &tmp.0;
        let dir = agents_dir(root).join("rev");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (base, rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({"choices": [{"finish_reason": "tool_calls", "message": {
                "role": "assistant", "content": "",
                "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"printf ok_step1\"}"}}]
            }}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}),
            ),
            (
                400,
                json!({"error": {"message": "invalid message sequence after external edit"}}),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "recovered_after_revert"}}], "usage": {"prompt_tokens": 12, "completion_tokens": 4}}),
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");

        // Turn 1 accepts [user] -> executes bash tool -> writes [user, assistant, tool] on disk; last_good holds [user] or accepted Turn 1 state.
        let mut ag = test_agent(
            dir.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "start"})],
        );
        // Run Turn 1 cleanly and pause via step_turns = 1 so we can simulate an external edit before Turn 2.
        ag.cfg["step_turns"] = json!(1);
        assert_eq!(ag.run(), 0);
        assert!(dir.join(LAST_GOOD_TRANSCRIPT).exists());

        // Inject syntactically valid but API-rejected edit into transcript.jsonl.
        fs::write(
            dir.join(TRANSCRIPT),
            transcript_to_jsonl(&[
                json!({"role": "user", "content": "start"}),
                json!({"role": "weird_bad_role", "content": "corrupted externally"}),
            ]),
        )
        .unwrap();

        let mut ag2 = open_agent(root, dir.clone(), false, cfg, None, false, false).unwrap();
        assert_eq!(ag2.run(), 0);
        handle.join().unwrap();

        let reqs: Vec<_> = rx.try_iter().collect();
        assert_eq!(reqs.len(), 3);
        let third_msgs = reqs[2].1["messages"].to_string();
        assert!(!third_msgs.contains("corrupted externally"));
        assert!(third_msgs.contains("[nib] reverted an external transcript.jsonl edit"));
        assert_eq!(
            ag2.msgs.last().unwrap()["content"],
            "recovered_after_revert"
        );
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(
            evs.contains("\"kind\":\"transcript_edit_reverted\""),
            "evs={evs}"
        );
    }

    #[test]
    fn test_transcript_and_last_good_append_in_place_across_turns() {
        let tmp = TempDir::new("append-inplace");
        let root = &tmp.0;
        let dir = agents_dir(root).join("app");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (base, _rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({"choices": [{"finish_reason": "tool_calls", "message": {
                "role": "assistant", "content": "",
                "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"printf step1\"}"}}]
            }}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "tool_calls", "message": {
                "role": "assistant", "content": "",
                "tool_calls": [{"id": "c2", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"printf step2\"}"}}]
            }}], "usage": {"prompt_tokens": 20, "completion_tokens": 5}}),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "all_done"}}], "usage": {"prompt_tokens": 30, "completion_tokens": 4}}),
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");

        let mut ag = test_agent(
            dir.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "start"})],
        );
        ag.cfg["step_turns"] = json!(1);
        assert_eq!(ag.run(), 0);

        let tpath = dir.join(TRANSCRIPT);
        let lgpath = dir.join(LAST_GOOD_TRANSCRIPT);
        #[cfg(unix)]
        let (t_ino1, lg_ino1) = {
            use std::os::unix::fs::MetadataExt;
            (
                fs::metadata(&tpath).unwrap().ino(),
                fs::metadata(&lgpath).unwrap().ino(),
            )
        };
        let t_len1 = fs::metadata(&tpath).unwrap().len();
        let lg_len1 = fs::metadata(&lgpath).unwrap().len();

        // Reopen agent (cold start) and execute 2 more turns (prefix-append + fast-path append).
        let mut ag2 = open_agent(root, dir.clone(), false, cfg, None, false, false).unwrap();
        assert_eq!(ag2.run(), 0);
        handle.join().unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(&tpath).unwrap().ino(),
                t_ino1,
                "transcript.jsonl should append in-place without full rewrite"
            );
            assert_eq!(
                fs::metadata(&lgpath).unwrap().ino(),
                lg_ino1,
                "transcript.last_good.jsonl should append in-place without full rewrite"
            );
        }
        assert!(fs::metadata(&tpath).unwrap().len() > t_len1);
        assert!(fs::metadata(&lgpath).unwrap().len() > lg_len1);

        let msgs = parse_transcript(&fs::read_to_string(&tpath).unwrap()).unwrap();
        assert_eq!(msgs.len(), 6);
        assert_eq!(msgs.last().unwrap()["content"], "all_done");
        let lg_msgs = parse_transcript(&fs::read_to_string(&lgpath).unwrap()).unwrap();
        assert_eq!(lg_msgs.len(), 5);
        assert_eq!(lg_msgs, msgs[..5]);
    }

    #[test]
    fn test_unit_tests_isolate_ambient_nib_session_env() {
        let tmp = TempDir::new("env-isolation");
        assert_eq!(find_state_dir(&tmp.0, &tmp.0), tmp.0.join(".nib"));
        assert!(!external_wake_scheduler_enabled());
        for key in [
            "NIB_STATE_DIR",
            "NIB_ROOT",
            "NIB_API_BASE",
            "NIB_MODEL",
            "NIB_AGENT",
            "NIB_WAKE_FIRE",
            "NIB_EXTERNAL_WAKE_SCHEDULER",
        ] {
            assert_eq!(
                runtime_env_var(key),
                None,
                "{key} must be isolated in unit tests"
            );
        }
        // The cross-box guard (#85) must also stay inert inside in-process unit tests: a real
        // box has SAILBOX_ID and /var/lib/nibtree/owners.json, which made cmd_task die() here.
        assert_eq!(local_box_id(), "");
        assert!(!allow_cross_box());
        assert_eq!(guard_env_var("SAILBOX_ID"), None);
    }

    #[test]
    fn test_transcript_last_good_rewrites_after_accepted_external_edit() {
        let tmp = TempDir::new("last-good-rewrite");
        let root = &tmp.0;
        let dir = agents_dir(root).join("rew");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (base, _rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({"choices": [{"finish_reason": "tool_calls", "message": {
                "role": "assistant", "content": "",
                "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"printf ok\"}"}}]
            }}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "accepted_edit"}}], "usage": {"prompt_tokens": 12, "completion_tokens": 4}}),
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("test-model");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");

        let mut ag = test_agent(
            dir.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "original_start"})],
        );
        ag.cfg["step_turns"] = json!(1);
        assert_eq!(ag.run(), 0);

        // Externally compact/rewrite transcript.jsonl so last_good is no longer a prefix.
        let edited = transcript_to_jsonl(&[json!({"role": "user", "content": "compacted_start"})]);
        fs::write(dir.join(TRANSCRIPT), &edited).unwrap();

        let mut ag2 = open_agent(root, dir.clone(), false, cfg, None, false, false).unwrap();
        assert_eq!(ag2.run(), 0);
        handle.join().unwrap();

        let lg_raw = fs::read_to_string(dir.join(LAST_GOOD_TRANSCRIPT)).unwrap();
        assert_eq!(lg_raw, edited);
        assert_eq!(ag2.msgs.last().unwrap()["content"], "accepted_edit");
    }

    #[test]
    fn test_anthropic_rolling_cache_breakpoints_cap() {
        let mut msgs = vec![json!({"role": "system", "content": "sys"})];
        for i in 0..10 {
            msgs.push(json!({"role": "user", "content": format!("turn {i} question")}));
            msgs.push(json!({"role": "assistant", "content": format!("turn {i} answer")}));
        }
        let req = openai_to_anthropic_req("claude-opus-5-5", 16384, &msgs, true, false);
        let mut bp_count = 0usize;
        if req["system"]
            .as_array()
            .is_some_and(|a| a.iter().any(|b| b.get("cache_control").is_some()))
        {
            bp_count += 1;
        }
        if req["tools"]
            .as_array()
            .is_some_and(|a| a.iter().any(|t| t.get("cache_control").is_some()))
        {
            bp_count += 1;
        }
        let mut marked_msg_indices = Vec::new();
        for (idx, m) in req["messages"].as_array().unwrap().iter().enumerate() {
            if let Some(parts) = m["content"].as_array() {
                let c = parts
                    .iter()
                    .filter(|p| p.get("cache_control").is_some())
                    .count();
                bp_count += c;
                if c > 0 {
                    marked_msg_indices.push(idx);
                }
            }
        }
        assert!(
            bp_count <= 4,
            "Anthropic 4-breakpoint cap exceeded: {bp_count}"
        );
        assert_eq!(bp_count, 4);
        assert_eq!(marked_msg_indices.len(), 2);
        // Last user message (index 18) and an earlier stride boundary user message must be cached.
        assert_eq!(*marked_msg_indices.last().unwrap(), 18);
        assert!(marked_msg_indices[0] < 18);
    }

    #[test]
    fn goal_marker_survives_stop_block_and_respects_ongoing() {
        let reply = |text: &str| {
            (
                200,
                json!({
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": text}}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 4}
                }),
            )
        };
        // 1. The marker is in a reply that gets stop-blocked (no wake line); the bare-footer retry still closes the goal.
        let tmp = TempDir::new("goal-marker-wake");
        let root = &tmp.0;
        let dir = agents_dir(root).join("gw");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        update_goal_state_in(
            root,
            &root.join(".nib"),
            "gw",
            Some(Some("Ship v3")),
            None,
            None,
            false,
        )
        .unwrap();
        let (base, _rx, handle) = spawn_mock_http(vec![
            reply("Shipped v3.\n<!-- GOAL_COMPLETE -->"),
            reply("next wake: none (reason: goal met)"),
        ]);
        let mut cfg = defaults();
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");
        let mut ag = test_agent(
            dir.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "go"})],
        );
        ag.cfg["require_wake_decision"] = json!(true);
        assert_eq!(ag.run(), 0);
        handle.join().unwrap();
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(evs.contains("wake_decision_required"), "evs={evs}");
        assert_eq!(read_meta(&dir)["goal_status"], "done");

        // 2. An ongoing north star ignores the marker.
        let dir2 = agents_dir(root).join("ns");
        fs::create_dir_all(dir2.join("inbox")).unwrap();
        fs::create_dir_all(dir2.join("out")).unwrap();
        update_goal_state_in(
            root,
            &root.join(".nib"),
            "ns",
            Some(Some("Reach 1M\n<!-- nib:ongoing -->")),
            None,
            None,
            false,
        )
        .unwrap();
        let (base2, _rx2, handle2) =
            spawn_mock_http(vec![reply("Hit a milestone.\n<!-- GOAL_COMPLETE -->")]);
        cfg["api_base"] = json!(base2);
        let mut ag2 = test_agent(
            dir2.clone(),
            cfg,
            vec![json!({"role": "user", "content": "go"})],
        );
        assert_eq!(ag2.run(), 0);
        handle2.join().unwrap();
        assert_eq!(read_meta(&dir2)["goal_status"], "active");
    }

    #[test]
    fn goal_complete_marker_marks_active_goal_done() {
        assert_eq!(
            goal_marker_update("all set\n<!-- GOAL_COMPLETE -->"),
            Some(GoalMarker::Complete)
        );
        assert_eq!(
            goal_marker_update("drop it\n  <!-- GOAL_CANCELLED -->  "),
            Some(GoalMarker::Cancelled)
        );
        assert_eq!(goal_marker_update("still working"), None);
        assert_eq!(
            goal_marker_update("quoting `<!-- GOAL_COMPLETE -->` mid-line"),
            None
        );

        let tmp = TempDir::new("goal-marker");
        let root = &tmp.0;
        let dir = agents_dir(root).join("gm");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        update_goal_state_in(
            root,
            &root.join(".nib"),
            "gm",
            Some(Some("Ship v2")),
            None,
            None,
            false,
        )
        .unwrap();

        let reply = |text: &str| {
            (
                200,
                json!({
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": text}}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 4}
                }),
            )
        };
        let (base, _rx, handle) = spawn_mock_http(vec![
            reply("not yet"),
            reply("Shipped v2.\n<!-- GOAL_COMPLETE -->"),
        ]);
        let mut cfg = defaults();
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");

        let mut ag = test_agent(
            dir.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "go"})],
        );
        assert_eq!(ag.run(), 0);
        assert_eq!(read_meta(&dir)["goal_status"], "active");

        let mut ag2 = open_agent(root, dir.clone(), false, cfg, None, false, false).unwrap();
        ag2.push_msg(json!({"role": "user", "content": "finish"}));
        assert_eq!(ag2.run(), 0);
        handle.join().unwrap();
        let meta = read_meta(&dir);
        assert_eq!(meta["goal_status"], "done");
        assert_eq!(meta["goal"], "Ship v2");
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(evs.contains("\"goal_marker\""), "evs={evs}");
    }

    #[test]
    fn model_served_from_http_response() {
        let tmp = TempDir::new("model-served");
        let root = &tmp.0;
        let dir = agents_dir(root).join("served");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let (base, _rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "model": "actual-served-v2",
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "done"}}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 4}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "done2"}}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 4}
                }),
            ),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("requested-v1");
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("openai");

        let mut ag = test_agent(
            dir.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "hi"})],
        );
        assert_eq!(ag.run(), 0);
        let meta1 = read_meta(&dir);
        assert_eq!(meta1["model"], "requested-v1");
        assert_eq!(meta1["model_served"], "actual-served-v2");
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(
            evs.contains("\"model_served\":\"actual-served-v2\""),
            "evs={evs}"
        );

        // Second turn has no HTTP "model" field -> model_served resets cleanly to null (no fallback).
        let mut ag2 = open_agent(root, dir.clone(), false, cfg, None, false, false).unwrap();
        ag2.push_msg(json!({"role": "user", "content": "again"}));
        assert_eq!(ag2.run(), 0);
        handle.join().unwrap();
        let meta2 = read_meta(&dir);
        assert_eq!(meta2["model_served"], Value::Null);

        // Verify SSE / Anthropic / Responses parsers preserve HTTP "model".
        let anth = anthropic_to_openai_resp(&json!({
            "model": "claude-actual-1",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "ok"}],
            "usage": {"input_tokens": 5, "output_tokens": 2}
        }));
        assert_eq!(anth["model"], "claude-actual-1");

        let oai_sse = "data: {\"model\":\"sse-served-1\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n";
        let (ov, _) = parse_openai_sse(
            io::Cursor::new(oai_sse.as_bytes()),
            &|| false,
            |_| {},
            |_| {},
        )
        .unwrap();
        assert_eq!(ov["model"], "sse-served-1");

        let anth_sse = "data: {\"type\":\"message_start\",\"message\":{\"model\":\"anth-sse-1\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\ndata: {\"type\":\"message_stop\"}\n\n";
        let (av, _) = parse_anthropic_sse(
            io::Cursor::new(anth_sse.as_bytes()),
            &|| false,
            |_| {},
            |_| {},
        )
        .unwrap();
        assert_eq!(av["model"], "anth-sse-1");

        let resp_sse = "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"codex-sse-1\",\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}],\"usage\":{\"input_tokens\":5,\"output_tokens\":2}}}\n\n";
        let (rv, _) = parse_responses_sse(
            io::Cursor::new(resp_sse.as_bytes()),
            &|| false,
            |_| {},
            |_| {},
        )
        .unwrap();
        assert_eq!(rv["model"], "codex-sse-1");
    }

    #[test]
    fn test_cli_schema_descriptions_and_extract_unstructured() {
        for raw in [BASH_TOOL_SCHEMA_JSON, CODEX_BASH_TOOL_SCHEMA_JSON] {
            let s: Value = serde_json::from_str(raw).unwrap();
            assert!(s["properties"]["content"]["description"]
                .as_str()
                .is_some_and(|d| d.contains("Never put a bash")));
            assert!(s["properties"]["tool_calls"]["description"]
                .as_str()
                .is_some_and(|d| d.contains("Shell commands")));
            assert!(
                s["properties"]["tool_calls"]["items"]["properties"]["command"]["description"]
                    .as_str()
                    .is_some()
            );
        }
        assert!(AGY_BRIDGE_AGENT_MD.contains("tool_calls"));

        // Non-JSON text when !no_tools must NOT silently become finish_reason="stop".
        let unstr = normalize_cli_output(None, "python3 -c \"print(1)\"", false, Value::Null);
        assert_eq!(unstr["choices"][0]["finish_reason"], "unstructured");
        assert_eq!(
            unstr["choices"][0]["message"]["content"],
            "python3 -c \"print(1)\""
        );

        // Non-JSON text when no_tools=true stays finish_reason="stop".
        let plain = normalize_cli_output(None, "python3 -c \"print(1)\"", true, Value::Null);
        assert_eq!(plain["choices"][0]["finish_reason"], "stop");

        // Embedded JSON after stray text recovers tool_calls directly.
        let mixed = "python3 -c \"print(1)\"\n{\"content\":\"\",\"tool_calls\":[{\"name\":\"bash\",\"command\":\"echo recovered\"}]}\n";
        let rec = normalize_cli_output(None, mixed, false, Value::Null);
        assert_eq!(rec["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(rec["choices"][0]["message"]["content"], "");
        assert!(
            rec["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap()
                .contains("echo recovered")
        );
    }

    #[test]
    fn test_subscription_cli_view_image_schema_staging_and_backends() {
        // 1. Schemas expose both bash and view_image (strict nullable on Codex, optional on Claude/Agy).
        let codex_s: Value = serde_json::from_str(CODEX_BASH_TOOL_SCHEMA_JSON).unwrap();
        assert_strict_schema(&codex_s);
        assert_eq!(
            codex_s["properties"]["tool_calls"]["items"]["properties"]["name"]["enum"],
            json!(["bash", "view_image"])
        );
        assert_eq!(
            codex_s["properties"]["tool_calls"]["items"]["properties"]["path"]["type"],
            json!(["string", "null"])
        );
        let std_s: Value = serde_json::from_str(BASH_TOOL_SCHEMA_JSON).unwrap();
        assert_eq!(
            std_s["properties"]["tool_calls"]["items"]["properties"]["name"]["enum"],
            json!(["bash", "view_image"])
        );

        // 2. normalize_cli_output parses flat view_image calls cleanly (ignoring null bash fields).
        let structured = json!({
            "content": "",
            "tool_calls": [
                {"name": "view_image", "command": null, "timeout_s": null, "background": null, "path": "/tmp/screen.png"}
            ]
        });
        let norm = normalize_cli_output(Some(&structured), "", false, Value::Null);
        assert_eq!(norm["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(
            norm["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "view_image"
        );
        assert_eq!(
            norm["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"/tmp/screen.png\"}"
        );

        // 3. Base64 decode & data URL parsing round-trip.
        let sample_png = b"\x89PNG\r\n\x1a\nfake";
        let b64 = "iVBORw0KGgpmYWtl";
        let data_url = format!("data:image/png;base64,{b64}");
        let (mime, ext, raw_b64) = parse_image_data_url(&data_url).unwrap();
        assert_eq!((mime, ext, raw_b64), ("image/png", "png", b64));
        assert_eq!(decode_base64(b64).unwrap(), sample_png);

        // 4. AGY deny settings keep allowNonWorkspaceAccess=false while permitting workspace-scoped read_file.
        let agy_cfg: Value = serde_json::from_str(AGY_DENY_SETTINGS_JSON).unwrap();
        assert_eq!(agy_cfg["toolPermission"], json!("request-review"));
        assert_eq!(agy_cfg["allowNonWorkspaceAccess"], json!(false));
        let denies: Vec<&str> = agy_cfg["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(!denies.contains(&"read_file(*)"));
        assert!(denies.contains(&"command(*)"));
        assert!(AGY_BRIDGE_AGENT_MD.contains("- read_file"));
        assert!(AGY_BRIDGE_AGENT_MD.contains("view_image"));

        // 5. End-to-end mock CLI verification across Agy, Codex, and Claude with image_url message.
        let py = test_python();
        let tmp = TempDir::new("sub-cli-view-image");
        let root = &tmp.0;
        let dir = agents_dir(root).join("worker");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let img_msg = json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "[nib] image(s) from view_image:"},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{b64}")}}
            ]
        });

        // 5a. Agy: stages PNG inside agy-ws/images/ and injects staged-image path in stream-json prompt.
        let agy_log = root.join("agy_img.json");
        let agy_mock = root.join("mock_agy.py");
        fs::write(
            &agy_mock,
            format!(
                r#"import json, os, sys
raw = sys.stdin.readline()
obj = json.loads(raw.strip())
content = obj["message"]["content"]
open({:?}, "w").write(json.dumps({{"cwd": os.getcwd(), "content": content}}))
print(json.dumps({{"event": "result", "result": {{"conversation_id": "agy-img-1", "status": "SUCCESS", "response": json.dumps({{"content": "red", "tool_calls": []}}), "usage": {{"input_tokens": 10, "output_tokens": 2}}}}}}))
"#,
                agy_log.to_string_lossy()
            ),
        )
        .unwrap();
        let mut agy_agent = test_agent(dir.clone(), defaults(), vec![img_msg.clone()]);
        agy_agent.work_dir = Some(root.clone());
        let (agy_resp, _) = agy_agent
            .call_subscription_cli_with(
                SubBackend::Agy,
                "gemini-4-neon",
                Some(&[py.to_string(), agy_mock.to_string_lossy().into_owned()]),
            )
            .unwrap();
        assert_eq!(agy_resp["choices"][0]["message"]["content"], "red");
        let agy_rec: Value = serde_json::from_str(&fs::read_to_string(&agy_log).unwrap()).unwrap();
        let agy_content = agy_rec["content"].as_str().unwrap();
        assert!(
            agy_content.contains("[nib] staged image (call read_file on this path to view it):")
        );
        let staged_path_str = agy_content
            .lines()
            .find_map(|l| {
                l.split("[nib] staged image (call read_file on this path to view it): ")
                    .nth(1)
            })
            .unwrap()
            .trim();
        let staged_path = PathBuf::from(staged_path_str);
        assert!(staged_path.starts_with(dir.join("agy-ws").join("images")));
        assert_eq!(fs::read(&staged_path).unwrap(), sample_png);

        // 5b. Codex: passes -i <staged_png> with decoded bytes, and cleans up temp image dir after exit.
        let codex_log = root.join("codex_img.json");
        let codex_mock = root.join("mock_codex.py");
        fs::write(
            &codex_mock,
            format!(
                r#"import json, pathlib, sys
argv = sys.argv[1:]
img_path = argv[argv.index("-i") + 1] if "-i" in argv else ""
img_bytes = list(pathlib.Path(img_path).read_bytes()) if img_path and pathlib.Path(img_path).exists() else []
open({:?}, "w").write(json.dumps({{"argv": argv, "img_path": img_path, "img_bytes": img_bytes}}))
print(json.dumps({{"type": "thread.started", "thread_id": "cx-img-1"}}))
print(json.dumps({{"type": "item.completed", "item": {{"type": "agent_message", "text": json.dumps({{"content": "red", "tool_calls": []}})}}}}))
print(json.dumps({{"type": "turn.completed", "usage": {{"input_tokens": 10, "cached_input_tokens": 0, "output_tokens": 2}}}}))
"#,
                codex_log.to_string_lossy()
            ),
        )
        .unwrap();
        let mut codex_agent = test_agent(dir.clone(), defaults(), vec![img_msg.clone()]);
        codex_agent.work_dir = Some(root.clone());
        let (codex_resp, _) = codex_agent
            .call_subscription_cli_with(
                SubBackend::Codex,
                "gpt-6.3-astra",
                Some(&[py.to_string(), codex_mock.to_string_lossy().into_owned()]),
            )
            .unwrap();
        assert_eq!(codex_resp["choices"][0]["message"]["content"], "red");
        let codex_rec: Value =
            serde_json::from_str(&fs::read_to_string(&codex_log).unwrap()).unwrap();
        let codex_img_path = PathBuf::from(codex_rec["img_path"].as_str().unwrap());
        let got_bytes: Vec<u8> = codex_rec["img_bytes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u8)
            .collect();
        assert_eq!(got_bytes, sample_png);
        assert!(
            !codex_img_path.exists(),
            "codex temp staged image should be cleaned up"
        );

        // 5c. Claude: switches to stream-json multimodal user block and parses NDJSON result line.
        let claude_log = root.join("claude_img.json");
        let claude_mock = root.join("mock_claude.py");
        fs::write(
            &claude_mock,
            format!(
                r#"import json, sys
raw = sys.stdin.read()
open({:?}, "w").write(json.dumps({{"argv": sys.argv[1:], "stdin": raw}}))
print(json.dumps({{"type": "system", "subtype": "init", "session_id": "cl-img-1"}}))
print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "session_id": "cl-img-1", "structured_output": {{"content": "red", "tool_calls": []}}, "result": "", "usage": {{"input_tokens": 12, "output_tokens": 3}}}}))
"#,
                claude_log.to_string_lossy()
            ),
        )
        .unwrap();
        let mut claude_agent = test_agent(dir.clone(), defaults(), vec![img_msg]);
        claude_agent.work_dir = Some(root.clone());
        let (claude_resp, _) = claude_agent
            .call_subscription_cli_with(
                SubBackend::Claude,
                "claude-sonnet-5-5",
                Some(&[py.to_string(), claude_mock.to_string_lossy().into_owned()]),
            )
            .unwrap();
        assert_eq!(claude_resp["choices"][0]["message"]["content"], "red");
        let claude_rec: Value =
            serde_json::from_str(&fs::read_to_string(&claude_log).unwrap()).unwrap();
        let claude_argv: Vec<&str> = claude_rec["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(claude_argv.contains(&"--input-format"));
        assert!(claude_argv.contains(&"stream-json"));
        let claude_in: Value =
            serde_json::from_str(claude_rec["stdin"].as_str().unwrap().trim()).unwrap();
        let blocks = claude_in["message"]["content"].as_array().unwrap();
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["source"]["media_type"], "image/png");
        assert_eq!(blocks[1]["source"]["data"], b64);
    }

    #[test]
    fn test_looks_like_unrun_command() {
        assert!(looks_like_unrun_command(
            "python3 -c \"\nimport numpy as np\nprint(1)\n\""
        ));
        assert!(looks_like_unrun_command(
            "python3 - << 'EOF'\nfrom PIL import Image\nEOF\n"
        ));
        assert!(looks_like_unrun_command(
            "cat << 'EOF' > /tmp/x.py\nprint(1)\nEOF"
        ));
        assert!(looks_like_unrun_command(
            "#!/usr/bin/env bash\nset -e\necho hi"
        ));
        assert!(looks_like_unrun_command(
            "```bash\npython3 /app/solve.py\n```"
        ));

        assert!(!looks_like_unrun_command(""));
        assert!(!looks_like_unrun_command(
            "Completed the task and wrote `/app/score.musicxml`."
        ));
        assert!(!looks_like_unrun_command(
            "Run the script with:\n```bash\npython3 /app/solve.py\n```"
        ));
        assert!(!looks_like_unrun_command(
            "Fixed the bug in `python3 -c` handling and verified tests."
        ));
    }

    #[test]
    fn test_agent_recovers_from_unstructured_and_unrun_command() {
        let tmp = TempDir::new("recover-unrun");
        let root = tmp.0.clone();
        let dir = root.join(".nib/agents/a1");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        // 1) Unstructured reply -> nudged -> raw python3 command in content -> nudged once -> bash runs -> done.
        let (base, req_rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({"choices": [{"finish_reason": "unstructured", "message": {"role": "assistant", "content": "raw non-json text"}}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "python3 -c \"print(42)\""}}], "usage": {"prompt_tokens": 20, "completion_tokens": 6}}),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo recovered_42\"}"}}]}}], "usage": {"prompt_tokens": 30, "completion_tokens": 8}}),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "All done: recovered_42."}}], "usage": {"prompt_tokens": 40, "completion_tokens": 5}}),
            ),
        ]);
        let mut cfg = defaults();
        cfg["api_base"] = json!(base);
        cfg["api_key"] = json!("test-key");
        let mut ag = test_agent(
            dir.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "solve"})],
        );
        assert_eq!(ag.run(), 0);
        handle.join().unwrap();
        let reqs: Vec<_> = req_rx.try_iter().collect();
        assert_eq!(reqs.len(), 4);
        assert_eq!(
            ag.msgs.last().unwrap()["content"],
            "All done: recovered_42."
        );
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(evs.contains("\"kind\":\"unstructured_reply\""));
        assert!(evs.contains("\"kind\":\"unrun_command\""));
        assert!(ag
            .msgs
            .iter()
            .any(|m| m["role"] == "tool"
                && m["content"].as_str().unwrap_or("").contains("recovered_42")));

        // 2) Legitimate command-only final answer: nudged at most once, then stops cleanly without looping.
        let dir2 = root.join(".nib/agents/a2");
        fs::create_dir_all(dir2.join("inbox")).unwrap();
        fs::create_dir_all(dir2.join("out")).unwrap();
        let (base2, req_rx2, handle2) = spawn_mock_http(vec![
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "python3 -c \"print(1)\""}}], "usage": {"prompt_tokens": 10, "completion_tokens": 5}}),
            ),
            (
                200,
                json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": "python3 -c \"print(1)\""}}], "usage": {"prompt_tokens": 20, "completion_tokens": 5}}),
            ),
        ]);
        cfg["api_base"] = json!(base2);
        let mut ag2 = test_agent(
            dir2,
            cfg,
            vec![json!({"role": "user", "content": "print a python one-liner"})],
        );
        assert_eq!(ag2.run(), 0);
        handle2.join().unwrap();
        assert_eq!(req_rx2.try_iter().count(), 2);
        assert_eq!(
            ag2.msgs.last().unwrap()["content"],
            "python3 -c \"print(1)\""
        );
    }

    #[test]
    fn test_nib_state_dir_isolates_state_and_preserves_workspace_root() {
        let tmp = TempDir::new("state-dir");
        let launch_cwd = tmp.0.join("launch");
        let root = tmp.0.join("workspace");
        let state_dir = tmp.0.join("ext_state");
        fs::create_dir_all(&launch_cwd).unwrap();
        fs::create_dir_all(&root).unwrap();

        assert_eq!(
            find_state_dir_with(&root, &launch_cwd, &|_| None),
            root.join(".nib")
        );
        assert_eq!(
            find_state_dir_with(&root, &launch_cwd, &|k| (k == "NIB_STATE_DIR")
                .then(|| state_dir.to_string_lossy().into_owned())),
            state_dir
        );
        assert_eq!(
            find_state_dir_with(&root, &launch_cwd, &|k| (k == "NIB_STATE_DIR")
                .then(|| "rel_state".into())),
            launch_cwd.join("rel_state")
        );

        write_nib_agents_md_in(&state_dir);
        assert!(state_dir.join("AGENTS.md").is_file());
        assert!(!root.join(".nib").exists());

        // load_config_env_in loads state_dir/config.json overriding root/.nib/config.json.
        let cfg_ws = tmp.0.join("cfg_ws");
        let cfg_state = tmp.0.join("cfg_state");
        fs::create_dir_all(cfg_ws.join(".nib")).unwrap();
        fs::create_dir_all(&cfg_state).unwrap();
        fs::write(
            cfg_ws.join(".nib/config.json"),
            r#"{"model":"ws-model","timeout_s":30}"#,
        )
        .unwrap();
        fs::write(cfg_state.join("config.json"), r#"{"model":"state-model"}"#).unwrap();
        let loaded = load_config_env_in(&cfg_ws, &cfg_state, None, &[], &|_| None);
        assert_eq!(loaded["model"], "state-model");
        assert_eq!(loaded["timeout_s"], 30);

        fs::write(root.join("AGENTS.md"), "WS_RULE_MARKER").unwrap();
        fs::write(state_dir.join("AGENTS.md"), "STATE_RULE_MARKER").unwrap();
        let dir = agents_dir_in(&state_dir).join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();

        let mut cfg = defaults();
        cfg["model"] = json!("gpt-6.2-astra");
        cfg["skills"] = json!("off");
        let mut ag = open_agent_with_state(
            &root,
            &state_dir,
            dir.clone(),
            true,
            cfg,
            None,
            false,
            false,
        )
        .unwrap();
        let (instr, dev_ctx) = ag.system_message_parts();
        assert!(
            instr.contains(&state_dir.to_string_lossy().into_owned()),
            "instr={instr}"
        );
        assert!(dev_ctx.contains("WS_RULE_MARKER"), "dev={dev_ctx}");
        assert!(dev_ctx.contains("STATE_RULE_MARKER"), "dev={dev_ctx}");
        assert!(
            dev_ctx.contains(&format!("Working directory: {}", root.display())),
            "dev={dev_ctx}"
        );
        assert!(!dev_ctx.contains(&format!("Working directory: {}", state_dir.display())));

        ag.push_msg(json!({"role": "user", "content": "hello"}));
        assert!(ag.save("running", None));
        assert!(dir.join(TRANSCRIPT).is_file());
        assert!(dir.join("meta.json").is_file());
        let reg = state_dir.join("agents.jsonl");
        assert!(reg.is_file());
        let reg_entry = registry_entry(&reg, "main").unwrap();
        assert_eq!(
            reg_entry["meter"],
            dir.join("meta.json").to_string_lossy().as_ref()
        );
        assert!(
            !root.join(".nib").exists(),
            "external NIB_STATE_DIR must not create root/.nib"
        );
    }

    #[test]
    fn test_bash_and_transcript_survive_workspace_wipe() {
        let tmp = TempDir::new("wipe-resilience");
        let ws = tmp.0.join("ws");
        let ext_state = tmp.0.join("ext_state");
        fs::create_dir_all(&ws).unwrap();
        let ext_dir = agents_dir_in(&ext_state).join("main");
        fs::create_dir_all(ext_dir.join("inbox")).unwrap();
        fs::create_dir_all(ext_dir.join("out")).unwrap();

        let mut cfg = defaults();
        cfg["model"] = json!("gpt-6.2-astra");
        cfg["skills"] = json!("off");
        #[cfg(unix)]
        {
            let mut ag_ext = open_agent_with_state(
                &ws,
                &ext_state,
                ext_dir.clone(),
                true,
                cfg.clone(),
                None,
                false,
                false,
            )
            .unwrap();
            ag_ext.turn = 1;
            let ws_q = ws.to_string_lossy().replace('\'', "'\\''");
            let out1 = ag_ext.bash(&json!({"command": format!("rm -rf '{ws_q}' && mkdir -p '{ws_q}' && echo recreated > '{ws_q}/ok.txt'")}));
            assert!(!out1.contains("[exit "), "out1={out1}");
            let out2 = ag_ext.bash(&json!({"command": "pwd && cat ok.txt"}));
            let ws_canon = fs::canonicalize(&ws).unwrap_or_else(|_| ws.clone());
            assert!(
                out2.contains(&ws.to_string_lossy().into_owned())
                    || out2.contains(&ws_canon.to_string_lossy().into_owned()),
                "out2={out2}"
            );
            assert!(out2.contains("recreated"), "out2={out2}");
            assert!(!ws.join(".nib").exists());
        }
        #[cfg(not(unix))]
        let _ = (&ws, &ext_state, &ext_dir);

        // In-workspace state defense-in-depth: wiped dir recovers on save(), while corrupt/empty existing file fails.
        let in_ws_root = tmp.0.join("in_ws");
        fs::create_dir_all(&in_ws_root).unwrap();
        let in_dir = agents_dir(&in_ws_root).join("main");
        fs::create_dir_all(in_dir.join("inbox")).unwrap();
        fs::create_dir_all(in_dir.join("out")).unwrap();
        let mut ag_in =
            open_agent(&in_ws_root, in_dir.clone(), true, cfg, None, false, false).unwrap();
        ag_in.push_msg(json!({"role": "user", "content": "step 1"}));
        assert!(ag_in.save("running", None));
        assert!(in_dir.join(TRANSCRIPT).is_file());

        fs::remove_dir_all(&in_dir).unwrap();
        assert!(!in_dir.exists());
        ag_in.push_msg(json!({"role": "assistant", "content": "step 2"}));
        assert!(ag_in.save("running", None));
        assert!(in_dir.join(TRANSCRIPT).is_file());
        assert!(in_dir.join("meta.json").is_file());
        assert!(in_dir.join("inbox").is_dir());
        assert!(in_dir.join("out").is_dir());
        let evs = fs::read_to_string(in_dir.join("events.jsonl")).unwrap();
        assert!(
            evs.contains("\"kind\":\"transcript_restored\""),
            "evs={evs}"
        );
        let restored =
            parse_transcript(&fs::read_to_string(in_dir.join(TRANSCRIPT)).unwrap()).unwrap();
        assert_eq!(restored.len(), 2);

        fs::write(in_dir.join(TRANSCRIPT), "{bad").unwrap();
        assert!(!ag_in.save("running", None));
        assert_eq!(read_meta(&in_dir)["reason"], "invalid_transcript");

        fs::write(in_dir.join(TRANSCRIPT), "").unwrap();
        assert!(!ag_in.save("running", None));
        assert_eq!(read_meta(&in_dir)["reason"], "invalid_transcript");
    }
    #[test]
    fn test_nul_byte_sanitization_tool_output_and_transcript() {
        let p = Path::new("/tmp/out.log");
        let short = format_truncated_tool_output(b"hello\0world\0!", 100, p);
        assert_eq!(short, "helloworld!");
        assert!(!short.contains('\0'));

        let padded = format_truncated_tool_output(&[b'x', 0, 0, 0, 0, 0, 0, b'y'], 4, p);
        assert!(padded.starts_with("xy"));
        assert!(padded.contains("[full output: /tmp/out.log (2/8 bytes shown)]"));
        assert!(!padded.contains('\0'));

        let mut msgs = vec![
            json!({"role": "system", "content": "sys\0rule"}),
            json!({"role": "user", "content": [{"type": "text", "text": "hi\0there"}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}]}),
            json!({"role": "assistant", "content": "ok\0call", "reasoning_content": "think\0step", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo a\0b\"}"}}]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": "bin\0out\0end"}),
        ];
        canonicalize_transcript_msgs_with(&mut msgs, true);
        assert_eq!(msgs[0]["content"], "sysrule");
        assert_eq!(msgs[1]["content"][0]["text"], "hithere");
        assert_eq!(msgs[2]["content"], "okcall");
        assert_eq!(msgs[2]["reasoning_content"], "thinkstep");
        assert_eq!(
            msgs[2]["tool_calls"][0]["function"]["arguments"],
            "{\"command\":\"echo ab\"}"
        );
        assert_eq!(msgs[3]["content"], "binoutend");
        assert!(!serde_json::to_string(&msgs).unwrap().contains("\\u0000"));
    }

    #[test]
    fn test_wake_time_duration_and_footer_parsing() {
        // ISO-8601 / RFC3339 parsing & formatting
        let ms_min = parse_iso8601_utc_ms("2026-12-14T17:05Z").unwrap();
        let ms_sec = parse_iso8601_utc_ms("2026-12-14T17:05:00Z").unwrap();
        assert_eq!(ms_min, ms_sec);
        assert_eq!(format_iso_utc(ms_min, false), "2026-12-14T17:05Z");
        assert_eq!(format_iso_utc(ms_min, true), "2026-12-14T17:05:00Z");

        // Offsets convert to UTC accurately
        let ms_off_pos = parse_iso8601_utc_ms("2026-12-14T22:35:00+05:30").unwrap();
        let ms_off_neg = parse_iso8601_utc_ms("2026-12-14T09:05:00-08:00").unwrap();
        let ms_off_compact = parse_iso8601_utc_ms("2026-12-14T09:05:00-0800").unwrap();
        assert_eq!(ms_off_pos, ms_min);
        assert_eq!(ms_off_neg, ms_min);
        assert_eq!(ms_off_compact, ms_min);

        // Fractional seconds & leap year handling
        let ms_frac = parse_iso8601_utc_ms("2028-02-29T00:00:01.25Z").unwrap();
        assert_eq!(ms_frac % 1000, 250);
        assert!(parse_iso8601_utc_ms("2026-02-29T00:00:00Z").is_err());
        assert!(parse_iso8601_utc_ms("2026-12-14T17:05").is_err());

        // format_wake_line: includes seconds if <2m away, omits seconds if >=2m away
        let w = WakeState {
            wake_at: format_iso_utc(ms_min + 30_000, true),
            wake_at_ms: ms_min + 30_000,
            reason: Some("check CI".into()),
            set_at_ms: ms_min,
            token: "tok".into(),
            timer_pid: None,
        };
        assert_eq!(
            format_wake_line(&w, ms_min),
            "next wake: 2026-12-14T17:05:30Z (reason: check CI)"
        );
        assert_eq!(
            format_wake_line(&w, ms_min - 180_000),
            "next wake: 2026-12-14T17:05Z (reason: check CI)"
        );

        // Duration parsing
        assert_eq!(parse_duration_ms("30s").unwrap(), 30_000);
        assert_eq!(parse_duration_ms("15m").unwrap(), 900_000);
        assert_eq!(parse_duration_ms("1h30m").unwrap(), 5_400_000);
        assert_eq!(parse_duration_ms("1h30m15s").unwrap(), 5_415_000);
        assert_eq!(parse_duration_ms("500ms").unwrap(), 500);
        assert_eq!(parse_duration_ms("2d").unwrap(), 2 * 86_400_000);
        assert!(parse_duration_ms("0s").is_err());
        assert!(parse_duration_ms("15").is_err());
        assert!(parse_duration_ms("").is_err());

        // Implicit footer parsing
        let (t1, r1) = parse_wake_footer(
            "All set.\n\nnext wake: 2026-12-14T17:05Z (reason: check deploy)\n\n",
        )
        .unwrap();
        assert_eq!(t1, ms_min);
        assert_eq!(r1.as_deref(), Some("check deploy"));

        let (t2, r2) = parse_wake_footer("Done.\nNEXT   WAKE:   2026-12-14T17:05:00Z").unwrap();
        assert_eq!(t2, ms_min);
        assert!(r2.is_none());

        let (t3, r3) = parse_wake_footer(
            "Done.\nNext Wake: 2026-12-14T09:05:00-08:00 (REASON: wait for PR (ci))",
        )
        .unwrap();
        assert_eq!(t3, ms_min);
        assert_eq!(r3.as_deref(), Some("wait for PR (ci)"));

        // Non-final line must NOT match
        assert!(parse_wake_footer("next wake: 2026-12-14T17:05Z\nActually never mind.").is_none());
        // Malformed parenthetical must NOT match
        assert_eq!(
            parse_wake_footer("next wake: 2026-12-14T17:05Z (short reason)"),
            Some((
                parse_iso8601_utc_ms("2026-12-14T17:05Z").unwrap(),
                Some("short reason".into())
            ))
        );
        assert!(parse_wake_footer("next wake: 2026-12-14T17:05Z (unclosed").is_none());
    }

    #[test]
    fn test_wake_primitive_cli_state_repl_and_acp() {
        let tmp = TempDir::new("wake-primitive");
        let root = &tmp.0;
        let reg = root.join(".nib/agents.jsonl");
        let dir = agents_dir(root).join("worker");

        // 1. CLI --in + --reason + --no-timer writes wake.json, meta.json, agents.jsonl
        assert_eq!(
            cmd_wake(
                root,
                &[
                    "-n".into(),
                    "worker".into(),
                    "--in".into(),
                    "15m".into(),
                    "--reason".into(),
                    "check benchmark".into(),
                    "--no-timer".into(),
                ],
                None,
            ),
            0
        );
        let w1 = read_wake_state(&dir).expect("wake.json written");
        assert_eq!(w1.reason.as_deref(), Some("check benchmark"));
        assert!(w1.wake_at_ms > now_ms() as u64);
        assert!(!w1.token.is_empty());
        assert!(w1.timer_pid.is_none());
        let raw_w: Value =
            serde_json::from_str(&fs::read_to_string(dir.join(WAKE_FILE)).unwrap()).unwrap();
        assert_eq!(raw_w["wake_at"], w1.wake_at);
        assert_eq!(raw_w["wake_at_ms"], w1.wake_at_ms);
        assert_eq!(raw_w["reason"], "check benchmark");
        assert!(raw_w["set_at_ms"].as_u64().unwrap() > 0);
        assert_eq!(raw_w["token"], w1.token);
        assert!(raw_w["timer_pid"].is_null());

        let meta = read_meta(&dir);
        assert_eq!(meta["next_wake_at"], w1.wake_at);
        assert_eq!(meta["next_wake_at_ms"], w1.wake_at_ms);
        assert_eq!(meta["next_wake_reason"], "check benchmark");
        let re = registry_entry(&reg, "worker").unwrap();
        assert_eq!(re["next_wake_at"], w1.wake_at);
        assert_eq!(re["next_wake_at_ms"], w1.wake_at_ms);
        assert_eq!(re["next_wake_reason"], "check benchmark");

        // 2. Updating goal preserves wake fields in meta.json & agents.jsonl
        assert_eq!(
            cmd_goal(
                root,
                &["-n".into(), "worker".into(), "Finish release".into()],
                None
            ),
            0
        );
        assert_eq!(read_meta(&dir)["next_wake_at"], w1.wake_at);
        assert_eq!(
            registry_entry(&reg, "worker").unwrap()["next_wake_reason"],
            "check benchmark"
        );

        // 3. CLI --at with positional reason replaces wake and generates new token
        let future_iso = format_iso_utc((now_ms() as u64) + 3_600_000, true);
        assert_eq!(
            cmd_wake(
                root,
                &[
                    "-n".into(),
                    "worker".into(),
                    "--at".into(),
                    future_iso.clone(),
                    "--no-timer".into(),
                    "hourly".into(),
                    "sweep".into(),
                ],
                None,
            ),
            0
        );
        let w2 = read_wake_state(&dir).unwrap();
        assert_eq!(w2.wake_at, future_iso);
        assert_eq!(w2.reason.as_deref(), Some("hourly sweep"));
        assert_ne!(w2.token, w1.token);

        // 4. CLI --clear removes wake.json and clears meta.json + agents.jsonl
        assert_eq!(
            cmd_wake(
                root,
                &["-n".into(), "worker".into(), "--clear".into()],
                None
            ),
            0
        );
        assert!(!dir.join(WAKE_FILE).exists());
        assert!(read_meta(&dir)["next_wake_at"].is_null());
        assert!(read_meta(&dir)["next_wake_at_ms"].is_null());
        assert!(read_meta(&dir)["next_wake_reason"].is_null());
        let re_cleared = registry_entry(&reg, "worker").unwrap();
        assert!(re_cleared["next_wake_at"].is_null());
        assert!(re_cleared["next_wake_at_ms"].is_null());
        assert!(re_cleared["next_wake_reason"].is_null());

        // 5. REPL /wake arm & /wake clear
        let mut ag = test_agent(dir.clone(), defaults(), vec![]);
        ag.root = root.to_path_buf();
        ag.state_dir = root.join(".nib");
        ag.registry = reg.clone();
        assert!(matches!(
            handle_slash(&mut ag, root, "/wake 20m check logs"),
            SlashAction::Continue
        ));
        assert!(ag.next_wake_at.is_some());
        assert_eq!(ag.next_wake_reason.as_deref(), Some("check logs"));
        assert_eq!(
            read_wake_state(&dir).unwrap().reason.as_deref(),
            Some("check logs")
        );
        assert!(matches!(
            handle_slash(&mut ag, root, "/wake clear"),
            SlashAction::Continue
        ));
        assert!(ag.next_wake_at.is_none());
        assert!(read_wake_state(&dir).is_none());

        // 6. ACP: initialize capability, nib/wake_set, nib/wake_get, nib/goal_get, wake_update,
        //    session/prompt cancels pending wake on external message, and isSelfWake preserves future wake.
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
        let (base, _req_rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "Handled external message."}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 20, "completion_tokens": 5}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "Self wake acknowledged."}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 20, "completion_tokens": 5}
                }),
            ),
        ]);
        fs::create_dir_all(root.join(".nib")).unwrap();
        fs::write(
            root.join(".nib/config.json"),
            json!({"api_base": base, "api_key": "k", "model": "mock-m", "api_format": "openai", "require_wake_decision": false}).to_string(),
        )
        .unwrap();

        let cwd_s = root.to_string_lossy().to_string();
        let acp_in1 = format!(
            "{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": &cwd_s, "mcpServers": [], "goal": "ACP wake goal"}})
        );
        let out1 = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_acp_loop(
                root,
                None,
                io::Cursor::new(acp_in1.as_bytes()),
                SharedBuf(out1.clone())
            ),
            0
        );
        let lines1: Vec<Value> = String::from_utf8(out1.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines1[0]["result"]["agentCapabilities"]["_meta"]["nib"]["wake"],
            true
        );
        let sid = lines1[1]["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(lines1[1]["result"]["nextWakeAt"].is_null());

        let acp_in2 = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/load", "params": {"sessionId": &sid, "cwd": &cwd_s}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "nib/wake_set", "params": {"sessionId": &sid, "delaySec": 900, "reason": "poll CI", "noTimer": true}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "nib/wake_get", "params": {"sessionId": &sid}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "nib/goal_get", "params": {"sessionId": &sid}}),
            // External message MUST cancel pending wake BEFORE running turn
            json!({"jsonrpc": "2.0", "id": 7, "method": "session/prompt", "params": {"sessionId": &sid, "prompt": [{"type": "text", "text": "user interrupts early"}]}}),
        );
        let out2 = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_acp_loop(
                root,
                None,
                io::Cursor::new(acp_in2.as_bytes()),
                SharedBuf(out2.clone())
            ),
            0
        );

        let acp_in3 = format!(
            "{}\n{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 8, "method": "session/load", "params": {"sessionId": &sid, "cwd": &cwd_s}}),
            // Re-arm and send isSelfWake=true (future wake must NOT be cancelled as incoming_message)
            json!({"jsonrpc": "2.0", "id": 9, "method": "nib/wake_set", "params": {"sessionId": &sid, "delaySec": 1800, "reason": "later check", "noTimer": true}}),
            json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt", "params": {"sessionId": &sid, "isSelfWake": true, "prompt": [{"type": "text", "text": "[self-wake] ping"}]}}),
        );
        let out3 = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_acp_loop(
                root,
                None,
                io::Cursor::new(acp_in3.as_bytes()),
                SharedBuf(out3.clone())
            ),
            0
        );
        handle.join().unwrap();

        let lines2: Vec<Value> = String::from_utf8(out2.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let set_resp = lines2.iter().find(|v| v["id"] == 4).unwrap();
        assert!(set_resp["result"]["nextWakeAt"].as_str().is_some());
        assert_eq!(set_resp["result"]["nextWakeReason"], "poll CI");
        let get_resp = lines2.iter().find(|v| v["id"] == 5).unwrap();
        assert_eq!(
            get_resp["result"]["nextWakeAt"],
            set_resp["result"]["nextWakeAt"]
        );
        let goal_resp = lines2.iter().find(|v| v["id"] == 6).unwrap();
        assert_eq!(goal_resp["result"]["goal"], "ACP wake goal");
        assert_eq!(
            goal_resp["result"]["nextWakeAt"],
            set_resp["result"]["nextWakeAt"]
        );
        assert_eq!(goal_resp["result"]["nextWakeReason"], "poll CI");
        // External prompt cleared the wake
        let ext_prompt = lines2.iter().find(|v| v["id"] == 7).unwrap();
        assert_eq!(ext_prompt["result"]["stopReason"], "end_turn");
        assert!(ext_prompt["result"]["nextWakeAt"].is_null());
        assert!(lines2.iter().any(|v| v["method"] == "session/update"
            && v["params"]["update"]["sessionUpdate"] == "wake_update"
            && v["params"]["update"]["nextWakeAt"].is_null()));

        let lines3: Vec<Value> = String::from_utf8(out3.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // Self-wake prompt kept the future wake
        let self_prompt = lines3.iter().find(|v| v["id"] == 10).unwrap();
        assert_eq!(self_prompt["result"]["stopReason"], "end_turn");
        assert_eq!(self_prompt["result"]["nextWakeReason"], "later check");
    }

    #[test]
    fn test_wake_implicit_footer_and_explicit_override() {
        let tmp = TempDir::new("wake-footer");
        let root = &tmp.0;
        let state_dir = root.join(".nib");
        let reg = state_dir.join("agents.jsonl");
        let future_ms = (now_ms() as u64) + 600_000;
        let future_iso = format_iso_utc(future_ms, true);
        let past_iso = "2020-01-01T00:00:00Z";

        let (base, _req_rx, handle) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": format!("Build started.\n\nNext Wake: {future_iso} (reason: check build)")}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 10}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": format!("Old timestamp.\nnext wake: {past_iso} (reason: stale)")}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 10}
                }),
            ),
        ]);

        let mut cfg = defaults();
        cfg["api_base"] = json!(base);
        cfg["api_key"] = json!("k");
        cfg["model"] = json!("mock-m");
        cfg["api_format"] = json!("openai");

        // 1. Future footer auto-arms wake.json, meta.json, agents.jsonl
        let dir1 = agents_dir(root).join("auto");
        fs::create_dir_all(dir1.join("out")).unwrap();
        let mut ag1 = test_agent(
            dir1.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "start build"})],
        );
        ag1.name = "auto".into();
        ag1.root = root.to_path_buf();
        ag1.state_dir = state_dir.clone();
        ag1.registry = reg.clone();
        assert_eq!(ag1.run(), 0);
        let w = read_wake_state(&dir1).expect("footer should arm wake");
        assert_eq!(w.wake_at, future_iso);
        assert_eq!(w.reason.as_deref(), Some("check build"));
        assert_eq!(read_meta(&dir1)["next_wake_at"], future_iso);
        assert_eq!(
            registry_entry(&reg, "auto").unwrap()["next_wake_reason"],
            "check build"
        );

        // 2. Past footer does NOT arm wake
        let dir2 = agents_dir(root).join("past");
        fs::create_dir_all(dir2.join("out")).unwrap();
        let mut ag2 = test_agent(
            dir2.clone(),
            cfg,
            vec![json!({"role": "user", "content": "stale"})],
        );
        ag2.name = "past".into();
        ag2.root = root.to_path_buf();
        ag2.state_dir = state_dir.clone();
        ag2.registry = reg.clone();
        assert_eq!(ag2.run(), 0);
        assert!(read_wake_state(&dir2).is_none());

        // 3. Explicit wake clear logged during the turn suppresses footer re-arm
        let off = fs::metadata(dir1.join("events.jsonl"))
            .map(|m| m.len())
            .unwrap_or(0);
        assert!(clear_wake_state_in(root, &state_dir, "auto", "cli").unwrap());
        assert!(wake_touched_explicitly_since(&dir1, off));
        // An incoming_message clear resets touched so a subsequent footer can arm again
        let _ = set_wake_state_in(
            root,
            &state_dir,
            "auto",
            future_ms,
            Some("tmp"),
            false,
            "cli",
        )
        .unwrap();
        assert!(clear_wake_state_in(root, &state_dir, "auto", "incoming_message").unwrap());
        assert!(!wake_touched_explicitly_since(&dir1, off));

        handle.join().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn test_wake_cancel_on_external_ping_and_fast_timer_fire() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new("wake-timer");
        let root = &tmp.0;
        let state_dir = root.join(".nib");
        let reg = state_dir.join("agents.jsonl");
        let dir = agents_dir(root).join("timertest");
        fs::create_dir_all(dir.join("out")).unwrap();

        // 1. Cancel-on-external-ping kills an active timer_pid and clears wake.json/meta.json/agents.jsonl
        let mut sleeper = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let sleep_pid = sleeper.id();
        let future_ms = (now_ms() as u64) + 300_000;
        let mut w = set_wake_state_in(
            root,
            &state_dir,
            "timertest",
            future_ms,
            Some("wait"),
            false,
            "cli",
        )
        .unwrap();
        w.timer_pid = Some(sleep_pid);
        write_atomic(&dir.join(WAKE_FILE), &wake_to_json_file(&w).to_string());

        // Simulate running agent in registry so cmd_task takes the running-agent ping path
        registry_set(
            &reg,
            &json!({
                "name": "timertest",
                "pid": process::id(),
                "parent": Value::Null,
                "task": "t",
                "status": "running",
                "reason": Value::Null,
                "started": now_ms() as u64,
                "meter": ".nib/agents/timertest/meta.json",
                "next_wake_at": w.wake_at,
                "next_wake_at_ms": w.wake_at_ms,
                "next_wake_reason": w.reason,
            }),
        );
        assert_eq!(
            cmd_task(
                root,
                &["-n".into(), "timertest".into(), "external interrupt".into()],
                None
            ),
            0
        );
        // Reap the killed sleeper and verify it terminated promptly
        let _ = sleeper.wait();
        assert!(!alive(sleep_pid as i64));
        assert!(!dir.join(WAKE_FILE).exists());
        assert!(read_meta(&dir)["next_wake_at"].is_null());
        assert!(registry_entry(&reg, "timertest").unwrap()["next_wake_at"].is_null());

        // 2. Real fast timer fire via run_wake_wait: sleeps ~150ms, clears wake.json, invokes NIB_WAKE_BIN
        let log_file = root.join("fired.log");
        let fake_nib = root.join("fake-nib.sh");
        fs::write(
            &fake_nib,
            format!(
                // Only a real fire (NIB_WAKE_FIRE=1, set by run_wake_wait) may write the log.
                // A parallel test that arms a wake while NIB_WAKE_BIN points here executes this
                // script as a wake timer (no NIB_WAKE_FIRE); it must stay silent so section 3's
                // "stale token never fires" assertion cannot race with that write.
                "#!/bin/sh\nif [ \"$NIB_WAKE_FIRE\" = \"1\" ]; then printf 'FIRE=%s ARGS=%s\\n' \"$NIB_WAKE_FIRE\" \"$*\" >> \"{}\" ; fi\n",
                log_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake_nib, fs::Permissions::from_mode(0o755)).unwrap();

        let prev_wake_bin = env::var_os("NIB_WAKE_BIN");
        env::set_var("NIB_WAKE_BIN", &fake_nib);
        let target_ms = (now_ms() as u64) + 150;
        let armed = set_wake_state_in(
            root,
            &state_dir,
            "timertest",
            target_ms,
            Some("fast fire"),
            false,
            "cli",
        )
        .unwrap();
        assert_eq!(
            run_wake_wait(root, &state_dir, "timertest", target_ms, &armed.token),
            0
        );

        assert!(!dir.join(WAKE_FILE).exists());
        assert!(read_meta(&dir)["next_wake_at"].is_null());
        let logged = fs::read_to_string(&log_file).unwrap();
        assert!(
            logged.contains("FIRE=1"),
            "expected NIB_WAKE_FIRE=1, got: {logged}"
        );
        assert!(
            logged.contains("-n timertest"),
            "expected -n timertest, got: {logged}"
        );
        assert!(logged.contains("[self-wake] fast fire"), "got: {logged}");

        // 3. Stale/cancelled token in run_wake_wait must NOT fire (zero duplicate turns)
        let _ = fs::remove_file(&log_file);
        let target2 = (now_ms() as u64) + 120;
        let _armed2 = set_wake_state_in(
            root,
            &state_dir,
            "timertest",
            target2,
            Some("real"),
            false,
            "cli",
        )
        .unwrap();
        assert_eq!(
            run_wake_wait(root, &state_dir, "timertest", target2, "stale-wrong-token"),
            0
        );
        assert!(!log_file.exists(), "stale token must never fire");
        match prev_wake_bin {
            Some(v) => env::set_var("NIB_WAKE_BIN", v),
            None => env::remove_var("NIB_WAKE_BIN"),
        }
    }

    #[test]
    fn test_wake_rejects_repeatable_crons() {
        let tmp = TempDir::new("wake-no-cron");
        let root = &tmp.0;
        let dir = agents_dir(root).join("worker");

        // Repeatable flags and cron expressions must all be rejected with non-zero exit
        let rejected_cases: &[&[&str]] = &[
            &["-n", "worker", "--cron", "*/5 * * * *"],
            &["-n", "worker", "--cron=0 * * * *"],
            &["-n", "worker", "--every", "5m"],
            &["-n", "worker", "--every=15m"],
            &["-n", "worker", "--repeat", "10m"],
            &["-n", "worker", "--interval", "60s"],
            &["-n", "worker", "--in", "*/5 * * * *"],
            &["-n", "worker", "--at", "0 9 * * 1-5"],
            &["-n", "worker", "*/5 * * * *"],
            &["-n", "worker", "*/5", "*", "*", "*", "*"],
            &["-n", "worker", "@hourly"],
        ];
        for case in rejected_cases {
            let args: Vec<String> = case.iter().map(|s| s.to_string()).collect();
            assert_ne!(
                cmd_wake(root, &args, None),
                0,
                "expected non-zero exit for repeatable/cron args: {case:?}"
            );
            assert!(
                read_wake_state(&dir).is_none(),
                "rejected args must not arm wake.json: {case:?}"
            );
        }

        // Helper recognizes cron expressions without false-positives on normal 5-word reasons
        assert!(looks_like_cron_expr("*/5 * * * *"));
        assert!(looks_like_cron_expr("0 9 * * 1-5"));
        assert!(looks_like_cron_expr("@daily"));
        assert!(!looks_like_cron_expr("check the build log now"));
        assert!(!looks_like_cron_expr("2026-12-14T18:00Z"));

        // ACP nib/wake_set also rejects cron/every/repeat/interval and cron wakeAt
        let cwd_s = root.to_string_lossy().to_string();
        let reqs = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": &cwd_s, "mcpServers": []}}),
        ];
        let input1 = reqs
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        struct BufWriter(Arc<std::sync::Mutex<Vec<u8>>>);
        impl io::Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let out1 = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_acp_loop(root, None, io::Cursor::new(input1), BufWriter(out1.clone())),
            0
        );
        let lines1: Vec<Value> = String::from_utf8(out1.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let sid = lines1[1]["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();

        let acp_cron_reqs = [
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/load", "params": {"sessionId": &sid, "cwd": &cwd_s}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "nib/wake_set", "params": {"sessionId": &sid, "cron": "*/5 * * * *"}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "nib/wake_set", "params": {"sessionId": &sid, "every": "5m"}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "nib/wake_set", "params": {"sessionId": &sid, "wakeAt": "*/5 * * * *"}}),
        ];
        let input2 = acp_cron_reqs
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        let out2 = Arc::new(std::sync::Mutex::new(Vec::new()));
        assert_eq!(
            run_acp_loop(root, None, io::Cursor::new(input2), BufWriter(out2.clone())),
            0
        );
        let lines2: Vec<Value> = String::from_utf8(out2.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        for rid in [4, 5, 6] {
            let resp = lines2.iter().find(|v| v["id"] == rid).unwrap();
            assert_eq!(
                resp["error"]["code"], -32602,
                "expected -32602 for id={rid}: {resp}"
            );
            let msg = resp["error"]["message"].as_str().unwrap_or("");
            assert!(
                msg.contains("repeatable crons"),
                "unexpected error msg: {msg}"
            );
        }

        // One-shot wakes (--in, --at, and next wake: footer) still pass
        assert_eq!(
            cmd_wake(
                root,
                &[
                    "-n".into(),
                    "worker".into(),
                    "--in".into(),
                    "10m".into(),
                    "--reason".into(),
                    "check the build log now".into(),
                    "--no-timer".into(),
                ],
                None
            ),
            0
        );
        assert!(read_wake_state(&dir).is_some());
        let future_iso = format_iso_utc((now_ms() as u64) + 3_600_000, false);
        assert_eq!(
            cmd_wake(
                root,
                &[
                    "-n".into(),
                    "worker".into(),
                    "--at".into(),
                    future_iso.clone(),
                    "--no-timer".into(),
                ],
                None
            ),
            0
        );
        assert!(parse_wake_footer(&format!(
            "Done.\nnext wake: {future_iso} (reason: follow up)"
        ))
        .is_some());
    }

    #[test]
    fn test_queue_wait_notice() {
        let tmp = TempDir::new("queue-wait");
        let root = &tmp.0;
        let dir = agents_dir(root).join("qw");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        let mut ag = test_agent(
            dir.clone(),
            defaults(),
            vec![json!({"role": "user", "content": "continue work"})],
        );
        ag.registry = root.join(".nib/agents.jsonl");

        // Under 60s: no notice, no event, but queued_s still counts the wait.
        ag.note_queue_wait(59_000);
        assert!(ag.queue_notice_text().is_none());
        assert_eq!(ag.last_queue_wait_s, 0);
        assert_eq!((ag.run_queued_ms + 500) / 1000, 59);
        let req0 = ag.request_messages();
        assert!(!serde_json::to_string(&req0).unwrap().contains("[nib queue]"));

        // Over 60s: notice at the next turn start + meta fields + queue_wait event.
        ag.note_queue_wait(113_400);
        assert_eq!(ag.last_queue_wait_s, 113);
        let note = ag.queue_notice_text().unwrap();
        assert!(note.contains("[nib queue]"));
        assert!(note.contains("113s"));
        let req1 = ag.request_messages();
        let last = req1.last().unwrap();
        assert!(last["content"].as_str().unwrap().contains("[nib queue]"));
        ag.save("running", None);
        let meta = read_meta(&ag.dir);
        assert_eq!(meta["queue_wait_s"], 113);
        assert_eq!(meta["queued_s"], 172);
        let row: Value = serde_json::from_str(
            fs::read_to_string(root.join(".nib/agents.jsonl"))
                .unwrap()
                .lines()
                .last()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(row["queue_wait_s"], 113);
        assert_eq!(row["queued_s"], 172);
        let events = fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
        assert!(events.contains("\"queue_wait\""), "events file: {events:?} ephemeral={}", ag.ephemeral);
    }

    #[test]
    fn test_slow_tool_hint_threshold() {
        assert!(slow_tool_hint(44_999, false).is_none());
        let h = slow_tool_hint(45_000, false).expect("hint at 45s");
        assert!(h.contains("45s") && h.contains("background=true"));
        assert!(slow_tool_hint(120_000, true).is_none());
    }
    #[test]
    fn test_context_warning_primitive() {
        let tmp = TempDir::new("ctx-warn");
        let root = &tmp.0;
        let dir = agents_dir(root).join("cw");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        let mut cfg = defaults();
        assert_eq!(cfg["context_warn_pct"], 67);
        cfg["context_window"] = json!(100_000);
        cfg["context_warn_pct"] = json!(80);

        let mut ag = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "user", "content": "continue work"})],
        );
        ag.registry = root.join(".nib/agents.jsonl");

        // Below 80%: no warning.
        ag.record_usage(
            "gpt-6.3-astra",
            &json!({"prompt_tokens": 79_000, "completion_tokens": 500}),
        );
        assert!(!ag.context_warning_active());
        assert!(ag.context_warning_text().is_none());
        let req_low = ag.request_messages();
        assert!(!req_low.last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("[nib WARNING]"));

        // At 80%: WARNING active, attached to trailing user msg, recorded in meta.json & agents.jsonl & events.jsonl.
        ag.record_usage(
            "gpt-6.3-astra",
            &json!({"prompt_tokens": 79_500, "completion_tokens": 500}),
        );
        assert!(ag.context_warning_active());
        let w80 = ag.context_warning_text().unwrap();
        assert!(
            w80.contains("[nib WARNING]")
                && w80.contains("80%")
                && w80.contains("transcript.jsonl")
                && w80.contains("transcript.lock")
        );
        let req_80 = ag.request_messages();
        assert!(req_80.last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("[nib WARNING]"));
        assert!(ag.save("running", None));
        let meta = read_meta(&dir);
        assert_eq!(meta["context_warning"], true);
        assert_eq!(meta["context_warn_pct"], 80.0);
        let reg = fs::read_to_string(&ag.registry).unwrap();
        assert!(reg.contains("\"context_warning\":true"));
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(evs.contains("\"kind\":\"context_warning\""));

        // At >=92%: escalates to CRITICAL.
        ag.record_usage(
            "gpt-6.3-astra",
            &json!({"prompt_tokens": 92_000, "completion_tokens": 1_000}),
        );
        let w93 = ag.context_warning_text().unwrap();
        assert!(w93.contains("[nib CRITICAL]") && w93.contains("93%"));

        // Compaction (shrinking transcript.jsonl on disk) suppresses stale warning until next usage update.
        let big = json!({"role": "user", "content": "x".repeat(4000)}).to_string() + "\n";
        fs::write(dir.join(TRANSCRIPT), &big).unwrap();
        ag.disk = big;
        let small = json!({"role": "user", "content": "compacted"}).to_string() + "\n";
        fs::write(dir.join(TRANSCRIPT), &small).unwrap();
        assert!(ag.sync_transcript());
        assert!(!ag.context_warning_active());
        assert!(ag.context_warning_text().is_none());

        // Setting context_warn_pct=0 disables the warning.
        ag.record_usage(
            "gpt-6.3-astra",
            &json!({"prompt_tokens": 95_000, "completion_tokens": 0}),
        );
        assert!(ag.context_warning_active());
        ag.cfg["context_warn_pct"] = json!(0);
        assert!(!ag.context_warning_active());
    }

    fn write_file_shell_cmd(path: &Path, content: &str) -> String {
        #[cfg(windows)]
        if default_shell()
            .first()
            .is_some_and(|s| s.eq_ignore_ascii_case("cmd"))
        {
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
            let ps_path = path.to_string_lossy().replace('\'', "''");
            return format!(
                "powershell -NoProfile -Command \"[IO.File]::WriteAllBytes('{ps_path}', [Convert]::FromBase64String('{b64}'))\""
            );
        }
        let sq = |raw: &str| format!("'{}'", raw.replace('\'', "'\\''"));
        let path_s = if cfg!(windows) {
            path.to_string_lossy().replace('\\', "/")
        } else {
            path.to_string_lossy().into_owned()
        };
        let tmp_s = format!("{path_s}.tmp");
        format!(
            "printf %s {} > {} && mv {} {}",
            sq(content),
            sq(&tmp_s),
            sq(&tmp_s),
            sq(&path_s)
        )
    }

    #[test]
    fn test_context_warning_in_tool_loop() {
        let tmp = TempDir::new("ctx-warn-loop");
        let root = &tmp.0;
        let dir = agents_dir(root).join("cwloop");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        let tpath = dir.join(TRANSCRIPT);

        // Turn 1: model hits 85% ctx and calls bash("echo hi") -> tool result gets [nib WARNING].
        // Turn 2: model sees warning and compacts transcript.jsonl via bash -> warning is suppressed.
        // Turn 3: model finishes with plain text (usage drops to 20%).
        let compact_cmd =
            write_file_shell_cmd(&tpath, "{\"role\":\"user\",\"content\":\"compacted\"}\n");
        let turn1 = json!({
            "choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "bash", "arguments": json!({"command": "echo hi"}).to_string()}}
            ]}}],
            "usage": {"prompt_tokens": 84_000, "completion_tokens": 1_000}
        });
        let turn2 = json!({
            "choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [
                {"id": "c2", "type": "function", "function": {"name": "bash", "arguments": json!({"command": compact_cmd}).to_string()}}
            ]}}],
            "usage": {"prompt_tokens": 85_000, "completion_tokens": 1_000}
        });
        let turn3 = json!({
            "choices": [{"message": {"role": "assistant", "content": "compacted and done"}}],
            "usage": {"prompt_tokens": 19_000, "completion_tokens": 1_000}
        });

        let (base, rx, handle) = spawn_mock_http(vec![(200, turn1), (200, turn2), (200, turn3)]);

        let mut cfg = defaults();
        cfg["api_base"] = json!(base);
        cfg["model"] = json!("test-model");
        cfg["context_window"] = json!(100_000);
        cfg["context_warn_pct"] = json!(80);

        let initial_pad = "a".repeat(2000);
        let mut ag = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "user", "content": initial_pad})],
        );
        ag.registry = root.join(".nib/agents.jsonl");
        let rc = ag.run();
        handle.join().unwrap();
        assert_eq!(rc, 0);

        let _req1 = rx.recv().unwrap().1;
        let req2 = rx.recv().unwrap().1;
        let req3 = rx.recv().unwrap().1;

        // Request 2 (after turn 1 bash) must contain [nib WARNING] in the tool result.
        let req2_tool = req2["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(
            req2_tool.contains("[nib WARNING]") && req2_tool.contains("85%"),
            "req2_tool={req2_tool}"
        );

        // Request 3 (after turn 2 compacted transcript.jsonl) must NOT contain a stale [nib WARNING] in tool result.
        let req3_tool = req3["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(
            !req3_tool.contains("[nib WARNING]") && !req3_tool.contains("[nib CRITICAL]"),
            "req3_tool={req3_tool}"
        );

        let meta = read_meta(&dir);
        assert_eq!(meta["context_warning"], false);
        assert_eq!(meta["ctx_pct"], 20.0);
    }

    #[test]
    fn test_wake_decision_parser_and_defaults() {
        let now = 1_800_000_000_000u64;
        assert_eq!(
            defaults_with(&|_| None)["require_wake_decision"],
            json!(true)
        );
        assert_eq!(
            defaults_with(&|k| (k == "NIB_REQUIRE_WAKE_DECISION").then(|| "0".into()))
                ["require_wake_decision"],
            json!(false)
        );
        assert_eq!(
            defaults_with(&|k| (k == "NIB_REQUIRE_WAKE_DECISION").then(|| "true".into()))
                ["require_wake_decision"],
            json!(true)
        );

        let d_rel = parse_wake_decision_at(
            "Shipped build.\n\nnext wake: in 30m (reason: verify deploy)",
            now,
        )
        .expect("relative wake");
        assert_eq!(
            d_rel,
            WakeDecision::At {
                wake_at_ms: now + 1_800_000,
                reason: Some("verify deploy".into()),
                was_relative: true,
            }
        );

        let d_plus =
            parse_wake_decision_at("Queued.\n`next wake: +45s (reason: poll status)`", now)
                .expect("backtick +45s wake");
        assert_eq!(
            d_plus,
            WakeDecision::At {
                wake_at_ms: now + 45_000,
                reason: Some("poll status".into()),
                was_relative: true,
            }
        );

        let d_none =
            parse_wake_decision_at("Done!\n\n**next wake: none (reason: task complete)**", now)
                .expect("explicit none");
        assert_eq!(
            d_none,
            WakeDecision::None {
                reason: Some("task complete".into()),
            }
        );
        assert_eq!(
            parse_wake_decision_at("All set.\nnext wake: off", now),
            Some(WakeDecision::None { reason: None })
        );

        assert_eq!(
            parse_wake_decision_at("Done.\nnext wake: none (director owns wake)", now),
            Some(WakeDecision::None {
                reason: Some("director owns wake".into()),
            })
        );
        assert_eq!(
            parse_wake_decision_at("Queued.\nnext wake: in 20m (check build at 05:00Z)", now),
            Some(WakeDecision::At {
                wake_at_ms: now + 1_200_000,
                reason: Some("check build at 05:00Z".into()),
                was_relative: true,
            })
        );
        assert!(parse_wake_decision_at("Done.\nnext wake: none (reason: )", now).is_none());
        assert!(parse_wake_decision_at("Done.\nnext wake: none ()", now).is_none());
        assert!(
            parse_wake_decision_at("Loop.\nnext wake: */5 * * * * (reason: poll)", now).is_none()
        );
        assert!(parse_wake_decision_at("Loop.\nnext wake: @hourly (reason: poll)", now).is_none());
    }

    #[test]
    fn test_stop_requires_wake_decision_nudge_and_recovery() {
        let tmp = TempDir::new("wake-req");
        let root = &tmp.0;
        let state_dir = root.join(".nib");
        let reg = state_dir.join("agents.jsonl");

        let (base, req_rx, handle) = spawn_mock_http(vec![
            // Case 1 turn 1 (missing decision)
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "Finished step 1 of migration."}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 10}
                }),
            ),
            // Case 1 turn 2 (bare footer only after nudge)
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "next wake: in 15m (reason: verify step 2)"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 12}
                }),
            ),
            // Case 2 turn 1 (past timestamp)
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "All done.\nnext wake: 2020-01-01T00:00Z (reason: old)"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 10}
                }),
            ),
            // Case 2 turn 2 (explicit none)
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "All done.\n\nnext wake: none (reason: awaiting user)"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 12}
                }),
            ),
            // Case 3 turn 1 (premature stop)
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "Maybe done?"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 10}
                }),
            ),
            // Case 3 turn 2 (resumes working with bash!)
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"echo kept-working\"}"}}]}, "finish_reason": "tool_calls"}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 12}
                }),
            ),
            // Case 3 turn 3 (finishes with explicit none)
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "Verified kept-working.\n\nnext wake: none (reason: fully verified)"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 14, "completion_tokens": 14}
                }),
            ),
        ]);

        let mut cfg = defaults();
        cfg["api_base"] = json!(base);
        cfg["api_key"] = json!("k");
        cfg["model"] = json!("mock-m");
        cfg["api_format"] = json!("openai");

        // Case 1: missing decision -> nudged -> bare relative footer -> preserves body + normalizes UTC + arms wake
        let dir1 = agents_dir(root).join("req1");
        fs::create_dir_all(dir1.join("out")).unwrap();
        let mut ag1 = test_agent(
            dir1.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "migrate"})],
        );
        ag1.cfg["require_wake_decision"] = json!(true);
        ag1.name = "req1".into();
        ag1.root = root.to_path_buf();
        ag1.state_dir = state_dir.clone();
        ag1.registry = reg.clone();
        assert_eq!(ag1.run(), 0);
        let w1 = read_wake_state(&dir1).expect("relative wake armed");
        assert_eq!(w1.reason.as_deref(), Some("verify step 2"));
        let last1 = ag1.msgs.last().unwrap()["content"].as_str().unwrap();
        assert!(
            last1.contains("Finished step 1 of migration."),
            "pre-nudge body must be preserved: {last1}"
        );
        let expected_ts1 = format_iso_utc(w1.wake_at_ms, false);
        assert!(
            last1.contains(&format!(
                "next wake: {expected_ts1} (reason: verify step 2)"
            )),
            "canonical UTC footer expected: {last1}"
        );
        let ev1 = fs::read_to_string(dir1.join("events.jsonl")).unwrap();
        assert!(
            ev1.contains("Finished step 1 of migration.") && ev1.contains(&expected_ts1),
            "assistant/stop events must carry enriched final_content"
        );

        // Case 2: past timestamp -> nudged -> explicit none clears prior wake
        let dir2 = agents_dir(root).join("req2");
        fs::create_dir_all(dir2.join("out")).unwrap();
        let _ = set_wake_state_in(
            root,
            &state_dir,
            "req2",
            (now_ms() as u64) + 600_000,
            Some("old"),
            false,
            "cli",
        )
        .unwrap();
        let mut ag2 = test_agent(
            dir2.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "finish"})],
        );
        ag2.cfg["require_wake_decision"] = json!(true);
        ag2.name = "req2".into();
        ag2.root = root.to_path_buf();
        ag2.state_dir = state_dir.clone();
        ag2.registry = reg.clone();
        assert_eq!(ag2.run(), 0);
        assert!(
            read_wake_state(&dir2).is_none(),
            "next wake: none must clear prior wake"
        );
        let ev2 = fs::read_to_string(dir2.join("events.jsonl")).unwrap();
        assert!(ev2.contains("\"wake_decision_required\"") && ev2.contains("\"past\""));
        assert!(ev2.contains("\"decision\":\"none\""));

        // Case 3: premature stop -> nudged -> resumes bash -> explicit none
        let dir3 = agents_dir(root).join("req3");
        fs::create_dir_all(dir3.join("out")).unwrap();
        let mut ag3 = test_agent(
            dir3.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "do full job"})],
        );
        ag3.cfg["require_wake_decision"] = json!(true);
        ag3.name = "req3".into();
        ag3.root = root.to_path_buf();
        ag3.state_dir = state_dir.clone();
        ag3.registry = reg.clone();
        assert_eq!(ag3.run(), 0);
        assert!(ag3
            .msgs
            .iter()
            .any(|m| m["role"] == "tool"
                && m["content"].as_str().unwrap_or("").contains("kept-working")));

        for _ in 0..7 {
            assert!(req_rx.try_recv().is_ok());
        }
        handle.join().unwrap();

        // Case 4: external wake.json write during turn (e.g. bb nib wake-later) -> NOT nudged, footer appended
        let dir4 = agents_dir(root).join("req4");
        fs::create_dir_all(dir4.join("out")).unwrap();
        let wake_file4 = dir4.join("wake.json");
        let future_ms4 = (now_ms() as u64) + 1_800_000;
        let wake_iso4 = format_iso_utc(future_ms4, true);
        let wake_json4 = json!({
            "wake_at": wake_iso4,
            "wake_at_ms": future_ms4,
            "reason": "bb wake-later check",
            "set_at_ms": now_ms() as u64,
            "token": "ext-tok-1",
            "timer_pid": null
        })
        .to_string();
        let write_cmd4 = write_file_shell_cmd(&wake_file4, &wake_json4);
        let (base4, _rx4, handle4) = spawn_mock_http(vec![
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "", "tool_calls": [{"id": "c4", "type": "function", "function": {"name": "bash", "arguments": json!({"command": write_cmd4}).to_string()}}]}, "finish_reason": "tool_calls"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 10}
                }),
            ),
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "Armed external wake and pausing."}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 12}
                }),
            ),
        ]);
        let mut cfg4 = cfg;
        cfg4["api_base"] = json!(base4);
        let mut ag4 = test_agent(
            dir4.clone(),
            cfg4,
            vec![json!({"role": "user", "content": "schedule externally"})],
        );
        ag4.cfg["require_wake_decision"] = json!(true);
        ag4.name = "req4".into();
        ag4.root = root.to_path_buf();
        ag4.state_dir = state_dir;
        ag4.registry = reg;
        assert_eq!(ag4.run(), 0);
        handle4.join().unwrap();
        let ev4 = fs::read_to_string(dir4.join("events.jsonl")).unwrap();
        assert!(
            !ev4.contains("wake_decision_required"),
            "external wake.json must satisfy stop gate without nudge: {ev4}"
        );
        let expected_ts4 = format_iso_utc(future_ms4, false);
        let last4 = ag4.msgs.last().unwrap()["content"].as_str().unwrap();
        assert!(
            last4.contains("Armed external wake and pausing.")
                && last4.contains(&format!(
                    "next wake: {expected_ts4} (reason: bb wake-later check)"
                )),
            "expected appended visible footer: {last4}"
        );
    }

    #[test]
    fn test_single_shot_print_mode_skips_self_wake_prompt_and_stop_gate() {
        let s = |xs: &[&str]| xs.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();

        // 1. CLI parsing recognizes -p / --print in leading or mid-command position.
        let p_lead = parse_run_args(&s(&["-p", "-m", "mock-m", "solve task"])).unwrap();
        assert!(p_lead.print_mode);
        assert!(!p_lead.name_explicit);
        assert_eq!(p_lead.task.as_deref(), Some("solve task"));

        let p_mid = parse_run_args(&s(&["-n", "ci", "--print", "run tests"])).unwrap();
        assert!(p_mid.print_mode);
        assert!(p_mid.name_explicit);
        assert_eq!(p_mid.name, "ci");

        // 2. Mode matrix: single-shot for -p (without external wake scheduler), preserved for daemon/external/wake-fire.
        assert!(is_single_shot_task_mode(true, false, false, false, false)); // nib -p "task"
        assert!(is_single_shot_task_mode(true, true, false, false, false)); // nib -p -n ci "task"
        assert!(is_single_shot_task_mode(false, false, false, false, false)); // nib "task"
        assert!(!is_single_shot_task_mode(true, true, false, true, false)); // nib -p -n thr with NIB_EXTERNAL_WAKE_SCHEDULER=1
        assert!(!is_single_shot_task_mode(false, true, false, false, false)); // nib -n worker "task" &
        assert!(!is_single_shot_task_mode(false, true, true, false, false)); // spawned worker from parent agent
        assert!(!is_single_shot_task_mode(true, false, false, false, true)); // NIB_WAKE_FIRE=1

        // 3. System prompt & stock .nib/AGENTS.md sanitization in single-shot mode vs preserved mode.
        let tmp = TempDir::new("single-shot-wake");
        let root = &tmp.0;
        let state_dir = root.join(".nib");
        let reg = state_dir.join("agents.jsonl");
        write_nib_agents_md_in(&state_dir);

        let (base, req_rx, handle) = spawn_mock_http(vec![
            // Case A: single-shot agent returns plain answer (no next wake footer) -> 1 turn, no nudge.
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "Experiment finished and verified."}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 20, "completion_tokens": 10}
                }),
            ),
            // Case B: single-shot agent happens to include a next wake line -> still does NOT arm wake.json.
            (
                200,
                json!({
                    "choices": [{"message": {"role": "assistant", "content": "Done.

next wake: in 45m (reason: accidental)"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 20, "completion_tokens": 12}
                }),
            ),
        ]);

        let mut cfg = defaults();
        cfg["api_base"] = json!(base);
        cfg["api_key"] = json!("k");
        cfg["model"] = json!("mock-m");
        cfg["api_format"] = json!("openai");
        cfg["require_wake_decision"] = json!(true);

        let dir1 = agents_dir(root).join("oneshot1");
        fs::create_dir_all(dir1.join("out")).unwrap();
        let mut ag1 = test_agent(
            dir1.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "run 45m experiment"})],
        );
        ag1.cfg["require_wake_decision"] = json!(true);
        ag1.name = "oneshot1".into();
        ag1.root = root.to_path_buf();
        ag1.state_dir = state_dir.clone();
        ag1.registry = reg.clone();
        ag1.single_shot = true;

        let sys_single = ag1.system_message();
        assert!(
            sys_single.contains("single-shot run"),
            "expected single-shot guidance: {sys_single}"
        );
        assert!(
            sys_single.contains("wait for any in-flight or background jobs"),
            "expected wait-for-jobs guidance: {sys_single}"
        );
        assert!(
            !sys_single.contains("Whenever you stop, you MUST decide when to wake up next"),
            "must omit mandatory wake prompt: {sys_single}"
        );
        assert!(
            !sys_single.contains("Exit when your turn is done"),
            "must omit exit-early prompt: {sys_single}"
        );
        assert!(
            !sys_single.contains("**Idle is stopped**"),
            "must omit stock AGENTS.md Idle-is-stopped bullet: {sys_single}"
        );
        assert!(
            !sys_single.contains("**Self-Wake & Required Stop-Wake Decision**"),
            "must omit stock AGENTS.md Self-Wake bullet: {sys_single}"
        );

        assert_eq!(ag1.run(), 0);
        assert_eq!(ag1.turn, 1, "single-shot must not trigger stop-wake nudge");
        assert!(read_wake_state(&dir1).is_none());
        let ev1 = fs::read_to_string(dir1.join("events.jsonl")).unwrap();
        assert!(
            !ev1.contains("wake_decision_required"),
            "unexpected wake nudge event: {ev1}"
        );

        // Verify the actual system prompt sent over HTTP was single-shot.
        let (_, body1, _) = req_rx.recv().unwrap();
        let sent_sys = body1["messages"][0]["content"].as_str().unwrap_or("");
        assert!(sent_sys.contains("single-shot run") && !sent_sys.contains("**Idle is stopped**"));

        // Case B: accidental next wake line in single-shot output must not arm wake.json.
        let dir2 = agents_dir(root).join("oneshot2");
        fs::create_dir_all(dir2.join("out")).unwrap();
        let mut ag2 = test_agent(
            dir2.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "finish"})],
        );
        ag2.cfg["require_wake_decision"] = json!(true);
        ag2.name = "oneshot2".into();
        ag2.root = root.to_path_buf();
        ag2.state_dir = state_dir.clone();
        ag2.registry = reg.clone();
        ag2.single_shot = true;
        assert_eq!(ag2.run(), 0);
        assert!(
            read_wake_state(&dir2).is_none(),
            "single-shot must not arm wake.json from footer"
        );
        let _ = req_rx.recv().unwrap();
        handle.join().unwrap();

        // Case C: persistent / daemon / interactive / external-scheduler mode keeps full Self-Wake instructions.
        ag1.single_shot = false;
        let sys_persistent = ag1.system_message();
        assert!(sys_persistent.contains("Whenever you stop, you MUST decide when to wake up next"));
        assert!(sys_persistent.contains("**Self-Wake & Required Stop-Wake Decision**"));
        assert!(sys_persistent.contains("**Idle is stopped**"));

        // Case D: custom .nib/AGENTS.md is preserved verbatim even in single-shot mode.
        fs::write(
            state_dir.join("AGENTS.md"),
            "# Custom Project Rules
Keep builds green.
",
        )
        .unwrap();
        ag1.single_shot = true;
        let sys_custom = ag1.system_message();
        assert!(sys_custom.contains("# Custom Project Rules"));
        assert!(sys_custom.contains("Keep builds green."));
    }

    #[test]
    fn opencode_go_model_parsing_and_hints() {
        assert_eq!(
            parse_opencode_go_model("opencode-go"),
            Some("deepseek-v4.1-flash".into())
        );
        assert_eq!(
            parse_opencode_go_model("opencode-go/"),
            Some("deepseek-v4.1-flash".into())
        );
        assert_eq!(
            parse_opencode_go_model("opencode-go/deepseek-v4.1-flash"),
            Some("deepseek-v4.1-flash".into())
        );
        assert_eq!(
            parse_opencode_go_model("OPENCODE-GO/deepseek-v4-pro"),
            Some("deepseek-v4-pro".into())
        );
        assert_eq!(parse_opencode_go_model("codex/gpt-6.2-astra"), None);
        assert_eq!(provider_hint_env("opencode-go/deepseek-v4.1-flash"), None);
        assert_eq!(
            inferred_context_window("opencode-go/deepseek-v4.1-flash"),
            1_000_000
        );
        assert_eq!(
            inferred_context_window("opencode-go/deepseek-v4-pro"),
            1_000_000
        );
        let sid1 = opencode_go_session_id(Path::new("/tmp/proj"), "main");
        let sid2 = opencode_go_session_id(Path::new("/tmp/proj"), "main");
        let sid3 = opencode_go_session_id(Path::new("/tmp/proj"), "other");
        assert!(sid1.starts_with("ses_"));
        assert_eq!(sid1.len(), 68);
        assert_eq!(sid1, sid2);
        assert_ne!(sid1, sid3);
    }

    #[test]
    fn opencode_go_auth_resolution_env_json_and_sqlite() {
        let now = 1_800_000_000_000i64;
        // 1. Env var takes precedence
        let auth_env = resolve_opencode_go_auth_with(
            &|k| match k {
                "OPENCODE_API_KEY" => Some("sk_test_env".into()),
                "OPENCODE_ORG_ID" => Some("org_env_1".into()),
                _ => None,
            },
            now,
        )
        .unwrap();
        assert_eq!(auth_env.token, "sk_test_env");
        assert_eq!(auth_env.org_id.as_deref(), Some("org_env_1"));
        assert_eq!(auth_env.source, "OPENCODE_API_KEY");

        // 2. auth.json fallback
        let tmp_dir = TempDir::new("ocgo-auth");
        let tmp = &tmp_dir.0;
        let aj = tmp.join("auth.json");
        fs::write(
            &aj,
            r#"{"opencode":{"type":"oauth","access":"st_json_tok","expires":1900000000000,"metadata":{"orgID":"org_json_1"}}}"#,
        )
        .unwrap();
        let aj_s = aj.to_string_lossy().to_string();
        let auth_json = resolve_opencode_go_auth_with(
            &|k| match k {
                "NIB_OPENCODE_AUTH_JSON" => Some(aj_s.clone()),
                "NIB_OPENCODE_DB" => Some(tmp.join("missing.db").to_string_lossy().to_string()),
                _ => None,
            },
            now,
        )
        .unwrap();
        assert_eq!(auth_json.token, "st_json_tok");
        assert_eq!(auth_json.org_id.as_deref(), Some("org_json_1"));

        // 3. Expired OAuth token produces clear error
        let exp_err = parse_opencode_cred_json(
            r#"{"type":"oauth","access":"st_old","expires":1700000000000}"#,
            now,
            "test",
        )
        .unwrap_err();
        assert!(exp_err.contains("expired"), "got: {exp_err}");

        // 4. SQLite opencode.db lookup
        let db = tmp.join("opencode.db");
        let py_init = "import sqlite3, sys; con = sqlite3.connect(sys.argv[1]); con.execute('CREATE TABLE credential (id TEXT, integration_id TEXT, value TEXT, active INTEGER, time_updated INTEGER)'); con.execute(\"INSERT INTO credential VALUES ('c1','opencode','{\\\"type\\\":\\\"oauth\\\",\\\"access\\\":\\\"st_db_tok\\\",\\\"expires\\\":1900000000000,\\\"metadata\\\":{\\\"orgID\\\":\\\"org_db_1\\\"}}',1,100)\"); con.commit()";
        let st = Command::new("python3")
            .arg("-c")
            .arg(py_init)
            .arg(&db)
            .status()
            .unwrap();
        assert!(st.success());
        let db_s = db.to_string_lossy().to_string();
        let auth_db = resolve_opencode_go_auth_with(
            &|k| match k {
                "NIB_OPENCODE_DB" => Some(db_s.clone()),
                _ => None,
            },
            now,
        )
        .unwrap();
        assert_eq!(auth_db.token, "st_db_tok");
        assert_eq!(auth_db.org_id.as_deref(), Some("org_db_1"));
    }

    #[test]
    fn opencode_go_cost_accounting_prefers_list_cost() {
        let cfg = defaults();
        let usage = json!({
            "prompt_tokens": 100,
            "completion_tokens": 50,
            "cost": 0,
            "opencode": {
                "billing_source": "go",
                "list_cost": 0.00045
            }
        });
        let (cost, api_cost, basis) = compute_turn_cost_with_basis(
            &cfg,
            "opencode-go/deepseek-v4.1-flash",
            &usage,
            100,
            0,
            50,
        );
        assert_eq!(cost, 0.0);
        assert!((api_cost - 0.00045).abs() < 1e-12);
        assert_eq!(basis, "provider");
    }

    static OPENCODE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct EnvRestore(Vec<(&'static str, Option<String>)>);
    impl EnvRestore {
        fn set(pairs: &[(&'static str, Option<&str>)]) -> Self {
            let mut prev = Vec::with_capacity(pairs.len());
            for &(k, v) in pairs {
                prev.push((k, env::var(k).ok()));
                match v {
                    Some(val) => env::set_var(k, val),
                    None => env::remove_var(k),
                }
            }
            Self(prev)
        }
    }
    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (k, v) in self.0.drain(..) {
                match v {
                    Some(val) => env::set_var(k, val),
                    None => env::remove_var(k),
                }
            }
        }
    }

    #[test]
    fn opencode_go_end_to_end_request_headers_and_billing() {
        let _env_guard = OPENCODE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let cap_srv = captured.clone();

        let srv = thread::spawn(move || {
            for turn in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut content_len = 0usize;
                let mut header_end = None;
                loop {
                    let n = stream.read(&mut tmp).unwrap();
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdrs = String::from_utf8_lossy(&req_buf[..pos]);
                            for line in hdrs.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(he) = header_end {
                        if req_buf.len() >= he + content_len {
                            break;
                        }
                    }
                }
                let he = header_end.unwrap();
                let hdr_s = String::from_utf8_lossy(&req_buf[..he]).to_string();
                let body_s = String::from_utf8_lossy(&req_buf[he..he + content_len]).to_string();
                cap_srv.lock().unwrap().push((hdr_s, body_s));

                let resp_json = if turn == 0 {
                    json!({
                        "id": "gw-test-1",
                        "object": "chat.completion",
                        "model": "deepseek-v4.1-flash",
                        "choices": [{
                            "index": 0,
                            "finish_reason": "tool_calls",
                            "message": {
                                "role": "assistant",
                                "content": null,
                                "reasoning_content": "run echo",
                                "tool_calls": [{
                                    "id": "call_1",
                                    "type": "function",
                                    "function": {"name": "bash", "arguments": "{\"command\":\"echo ocgo-ok\"}"}
                                }]
                            }
                        }],
                        "usage": {
                            "prompt_tokens": 100,
                            "completion_tokens": 20,
                            "cost": 0,
                            "opencode": {"billing_source": "go", "list_cost": 0.00012}
                        }
                    })
                } else {
                    json!({
                        "id": "gw-test-2",
                        "object": "chat.completion",
                        "model": "deepseek-v4.1-flash",
                        "choices": [{
                            "index": 0,
                            "finish_reason": "stop",
                            "message": {
                                "role": "assistant",
                                "content": "DONE ocgo-ok",
                                "reasoning_content": "verified"
                            }
                        }],
                        "usage": {
                            "prompt_tokens": 140,
                            "completion_tokens": 10,
                            "cost": 0,
                            "opencode": {"billing_source": "go", "list_cost": 0.00008}
                        }
                    })
                };
                let body_bytes = resp_json.to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_bytes.len(),
                    body_bytes
                );
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
        });

        let td = TempDir::new("ocgo-e2e");
        let base = format!("http://127.0.0.1:{port}/inference/go/openai/v1");
        let nib_bin = env::current_exe().unwrap();
        let _ = nib_bin; // call Agent directly to avoid spawning subprocess
        let _restore = EnvRestore::set(&[
            ("NIB_API_BASE", None),
            ("NIB_OPENCODE_GO_API_BASE", Some(&base)),
            ("OPENCODE_API_KEY", Some("sk_e2e_test_tok")),
            ("OPENCODE_ORG_ID", Some("org_e2e_1")),
        ]);

        let mut cfg = defaults();
        cfg["model"] = json!("opencode-go/deepseek-v4.1-flash");
        cfg["api_base"] = json!("http://127.0.0.1:1/should-be-ignored");
        cfg["api_format"] = json!("anthropic");
        cfg["stream"] = json!(false);
        let dir = td.0.join(".nib/agents/main");
        let mut ag = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "user", "content": "run echo ocgo-ok"})],
        );
        let rc = ag.run();
        srv.join().unwrap();

        assert_eq!(rc, 0);
        assert_eq!(ag.msgs.last().unwrap()["content"], "DONE ocgo-ok");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let (h0, b0) = &reqs[0];
        let h0_low = h0.to_ascii_lowercase();
        assert!(h0.starts_with("POST /inference/go/openai/v1/chat/completions "));
        assert!(h0_low.contains("authorization: bearer sk_e2e_test_tok"));
        assert!(h0_low.contains("x-opencode-client: cli"));
        assert!(h0_low.contains("x-opencode-session: ses_"));
        assert!(h0_low.contains("x-opencode-org-id: org_e2e_1"));
        let v0: Value = serde_json::from_str(b0).unwrap();
        assert_eq!(v0["model"], "deepseek-v4.1-flash");
        let v1: Value = serde_json::from_str(&reqs[1].1).unwrap();
        assert_eq!(v1["messages"][2]["reasoning_content"], "run echo");
        assert!((ag.cost - 0.0).abs() < 1e-12);
        assert!((ag.api_cost - 0.00020).abs() < 1e-9);
        let evs = fs::read_to_string(dir.join("events.jsonl")).unwrap();
        assert!(evs.contains("\"billing_source\":\"go\""), "events: {evs}");
    }

    #[test]
    fn opencode_go_honors_explicit_api_base_proxy_override() {
        use std::io::{BufRead, BufReader, Read};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let cap_srv = Arc::clone(&captured);
        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut clen = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    clen = v.trim().parse().unwrap_or(0);
                }
                head.push_str(&line);
            }
            let mut body = vec![0u8; clen];
            reader.read_exact(&mut body).unwrap();
            cap_srv
                .lock()
                .unwrap()
                .push((head, String::from_utf8_lossy(&body).into_owned()));
            let resp = json!({
                "model": "deepseek-v4.1-flash",
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "proxied-ok"}
                }],
                "usage": {"prompt_tokens": 20, "completion_tokens": 5, "cost": 0.0}
            })
            .to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp.len(),
                resp
            );
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.flush();
        });

        let td = TempDir::new("ocgo-proxy");
        let base = format!("http://127.0.0.1:{port}/v1");
        let mut cfg = defaults();
        cfg["model"] = json!("opencode-go/deepseek-v4.1-flash");
        cfg["api_base"] = json!(base);
        cfg["api_key_env"] = json!("NIB_TEST_PROXY_OCGO_KEY");
        cfg["_explicit_api_base"] = json!(true);
        cfg["stream"] = json!(false);
        env::set_var("NIB_TEST_PROXY_OCGO_KEY", "proxy-token-xyz");
        let dir = td.0.join(".nib/agents/proxytest");
        let mut ag = test_agent(dir, cfg, vec![json!({"role": "user", "content": "hi"})]);
        let rc = ag.run();
        env::remove_var("NIB_TEST_PROXY_OCGO_KEY");
        srv.join().unwrap();

        assert_eq!(rc, 0);
        assert_eq!(ag.msgs.last().unwrap()["content"], "proxied-ok");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        let (hdrs, body_s) = &reqs[0];
        let hdrs_low = hdrs.to_ascii_lowercase();
        let body: Value = serde_json::from_str(body_s).unwrap();
        assert_eq!(body["model"], "opencode-go/deepseek-v4.1-flash");
        assert!(
            hdrs_low.contains("authorization: bearer proxy-token-xyz"),
            "headers={hdrs}"
        );
        assert!(
            !hdrs_low.contains("x-opencode-session:"),
            "proxy call should not force direct opencode headers: {hdrs}"
        );
    }

    #[test]
    fn test_tail_effort_default_off() {
        let tmp = TempDir::new("tail-effort-default-off");
        let dir = tmp.0.join(".nib/agents/default_off");
        let mut cfg = defaults();
        assert_eq!(cfg["tail_effort_turn"], 0);
        assert_eq!(cfg["tail_effort"], "");
        cfg["reasoning_effort"] = json!("medium");
        let mut ag = test_agent(dir, cfg, vec![json!({"role": "user", "content": "hi"})]);
        for t in [1u64, 12, 30] {
            ag.turn = t;
            assert_eq!(
                ag.effective_reasoning_effort(""),
                ("medium".to_string(), false)
            );
            assert_eq!(
                ag.effective_reasoning_effort("medium"),
                ("medium".to_string(), false)
            );
        }
        ag.cfg["reasoning_effort"] = json!("");
        for t in [1u64, 12, 30] {
            ag.turn = t;
            assert_eq!(ag.effective_reasoning_effort(""), ("".to_string(), false));
            assert_eq!(
                ag.effective_reasoning_effort("medium"),
                ("medium".to_string(), false)
            );
        }
    }

    #[test]
    fn test_tail_effort_escalates_at_turn_12() {
        let tmp = TempDir::new("tail-effort-escalate-12");
        let dir = tmp.0.join(".nib/agents/escalate12");
        let mut cfg = defaults();
        cfg["reasoning_effort"] = json!("medium");
        cfg["tail_effort_turn"] = json!(12);
        cfg["tail_effort"] = json!("high");
        let mut ag = test_agent(dir, cfg, vec![json!({"role": "user", "content": "hi"})]);
        for t in 1u64..=11 {
            ag.turn = t;
            assert_eq!(
                ag.effective_reasoning_effort(""),
                ("medium".to_string(), false),
                "turn={t}"
            );
        }
        ag.turn = 11;
        assert_eq!(ag.openai_req_body()["reasoning_effort"], "medium");
        for t in [12u64, 13, 25] {
            ag.turn = t;
            assert_eq!(
                ag.effective_reasoning_effort(""),
                ("high".to_string(), true),
                "turn={t}"
            );
        }
        ag.turn = 12;
        assert_eq!(ag.openai_req_body()["reasoning_effort"], "high");
    }

    #[test]
    fn test_tail_effort_never_downgrades() {
        let tmp = TempDir::new("tail-effort-no-downgrade");
        let dir = tmp.0.join(".nib/agents/nodowngrade");

        let mut cfg = defaults();
        cfg["reasoning_effort"] = json!("high");
        cfg["tail_effort_turn"] = json!(12);
        cfg["tail_effort"] = json!("medium");
        let mut ag = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "user", "content": "hi"})],
        );
        ag.turn = 12;
        assert_eq!(
            ag.effective_reasoning_effort("medium"),
            ("high".to_string(), false)
        );
        ag.turn = 20;
        assert_eq!(
            ag.effective_reasoning_effort(""),
            ("high".to_string(), false)
        );

        ag.cfg["reasoning_effort"] = json!("xhigh");
        ag.cfg["tail_effort"] = json!("high");
        ag.turn = 12;
        assert_eq!(
            ag.effective_reasoning_effort("medium"),
            ("xhigh".to_string(), false)
        );

        ag.cfg["reasoning_effort"] = json!("high");
        ag.cfg["tail_effort"] = json!("high");
        ag.turn = 15;
        assert_eq!(
            ag.effective_reasoning_effort("medium"),
            ("high".to_string(), false)
        );

        ag.cfg["reasoning_effort"] = json!("low");
        ag.cfg["tail_effort"] = json!("xhigh");
        ag.turn = 12;
        assert_eq!(
            ag.effective_reasoning_effort("medium"),
            ("xhigh".to_string(), true)
        );
    }

    #[test]
    fn test_tail_effort_invalid_value_ignored() {
        let tmp = TempDir::new("tail-effort-invalid");
        let dir = tmp.0.join(".nib/agents/invalid");
        let mut cfg = defaults();
        cfg["reasoning_effort"] = json!("medium");
        cfg["tail_effort_turn"] = json!(12);
        cfg["tail_effort"] = json!("turbo");
        let mut ag = test_agent(dir, cfg, vec![json!({"role": "user", "content": "hi"})]);
        ag.turn = 12;
        assert_eq!(
            ag.effective_reasoning_effort("medium"),
            ("medium".to_string(), false)
        );
        assert_eq!(ag.openai_req_body()["reasoning_effort"], "medium");

        ag.cfg["reasoning_effort"] = json!("");
        ag.cfg["tail_effort"] = json!("turbo");
        assert_eq!(ag.effective_reasoning_effort(""), ("".to_string(), false));
        assert!(ag.openai_req_body().get("reasoning_effort").is_none());
    }

    #[test]
    fn test_tail_effort_env_and_kv_override() {
        let tmp = TempDir::new("tail-effort-env-kv");
        fs::create_dir_all(tmp.0.join(".nib")).unwrap();
        fs::write(
            tmp.0.join(".nib/config.json"),
            json!({"tail_effort_turn": 8, "tail_effort": "medium"}).to_string(),
        )
        .unwrap();

        let cfg_env = load_config_env(&tmp.0, None, &[], &|k| match k {
            "NIB_TAIL_EFFORT_TURN" => Some("12".into()),
            "NIB_TAIL_EFFORT" => Some("high".into()),
            _ => None,
        });
        assert_eq!(cfg_env["tail_effort_turn"], 12);
        assert_eq!(cfg_env["tail_effort"], "high");

        assert_eq!(
            is_kv_override("tail_effort_turn=12"),
            Some(("tail_effort_turn", "12"))
        );
        assert_eq!(
            is_kv_override("tail_effort=high"),
            Some(("tail_effort", "high"))
        );
        let parsed = parse_run_args(&[
            "tail_effort_turn=14".into(),
            "tail_effort=xhigh".into(),
            "hello".into(),
        ])
        .unwrap();
        let cfg_kv = load_config_env(&tmp.0, None, &parsed.over, &|k| match k {
            "NIB_TAIL_EFFORT_TURN" => Some("12".into()),
            "NIB_TAIL_EFFORT" => Some("high".into()),
            _ => None,
        });
        assert_eq!(cfg_kv["tail_effort_turn"], 14);
        assert_eq!(cfg_kv["tail_effort"], "xhigh");

        // Empty tail_effort in init template does not clobber configured tail_effort.
        let defs = defaults_with(&|_| None);
        let mut base = defs.clone();
        base["tail_effort"] = json!("high");
        base["tail_effort_turn"] = json!(12);
        merge_config(&mut base, &defs, &defs);
        assert_eq!(base["tail_effort"], "high");
        assert_eq!(base["tail_effort_turn"], 12);
    }

    #[test]
    fn opencode_go_allowance_accounting_1_2x_and_4x() {
        let cfg = defaults();
        // 1.2x burn multiplier (e.g. deepseek-v4.1-flash): list $0.05 -> allowance $0.06
        let u_1_2x = json!({
            "prompt_tokens": 1000,
            "completion_tokens": 200,
            "cost": 0,
            "opencode": {
                "billing_source": "go-plus",
                "list_cost": 0.05,
                "allowance": 0.06
            }
        });
        let (c1, api1, allow1, basis1) = compute_turn_cost_full(
            &cfg,
            "opencode-go/deepseek-v4.1-flash",
            &u_1_2x,
            1000,
            0,
            200,
            None,
        );
        assert_eq!(c1, 0.0);
        assert!((api1 - 0.05).abs() < 1e-12);
        assert!((allow1 - 0.06).abs() < 1e-12);
        assert_eq!(basis1, "provider");

        // 4x burn multiplier (e.g. low-limit model): list $0.02 -> allowance $0.08
        let u_4x = json!({
            "prompt_tokens": 500,
            "completion_tokens": 100,
            "cost": 0,
            "opencode": {
                "billing_source": "go-plus",
                "list_cost": 0.02,
                "allowance": 0.08
            }
        });
        let (c2, api2, allow2, basis2) =
            compute_turn_cost_full(&cfg, "opencode-go/kimi-k3", &u_4x, 500, 0, 100, None);
        assert_eq!(c2, 0.0);
        assert!((api2 - 0.02).abs() < 1e-12);
        assert!((allow2 - 0.08).abs() < 1e-12);
        assert_eq!(basis2, "provider");

        // Header fallback when usage.opencode.allowance is absent
        let u_hdr_only = json!({
            "prompt_tokens": 100,
            "completion_tokens": 20,
            "cost": 0,
            "opencode": {"billing_source": "go-plus", "list_cost": 0.01}
        });
        let (_, _, allow_hdr, _) = compute_turn_cost_full(
            &cfg,
            "opencode-go/deepseek-v4.1-flash",
            &u_hdr_only,
            100,
            0,
            20,
            Some(0.012),
        );
        assert!((allow_hdr - 0.012).abs() < 1e-12);

        // Agent accumulation, by_model breakdown, meter string, meta.json persistence, and resume
        let td = TempDir::new("ocgo-allow-acct");
        let dir = td.0.join(".nib/agents/allowtest");
        let mut ag_cfg = defaults();
        ag_cfg["model"] = json!("opencode-go/deepseek-v4.1-flash");
        let mut ag = test_agent(
            dir.clone(),
            ag_cfg.clone(),
            vec![json!({"role": "user", "content": "hi"})],
        );
        let tu1 = ag.record_usage("opencode-go/deepseek-v4.1-flash", &u_1_2x);
        assert!((tu1.opencode_allowance - 0.06).abs() < 1e-12);
        let tu2 = ag.record_usage("opencode-go/kimi-k3", &u_4x);
        assert!((tu2.opencode_allowance - 0.08).abs() < 1e-12);

        assert!((ag.opencode_allowance_usd - 0.14).abs() < 1e-12);
        assert!((ag.api_cost - 0.07).abs() < 1e-12);
        assert_eq!(ag.cost, 0.0);
        assert_eq!(ag.cost_display(), "go $0.1400 allow ($0.0700 list)");
        assert!(
            ag.meter().contains("go $0.1400 allow ($0.0700 list)"),
            "meter={}",
            ag.meter()
        );
        assert!(ag.save("stopped", None));

        let meta: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("meta.json")).unwrap()).unwrap();
        assert!(
            (meta["opencode_allowance_usd"].as_f64().unwrap() - 0.14).abs() < 1e-12,
            "meta={meta}"
        );
        assert!(
            (meta["by_model"]["opencode-go/deepseek-v4.1-flash"]["opencode_allowance_usd"]
                .as_f64()
                .unwrap()
                - 0.06)
                .abs()
                < 1e-12
        );
        assert!(
            (meta["by_model"]["opencode-go/kimi-k3"]["opencode_allowance_usd"]
                .as_f64()
                .unwrap()
                - 0.08)
                .abs()
                < 1e-12
        );

        // Resume restores opencode_allowance_usd on Agent and by_model
        let resumed = open_agent(&td.0, dir, false, ag_cfg, None, false, false).unwrap();
        assert!((resumed.opencode_allowance_usd - 0.14).abs() < 1e-12);
        assert!(
            (resumed.by_model["opencode-go/kimi-k3"].opencode_allowance_usd - 0.08).abs() < 1e-12
        );
        assert!(resumed.meter().contains("go $0.1400 allow ($0.0700 list)"));
    }

    #[test]
    fn opencode_go_max_cost_usd_enforces_allowance_burn() {
        let _env_guard = OPENCODE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let req_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let req_count_srv = req_count.clone();

        // Each turn burns $0.04 allowance ($0.01 list_cost * 4x, $0 direct cost) and calls bash so the loop keeps running.
        // With max_cost_usd = 0.05, turn 1 ($0.04 < $0.05) continues, turn 2 ($0.08 >= $0.05) triggers stop before turn 3
        // even though list_cost total is only $0.02 (< $0.05) and direct cost is $0.00.
        let srv = thread::spawn(move || {
            for turn in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut clen = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        clen = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; clen];
                let _ = reader.read_exact(&mut body);
                req_count_srv.fetch_add(1, Ordering::SeqCst);

                let resp = json!({
                    "model": "kimi-k3",
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {
                            "role": "assistant",
                            "content": "",
                            "tool_calls": [{
                                "id": format!("call_allow_{turn}"),
                                "type": "function",
                                "function": {"name": "bash", "arguments": "{\"command\":\"echo ok\"}"}
                            }]
                        }
                    }],
                    "usage": {
                        "prompt_tokens": 200,
                        "completion_tokens": 40,
                        "cost": 0,
                        "opencode": {
                            "billing_source": "go-plus",
                            "list_cost": 0.01,
                            "allowance": 0.04
                        }
                    }
                })
                .to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp.len(),
                    resp
                );
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
        });

        let base = format!("http://127.0.0.1:{port}/v1");
        let _restore = EnvRestore::set(&[
            ("NIB_API_BASE", None),
            ("NIB_OPENCODE_GO_API_BASE", Some(&base)),
            ("OPENCODE_API_KEY", Some("sk_allow_budget_test")),
            ("OPENCODE_ROUTER_URL", None),
            ("OPENCODE_ROUTER_TOKEN", None),
        ]);

        let td = TempDir::new("ocgo-max-cost");
        let dir = td.0.join(".nib/agents/budget");
        let mut cfg = defaults();
        cfg["model"] = json!("opencode-go/kimi-k3");
        cfg["max_cost_usd"] = json!(0.05);
        cfg["max_turns"] = json!(10);
        cfg["stream"] = json!(false);
        let mut ag = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "user", "content": "loop"})],
        );
        let rc = ag.run();
        srv.join().unwrap();

        assert_eq!(rc, 2, "expected exit code 2 on max_cost_usd stop");
        assert_eq!(
            req_count.load(Ordering::SeqCst),
            2,
            "should stop right after turn 2 reaches $0.08 allowance >= $0.05"
        );
        assert!((ag.opencode_allowance_usd - 0.08).abs() < 1e-12);
        assert!((ag.api_cost - 0.02).abs() < 1e-12);
        assert_eq!(ag.cost, 0.0);
        let meta: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["status"], "stopped");
        assert_eq!(meta["reason"], "max_cost_usd");
        assert!((meta["opencode_allowance_usd"].as_f64().unwrap() - 0.08).abs() < 1e-12);
        assert!(
            ag.meter().contains("go $0.0800 allow ($0.0200 list)"),
            "meter={}",
            ag.meter()
        );
    }

    #[test]
    fn opencode_router_config_resolution_and_precedence() {
        let td = TempDir::new("oc-router-cfg");
        let env_dir = td.0.join(".config/agent-env");
        fs::create_dir_all(&env_dir).unwrap();
        let env_file = env_dir.join("opencode_router.env");
        fs::write(
            &env_file,
            "# OpenCode router config\nexport OPENCODE_ROUTER_URL=\"http://127.0.0.1:18825/v1\"\nOPENCODE_ROUTER_TOKEN='tok_from_file'\n",
        )
        .unwrap();
        let home_s = td.0.to_string_lossy().into_owned();

        // 1. Auto-loads from ~/.config/agent-env/opencode_router.env when no direct overrides are set
        let (u1, a1, r1) = resolve_opencode_go_target_with(
            &|k| match k {
                "HOME" => Some(home_s.clone()),
                _ => None,
            },
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(u1, "http://127.0.0.1:18825/v1");
        assert_eq!(a1.token, "tok_from_file");
        assert!(r1);

        // 2. NIB_OPENCODE_GO_API_BASE takes precedence over router
        let (u2, a2, r2) = resolve_opencode_go_target_with(
            &|k| match k {
                "HOME" => Some(home_s.clone()),
                "NIB_OPENCODE_GO_API_BASE" => Some("http://127.0.0.1:19999/v1".into()),
                "OPENCODE_API_KEY" => Some("sk_direct_1".into()),
                _ => None,
            },
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(u2, "http://127.0.0.1:19999/v1");
        assert_eq!(a2.token, "sk_direct_1");
        assert!(!r2);

        // 3. OPENCODE_GO_BASE_URL also takes precedence over router
        let (u3, a3, r3) = resolve_opencode_go_target_with(
            &|k| match k {
                "HOME" => Some(home_s.clone()),
                "OPENCODE_GO_BASE_URL" => Some("http://127.0.0.1:19998/v1".into()),
                "OPENCODE_API_KEY" => Some("sk_direct_2".into()),
                _ => None,
            },
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(u3, "http://127.0.0.1:19998/v1");
        assert_eq!(a3.token, "sk_direct_2");
        assert!(!r3);

        // 4. Explicit OPENCODE_API_KEY without OPENCODE_ROUTER_URL uses direct Go endpoint
        let (u4, a4, r4) = resolve_opencode_go_target_with(
            &|k| match k {
                "HOME" => Some(home_s.clone()),
                "OPENCODE_API_KEY" => Some("sk_direct_3".into()),
                _ => None,
            },
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(u4, DEFAULT_OPENCODE_GO_API_BASE);
        assert_eq!(a4.token, "sk_direct_3");
        assert!(!r4);

        // 5. Explicit env OPENCODE_ROUTER_URL overrides OPENCODE_API_KEY and can inherit token from env file
        let (u5, a5, r5) = resolve_opencode_go_target_with(
            &|k| match k {
                "HOME" => Some(home_s.clone()),
                "OPENCODE_API_KEY" => Some("sk_direct_3".into()),
                "OPENCODE_ROUTER_URL" => Some("http://127.0.0.1:18826/v1".into()),
                _ => None,
            },
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(u5, "http://127.0.0.1:18826/v1");
        assert_eq!(a5.token, "tok_from_file");
        assert!(r5);

        // 6. NIB_OPENCODE_ROUTER=0 disables router fallback
        let err_disabled = resolve_opencode_go_target_with(
            &|k| match k {
                "HOME" => Some(home_s.clone()),
                "NIB_OPENCODE_ROUTER" => Some("0".into()),
                _ => None,
            },
            1_700_000_000_000,
        );
        assert!(err_disabled.is_err());

        // 7. Missing OPENCODE_ROUTER_TOKEN surfaces clear error
        let err_notok = resolve_opencode_go_target_with(
            &|k| match k {
                "OPENCODE_ROUTER_URL" => Some("http://127.0.0.1:18827/v1".into()),
                _ => None,
            },
            1_700_000_000_000,
        );
        assert!(err_notok.unwrap_err().contains("OPENCODE_ROUTER_TOKEN"));
    }

    #[test]
    fn opencode_router_headers_telemetry_and_routing_e2e() {
        let _env_guard = OPENCODE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let captured = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let cap_srv = captured.clone();

        let srv = thread::spawn(move || {
            // Turn 1: non-streaming JSON with X-OpenCode-* headers + bash tool call
            // Turn 2: streaming SSE with updated X-OpenCode-* headers + final answer
            for turn in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                let mut clen = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        clen = v.trim().parse().unwrap_or(0);
                    }
                    head.push_str(&line);
                }
                let mut body = vec![0u8; clen];
                reader.read_exact(&mut body).unwrap();
                cap_srv
                    .lock()
                    .unwrap()
                    .push((head, String::from_utf8_lossy(&body).into_owned()));

                if turn == 0 {
                    let resp = json!({
                        "model": "deepseek-v4.1-flash",
                        "choices": [{
                            "finish_reason": "tool_calls",
                            "message": {
                                "role": "assistant",
                                "content": "",
                                "tool_calls": [{
                                    "id": "call_rt_1",
                                    "type": "function",
                                    "function": {"name": "bash", "arguments": "{\"command\":\"echo router-ok\"}"}
                                }]
                            }
                        }],
                        "usage": {
                            "prompt_tokens": 500,
                            "completion_tokens": 50,
                            "cost": 0,
                            "opencode": {
                                "billing_source": "go-plus",
                                "list_cost": 0.001,
                                "allowance": 0.0012
                            }
                        }
                    })
                    .to_string();
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-OpenCode-Account: acct-alpha\r\nX-OpenCode-5h-Pct: 12.50\r\nX-OpenCode-Wk-Pct: 44.20\r\nX-OpenCode-Burn-Multiplier: 1.2\r\nX-OpenCode-Allowance-Usd: 0.0012\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp.len(),
                        resp
                    );
                    let _ = stream.write_all(reply.as_bytes());
                } else {
                    let sse = concat!(
                        "data: {\"model\":\"deepseek-v4.1-flash\",\"choices\":[{\"delta\":{\"content\":\"ROUTER_DONE\"}}]}\n\n",
                        "data: {\"model\":\"deepseek-v4.1-flash\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":600,\"completion_tokens\":20,\"cost\":0,\"opencode\":{\"billing_source\":\"go-plus\",\"list_cost\":0.002,\"allowance\":0.0024}}}\n\n",
                        "data: [DONE]\n\n"
                    );
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-OpenCode-Account: acct-beta\r\nX-OpenCode-5h-Pct: 15.75\r\nX-OpenCode-Wk-Pct: 45.00\r\nX-OpenCode-Burn-Multiplier: 1.2\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        sse.len(),
                        sse
                    );
                    let _ = stream.write_all(reply.as_bytes());
                }
                let _ = stream.flush();
            }
        });

        let td = TempDir::new("oc-router-e2e");
        let router_env = td.0.join("opencode_router.env");
        fs::write(
            &router_env,
            format!(
                "OPENCODE_ROUTER_URL=http://127.0.0.1:{port}/v1\nOPENCODE_ROUTER_TOKEN=router_secret_tok\n"
            ),
        )
        .unwrap();
        let router_env_s = router_env.to_string_lossy().into_owned();
        let _restore = EnvRestore::set(&[
            ("NIB_API_BASE", None),
            ("NIB_OPENCODE_GO_API_BASE", None),
            ("OPENCODE_GO_BASE_URL", None),
            ("OPENCODE_API_KEY", None),
            ("OPENCODE_ROUTER_URL", None),
            ("OPENCODE_ROUTER_TOKEN", None),
            ("NIB_OPENCODE_ROUTER", None),
            ("NIB_OPENCODE_ROUTER_ENV", Some(&router_env_s)),
        ]);

        let dir = td.0.join(".nib/agents/routertest");
        let mut cfg = defaults();
        cfg["model"] = json!("opencode-go/deepseek-v4.1-flash");
        cfg["stream"] = json!(true);
        let mut ag = test_agent(
            dir.clone(),
            cfg.clone(),
            vec![json!({"role": "user", "content": "check router"})],
        );
        let rc = ag.run();
        srv.join().unwrap();

        assert_eq!(rc, 0);
        assert_eq!(ag.msgs.last().unwrap()["content"], "ROUTER_DONE");
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let h0_low = reqs[0].0.to_ascii_lowercase();
        assert!(reqs[0].0.starts_with("POST /v1/chat/completions "));
        assert!(
            h0_low.contains("authorization: bearer router_secret_tok"),
            "headers={}",
            reqs[0].0
        );
        assert!(
            h0_low.contains("x-opencode-session: ses_"),
            "headers={}",
            reqs[0].0
        );
        let b0: Value = serde_json::from_str(&reqs[0].1).unwrap();
        assert_eq!(b0["model"], "deepseek-v4.1-flash");

        assert!((ag.opencode_allowance_usd - 0.0036).abs() < 1e-12);
        assert!((ag.api_cost - 0.003).abs() < 1e-12);
        assert_eq!(ag.opencode_account.as_deref(), Some("acct-beta"));
        assert_eq!(ag.opencode_5h_pct, Some(15.75));
        assert_eq!(ag.opencode_wk_pct, Some(45.0));
        assert_eq!(ag.opencode_burn_multiplier, Some(1.2));

        let meta: Value =
            serde_json::from_str(&fs::read_to_string(dir.join("meta.json")).unwrap()).unwrap();
        assert_eq!(meta["opencode_account"], "acct-beta");
        assert_eq!(meta["opencode_5h_pct"], 15.75);
        assert_eq!(meta["opencode_wk_pct"], 45.0);
        assert_eq!(meta["opencode_burn_multiplier"], 1.2);
        assert!((meta["opencode_allowance_usd"].as_f64().unwrap() - 0.0036).abs() < 1e-12);

        let ev_lines: Vec<Value> = fs::read_to_string(dir.join("events.jsonl"))
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        let asst_events: Vec<&Value> = ev_lines
            .iter()
            .filter(|e| e["kind"] == "assistant")
            .collect();
        assert_eq!(asst_events.len(), 2, "events={asst_events:?}");
        assert_eq!(asst_events[0]["opencode_account"], "acct-alpha");
        assert_eq!(asst_events[0]["opencode_5h_pct"], 12.5);
        assert!(
            (asst_events[0]["opencode_allowance_usd"].as_f64().unwrap() - 0.0012).abs() < 1e-12
        );
        assert_eq!(asst_events[1]["opencode_account"], "acct-beta");
        assert_eq!(asst_events[1]["opencode_5h_pct"], 15.75);
        assert!(
            (asst_events[1]["opencode_allowance_usd"].as_f64().unwrap() - 0.0024).abs() < 1e-12
        );

        // Resume restores opencode_account and opencode_5h_pct from meta.json
        let resumed = open_agent(&td.0, dir, false, cfg, None, false, false).unwrap();
        assert_eq!(resumed.opencode_account.as_deref(), Some("acct-beta"));
        assert_eq!(resumed.opencode_5h_pct, Some(15.75));
        assert!((resumed.opencode_allowance_usd - 0.0036).abs() < 1e-12);
    }

    fn sail_models_listing() -> Value {
        json!({"object": "list", "data": [
            {"id": "deepseek-ai/DeepSeek-V4.1-Flash-1017", "pricing_usd_per_million_tokens": {"flex": {"input": 9.0, "cached_input": 9.0, "output": 9.0}}},
            {"id": SAIL_DEFAULT_MODEL, "pricing_usd_per_million_tokens": {
                "asap": {"input": 0.09, "cached_input": 0.006, "output": 0.3},
                "flex": {"input": 0.05, "cached_input": 0, "output": 0.15}
            }}
        ]})
    }

    #[test]
    fn sail_model_routing_defaults_to_sail_flex() {
        let none: Vec<CustomProvider> = vec![];
        let env_with = |keys: &'static [&'static str]| move |k: &str| keys.contains(&k);
        // Default model goes to Sail even when OpenRouter or NIB_API_KEY are present.
        let mut cfg = defaults_with(&|_| None);
        cfg["model"] = json!(SAIL_DEFAULT_MODEL);
        resolve_provider_with(
            &mut cfg,
            &env_with(&["OPENROUTER_API_KEY", "NIB_API_KEY", "SAIL_API_KEY"]),
            &none,
        );
        assert_eq!(cfg["api_base"], DEFAULT_SAIL_API_BASE);
        assert_eq!(cfg["api_key_env"], SAIL_API_KEY_ENV);
        assert_eq!(cfg["api_format"], "sail");
        // Case-insensitive id and the sail/ prefix.
        assert_eq!(
            sail_model_name("deepseek-ai/deepseek-v4.1-flash-1214").as_deref(),
            Some(SAIL_DEFAULT_MODEL)
        );
        assert_eq!(
            sail_model_name("sail/zai-org/GLM-5").as_deref(),
            Some("zai-org/GLM-5")
        );
        assert_eq!(sail_model_name("deepseek/deepseek-v4.1-flash"), None);
        // An explicit API base (a router) still wins for the bare model id.
        let mut cfg = defaults_with(&|_| None);
        cfg["model"] = json!(SAIL_DEFAULT_MODEL);
        cfg["api_base"] = json!("http://127.0.0.1:9/v1");
        cfg["_explicit_api_base"] = json!(true);
        resolve_provider_with(&mut cfg, &env_with(&["SAIL_API_KEY"]), &none);
        assert_eq!(cfg["api_format"], "openai");
        // Switching away from the Sail model drops the Sail endpoint.
        let mut cfg = defaults_with(&|_| None);
        cfg["model"] = json!(SAIL_DEFAULT_MODEL);
        resolve_provider_with(
            &mut cfg,
            &env_with(&["SAIL_API_KEY", "ANTHROPIC_API_KEY"]),
            &none,
        );
        cfg["model"] = json!("claude-sonnet-5");
        resolve_provider_with(
            &mut cfg,
            &env_with(&["SAIL_API_KEY", "ANTHROPIC_API_KEY"]),
            &none,
        );
        assert_eq!(cfg["api_format"], "anthropic");
        assert_eq!(cfg["api_base"], "https://api.anthropic.com/v1");
    }

    #[test]
    fn sail_input_keeps_transcript_order_reasoning_and_tool_pairs() {
        let msgs = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "go"}),
            json!({"role": "assistant", "content": "", "reasoning_content": "think",
                   "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}}]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": "a.txt"}),
            json!({"role": "assistant", "content": "done"}),
        ];
        let items = sail_input_from_chat(&msgs, true);
        let kinds: Vec<String> = items
            .iter()
            .map(|i| {
                format!(
                    "{}:{}",
                    i["type"].as_str().unwrap(),
                    i["role"].as_str().unwrap_or("")
                )
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "message:system",
                "message:user",
                "reasoning:",
                "function_call:",
                "function_call_output:",
                "message:assistant"
            ]
        );
        assert_eq!(items[2]["content"][0]["text"], "think");
        assert_eq!(items[3]["call_id"], "c1");
        assert_eq!(items[4]["output"], "a.txt");
        // A longer transcript only appends items: the earlier input is an exact prefix.
        let mut more = msgs.clone();
        more.push(json!({"role": "user", "content": "next"}));
        let items2 = sail_input_from_chat(&more, true);
        assert_eq!(&items2[..items.len()], &items[..]);
        assert!(sail_input_from_chat(&msgs, false)
            .iter()
            .all(|i| i["type"] != "reasoning"));
        // Non-JSON arguments from old transcripts are wrapped so Sail accepts them.
        let bad = vec![json!({"role": "assistant", "content": "", "tool_calls": [
            {"id": "x", "type": "function", "function": {"name": "bash", "arguments": "{\"command\": \"ls"}},
            {"id": "y", "type": "function", "function": {"name": "bash", "arguments": ""}}]})];
        let items = sail_input_from_chat(&bad, true);
        assert_eq!(
            serde_json::from_str::<Value>(items[0]["arguments"].as_str().unwrap()).unwrap()
                ["raw_arguments"],
            "{\"command\": \"ls"
        );
        assert_eq!(items[1]["arguments"], "{}");
        let img = |u: &str| json!({"type": "image_url", "image_url": {"url": u}});
        let many: Vec<Value> = (0..8).map(|i| json!({"role": "user", "content": [img(&format!("data:image/png;base64,{i}"))]})).collect();
        let mut items = sail_input_from_chat(&many, true);
        sail_limit_images(&mut items, 6);
        let kept: Vec<&Value> = items
            .iter()
            .map(|i| &i["content"][0])
            .filter(|p| p["type"] == "input_image")
            .collect();
        assert_eq!(kept.len(), 6);
        assert_eq!(items[0]["content"][0]["type"], "input_text");
        assert_eq!(
            items[7]["content"][0]["image_url"],
            "data:image/png;base64,7"
        );
    }

    #[test]
    fn sail_cost_and_price_table() {
        let p =
            sail_prices_from_models(&sail_models_listing(), SAIL_DEFAULT_MODEL, "flex").unwrap();
        assert_eq!(p, (0.05, 0.0, 0.15));
        assert_eq!(
            sail_prices_from_models(&sail_models_listing(), "nope", "flex"),
            None
        );
        // 1M uncached in + 2M cached + 1M out.
        let c = sail_turn_cost((0.034, 0.009, 0.46), 3_000_000, 2_000_000, 1_000_000);
        assert!((c - (0.034 + 0.018 + 0.46)).abs() < 1e-12);
        let resp = json!({
            "id": "resp_1", "status": "completed", "service_tier": "flex", "model": SAIL_DEFAULT_MODEL,
            "output": [
                {"type": "reasoning", "summary": [{"type": "summary_text", "text": ""}], "content": [{"type": "reasoning_text", "text": "hmm"}]},
                {"type": "function_call", "call_id": "call_1", "name": "bash", "arguments": "{\"command\":\"echo hi\"}"}
            ],
            "usage": {"input_tokens": 5558, "input_tokens_details": {"cached_tokens": 5376}, "output_tokens": 12,
                      "output_tokens_details": {"reasoning_tokens": 6}, "total_tokens": 5570}
        });
        let v = sail_response_to_chat(&resp, (0.05, 0.0, 0.15), 1234).unwrap();
        assert_eq!(v["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(v["choices"][0]["message"]["reasoning_content"], "hmm");
        assert_eq!(v["choices"][0]["message"]["tool_calls"][0]["id"], "call_1");
        assert_eq!(v["usage"]["prompt_tokens_details"]["cached_tokens"], 5376);
        let want = 182.0 * 0.05 / 1e6 + 12.0 * 0.15 / 1e6;
        assert!((v["usage"]["cost_usd"].as_f64().unwrap() - want).abs() < 1e-15);
        assert_eq!(v["usage"]["sail"]["service_tier"], "flex");
        let (cost, api, _, basis) = compute_turn_cost_full(
            &defaults(),
            SAIL_DEFAULT_MODEL,
            &v["usage"],
            5558,
            5376,
            12,
            None,
        );
        assert_eq!(basis, "sail_flex");
        assert!((cost - want).abs() < 1e-15 && (api - want).abs() < 1e-15);
        assert!(
            sail_retryable_status(503) && sail_retryable_status(429) && sail_retryable_status(409)
        );
        assert!(
            !sail_retryable_status(400)
                && !sail_retryable_status(401)
                && !sail_retryable_status(404)
        );
    }

    fn sail_test_agent(tag: &str, base: &str, task: &str) -> (TempDir, PathBuf, Agent) {
        let tmp = TempDir::new(tag);
        let dir = tmp.0.join("main");
        fs::create_dir_all(dir.join("inbox")).unwrap();
        fs::create_dir_all(dir.join("out")).unwrap();
        let mut cfg = defaults();
        cfg["model"] = json!(SAIL_DEFAULT_MODEL);
        cfg["api_base"] = json!(base);
        cfg["api_format"] = json!("sail");
        cfg["api_key_env"] = json!("NIB_TEST_SAIL_KEY_UNSET");
        cfg["sail_poll_initial_ms"] = json!(1);
        cfg["sail_poll_max_ms"] = json!(2);
        let agent = test_agent(
            dir.clone(),
            cfg,
            vec![json!({"role": "user", "content": task})],
        );
        (tmp, dir, agent)
    }

    #[test]
    fn sail_flex_background_poll_tool_loop_retry_and_meter() {
        let usage = |i: u64, c: u64, o: u64| json!({"input_tokens": i, "input_tokens_details": {"cached_tokens": c}, "output_tokens": o, "total_tokens": i + o});
        let (base, rx, handle) = spawn_mock_http_with_headers(vec![
            // Turn 1: capacity miss, then queued -> in_progress -> completed with a tool call.
            (
                503,
                vec![("Retry-After", "1")],
                json!({"error": {"type": "server_error", "code": "model_capacity_unavailable", "message": "busy"}}),
            ),
            (
                202,
                vec![],
                json!({"id": "resp_a", "status": "queued", "service_tier": "flex"}),
            ),
            (
                200,
                vec![],
                json!({"id": "resp_a", "status": "in_progress"}),
            ),
            (
                200,
                vec![],
                json!({"id": "resp_a", "status": "completed", "service_tier": "flex", "model": SAIL_DEFAULT_MODEL,
                "output": [
                    {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "run it"}]},
                    {"type": "function_call", "call_id": "call_a", "name": "bash", "arguments": "{\"command\":\"echo sail_ok\"}"}
                ],
                "usage": usage(1000, 0, 20)}),
            ),
            (200, vec![], sail_models_listing()),
            // Turn 2: a failed generation is resubmitted, then completes from cache.
            (202, vec![], json!({"id": "resp_b", "status": "queued"})),
            (
                200,
                vec![],
                json!({"id": "resp_b", "status": "failed", "error": {"message": "worker lost"}}),
            ),
            (
                202,
                vec![],
                json!({"id": "resp_c", "status": "completed", "service_tier": "flex",
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "finished"}]}],
                "usage": usage(1100, 1000, 5)}),
            ),
        ]);
        let (_tmp, dir, mut agent) = sail_test_agent("sail-run", &base, "run echo");
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();
        let mut reqs = vec![];
        while let Ok(r) = rx.try_recv() {
            reqs.push(r);
        }
        let lines: Vec<&str> = reqs.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "POST /v1/responses HTTP/1.1",
                "POST /v1/responses HTTP/1.1",
                "GET /v1/responses/resp_a HTTP/1.1",
                "GET /v1/responses/resp_a HTTP/1.1",
                "GET /v1/models HTTP/1.1",
                "POST /v1/responses HTTP/1.1",
                "GET /v1/responses/resp_b HTTP/1.1",
                "POST /v1/responses HTTP/1.1",
            ]
        );
        let idem = |h: &str| {
            h.lines()
                .find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case("idempotency-key"))
                        .map(|(_, v)| v.trim().to_string())
                })
                .unwrap()
        };
        // Same key across a create retry; a fresh key after a failed generation.
        assert_eq!(idem(&reqs[0].2), idem(&reqs[1].2));
        assert_ne!(idem(&reqs[5].2), idem(&reqs[7].2));
        let b1 = &reqs[1].1;
        assert_eq!(b1["background"], true);
        assert_eq!(b1["service_tier"], "flex");
        assert_eq!(b1["model"], SAIL_DEFAULT_MODEL);
        assert_eq!(b1["input"][0]["role"], "system");
        assert!(b1["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "bash"));
        assert!(b1.get("stream").is_none());
        let b2 = &reqs[7].1;
        assert_eq!(b1["prompt_cache_key"], b2["prompt_cache_key"]);
        // Turn 2 input starts with turn 1 input (stable prefix), then reasoning, call and result.
        let in1 = b1["input"].as_array().unwrap();
        let in2 = b2["input"].as_array().unwrap();
        assert_eq!(&in2[..in1.len()], &in1[..]);
        assert_eq!(in2[in1.len()]["type"], "reasoning");
        assert_eq!(in2[in1.len() + 1]["call_id"], "call_a");
        assert!(in2[in1.len() + 2]["output"]
            .as_str()
            .unwrap()
            .contains("sail_ok"));
        // Meter: live flex prices from /v1/models, cached tokens at the cache-read rate.
        let want = 1000.0 * 0.05 / 1e6 + 20.0 * 0.15 / 1e6 + 100.0 * 0.05 / 1e6 + 5.0 * 0.15 / 1e6;
        assert!((agent.cost - want).abs() < 1e-15, "cost {}", agent.cost);
        assert_eq!(agent.cost_basis, "sail_flex");
        assert_eq!(agent.tok_cached, 1000);
        let ev = fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
        assert!(ev.contains("\"sail_response\""), "events: {ev}");
        let meta = read_meta(&dir);
        assert_eq!(meta["status"], "stopped");
        // Timing split: every field present, parts never exceed the whole.
        let t = |k: &str| {
            meta[k]
                .as_u64()
                .unwrap_or_else(|| panic!("{k} missing: {meta}"))
        };
        assert_eq!(t("turns_n"), 2);
        assert!(t("time_queue_ms") <= t("time_model_ms"));
        assert!(t("time_model_ms") + t("time_tool_ms") <= t("time_active_ms"));
        assert_eq!(Timing::from_meta(&meta).model_ms, t("time_model_ms"));
    }

    #[test]
    fn sail_flex_in_progress_stall_resubmits() {
        let usage = |i: u64, c: u64, o: u64| json!({"input_tokens": i, "input_tokens_details": {"cached_tokens": c}, "output_tokens": o, "total_tokens": i + o});
        let (base, rx, handle) = spawn_mock_http_with_headers(vec![
            (202, vec![], json!({"id": "resp_stuck", "status": "queued", "service_tier": "flex"})),
            (200, vec![], json!({"id": "resp_stuck", "status": "in_progress"})),
            (
                202,
                vec![],
                json!({"id": "resp_ok", "status": "completed", "service_tier": "flex", "model": SAIL_DEFAULT_MODEL,
                "output": [{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "ok"}]}],
                "usage": usage(1000, 0, 5)}),
            ),
            (200, vec![], sail_models_listing()),
        ]);
        let (_tmp, dir, mut agent) = sail_test_agent("sail-inprog", &base, "hi");
        // 0s: abandon an in_progress job as soon as the first poll reports it.
        agent.cfg["sail_in_progress_timeout_s"] = json!(0);
        let (v, _) = agent.call_model().expect("call_model should resubmit");
        handle.join().unwrap();
        assert_eq!(v["choices"][0]["message"]["content"], "ok");
        let mut reqs = vec![];
        while let Ok(r) = rx.try_recv() {
            reqs.push(r);
        }
        let lines: Vec<&str> = reqs.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(
            lines,
            vec![
                "POST /v1/responses HTTP/1.1",
                "GET /v1/responses/resp_stuck HTTP/1.1",
                "POST /v1/responses HTTP/1.1",
                "GET /v1/models HTTP/1.1",
            ]
        );
        let idem = |h: &str| {
            h.lines()
                .find_map(|l| {
                    l.split_once(':')
                        .filter(|(k, _)| k.eq_ignore_ascii_case("idempotency-key"))
                        .map(|(_, v)| v.trim().to_string())
                })
                .unwrap()
        };
        // The resubmission is a fresh generation with a fresh key.
        assert_ne!(idem(&reqs[0].2), idem(&reqs[2].2));
        let ev = fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
        assert!(ev.contains("still in_progress after 0s"), "events: {ev}");
        assert!(ev.contains("\"model_error\""), "events: {ev}");
    }

    #[test]
    fn timing_carries_across_runs_from_meta() {
        let meta = json!({"time_active_ms": 50, "time_model_ms": 30, "time_queue_ms": 7, "time_tool_ms": 9});
        let t = Timing::from_meta(&meta);
        assert_eq!(
            t,
            Timing {
                active_prev_ms: 50,
                model_ms: 30,
                queue_ms: 7,
                tool_ms: 9
            }
        );
        assert_eq!(Timing::from_meta(&json!({})), Timing::default());
    }

    #[test]
    fn sail_bad_request_fails_once_without_fallback() {
        let (base, rx, handle) = spawn_mock_http(vec![(
            400,
            json!({"error": {"message": "flex requires background"}}),
        )]);
        let (_tmp, _dir, mut agent) = sail_test_agent("sail-400", &base, "hi");
        let err = agent.call_model().unwrap_err();
        handle.join().unwrap();
        assert!(err.starts_with("HTTP 400:"), "{err}");
        assert_eq!(rx.try_iter().count(), 1);
    }

    /// Live: one short prompt on Sail flex. Run with
    /// `SAIL_API_KEY=... cargo test sail_live_smoke -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn sail_live_smoke() {
        if env::var(SAIL_API_KEY_ENV).map_or(true, |k| k.is_empty()) {
            panic!("set SAIL_API_KEY");
        }
        let tmp = TempDir::new("sail-live");
        let dir = tmp.0.join("main");
        let mut cfg = defaults();
        cfg["model"] = json!(SAIL_DEFAULT_MODEL);
        cfg["api_base"] = json!(DEFAULT_SAIL_API_BASE);
        cfg["api_key_env"] = json!(SAIL_API_KEY_ENV);
        cfg["api_format"] = json!("sail");
        cfg["no_tools"] = json!(true);
        cfg["max_output_tokens"] = json!(64);
        cfg["reasoning_effort"] = json!("none");
        let mut agent = test_agent(
            dir,
            cfg,
            vec![json!({"role": "user", "content": "Reply with just the word: pong"})],
        );
        agent.retry_base_ms = 1000;
        let t0 = Instant::now();
        let (v, _) = agent.call_model().expect("sail call");
        let u = &v["usage"];
        println!(
            "SAIL_SMOKE latency_ms={} tier={} in={} cached={} out={} cost_usd={:.9} price_source={} text={:?}",
            t0.elapsed().as_millis(),
            u["sail"]["service_tier"],
            u["prompt_tokens"],
            u["prompt_tokens_details"]["cached_tokens"],
            u["completion_tokens"],
            u["cost_usd"].as_f64().unwrap_or(-1.0),
            u["sail"]["price_source"],
            v["choices"][0]["message"]["content"]
        );
        assert_eq!(u["sail"]["service_tier"], "flex");
        assert!(v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .to_lowercase()
            .contains("pong"));
        assert!(u["cost_usd"].as_f64().unwrap() > 0.0);
    }

    #[test]
    fn advisor_cfg_respects_model_editions() {
        let mut cfg = defaults();
        cfg["advisor"] = json!({"bridge": "http://127.0.0.1:18796", "model": "agy/gemini-4-neon"});
        cfg["editions"] = json!({"driver": "api/deepseek-v4.1-flash-1214", "advisors": [
            {"model": "agy/gemini-4-neon", "seat": "agy", "subscription": "Antigravity"},
            {"model": "claude/claude-mythos-5-2", "seat": "claude-ultra", "subscription": "Claude Ultra"}]});
        let a = advisor_cfg_with(&cfg, &|_| None).unwrap();
        assert_eq!(a.seat, "agy");
        let env = |k: &str| match k {
            "NIB_ADVISOR_MODEL" => Some("claude/claude-mythos-5-2".to_string()),
            _ => None,
        };
        assert_eq!(advisor_cfg_with(&cfg, &env).unwrap().seat, "claude-ultra");
        let codex = |k: &str| match k {
            "NIB_ADVISOR_MODEL" => Some("codex/gpt-6.3-astra".to_string()),
            _ => None,
        };
        assert_eq!(advisor_cfg_with(&cfg, &codex), None);
    }

    #[test]
    fn advisor_cfg_from_config_and_env() {
        let mut cfg = defaults();
        assert_eq!(advisor_cfg_with(&cfg, &|_| None), None);
        cfg["advisor"] = json!({"bridge": "http://127.0.0.1:18796", "model": "claude-sonnet-5-5", "budget_usd": 2.5,
                                "learn": "/opt/advisor_learn.py"});
        let a = advisor_cfg_with(&cfg, &|_| None).unwrap();
        assert_eq!(
            (a.seat.as_str(), a.org.as_str(), a.budget_usd),
            ("claude-sonnet-5-5", "nib", 2.5)
        );
        assert_eq!(a.learn, vec!["python3", "/opt/advisor_learn.py"]);
        let env = |k: &str| match k {
            "NIB_ADVISOR_SEAT" => Some("claude".to_string()),
            "NIB_ADVISOR_BUDGET_USD" => Some("0.5".to_string()),
            "NIB_ORG" => Some("secbot".to_string()),
            _ => None,
        };
        let a = advisor_cfg_with(&cfg, &env).unwrap();
        assert_eq!(
            (a.seat.as_str(), a.org.as_str(), a.budget_usd),
            ("claude", "secbot", 0.5)
        );
        assert!(
            (advisor_api_cost(
                "claude-sonnet-5-5",
                &json!({"prompt_tokens": 1_000_000, "completion_tokens": 100_000})
            )
            .unwrap()
                - 3.0)
                .abs()
                < 1e-9
        );
        assert_eq!(sh_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn advisor_tool_on_sail_driver_meters_and_budgets() {
        let usage = json!({"input_tokens": 500, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 10});
        let (base, rx, handle) = spawn_mock_http(vec![
            (
                202,
                json!({"id": "r1", "status": "completed", "service_tier": "flex", "output": [
                {"type": "function_call", "call_id": "adv1", "name": "advisor",
                 "arguments": "{\"question\":\"Ship it?\",\"decision_type\":\"verdict\",\"proposal\":\"yes\",\"context\":\"tests pass\"}"}],
                "usage": usage}),
            ),
            (200, sail_models_listing()),
            (
                200,
                json!({"choices": [{"message": {"role": "assistant", "content": "Yes, ship."}}],
                         "usage": {"prompt_tokens": 1000, "completion_tokens": 100}}),
            ),
            (
                202,
                json!({"id": "r2", "status": "completed", "output": [
                {"type": "message", "content": [{"type": "output_text", "text": "shipped"}]}], "usage": usage}),
            ),
        ]);
        let (_tmp, dir, mut agent) = sail_test_agent("advisor-run", &base, "decide");
        agent.cfg["advisor"] = json!({"bridge": base.trim_end_matches("/v1"), "model": "claude-sonnet-5-5", "seat": "claude", "budget_usd": 0.004});
        assert!(agent
            .openai_tools()
            .iter()
            .any(|t| t["function"]["name"] == "advisor"));
        assert_eq!(agent.run(), 0);
        handle.join().unwrap();
        let reqs: Vec<_> = rx.try_iter().collect();
        assert!(reqs[2].0.starts_with("POST /v1/chat/completions"));
        assert_eq!(reqs[2].1["model"], "claude-sonnet-5-5");
        let prompt = reqs[2].1["messages"][0]["content"].as_str().unwrap();
        assert!(
            prompt.contains("Ship it?") && prompt.contains("tests pass") && !prompt.contains("yes")
        );
        assert!(reqs[0].1["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "advisor"));
        let tool_out = agent.msgs.iter().find(|m| m["role"] == "tool").unwrap()["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(
            tool_out.contains("Yes, ship.") && tool_out.contains("claude/claude-sonnet-5-5"),
            "{tool_out}"
        );
        // 1000 in at $2/M + 100 out at $10/M = $0.003, API-equivalent.
        assert!((agent.advisor_spent_usd() - 0.003).abs() < 1e-12);
        assert_eq!(
            read_meta(&dir)["by_model"]["advisor:claude-sonnet-5-5"]["turns"],
            1
        );
        assert!(fs::read_to_string(dir.join("events.jsonl"))
            .unwrap()
            .contains("\"advisor\""));
        // A second call past the budget never reaches the seat.
        agent
            .by_model
            .get_mut("advisor:claude-sonnet-5-5")
            .unwrap()
            .api_cost_usd = 0.004;
        let out =
            agent.advisor_call(&json!({"question": "q", "decision_type": "plan", "proposal": "p"}));
        assert!(out.contains("budget exhausted"), "{out}");
        assert!(agent
            .advisor_call(&json!({"question": "q", "decision_type": "plan"}))
            .starts_with("error:"));
        assert!(agent
            .advisor_call(&json!({"question": "q", "decision_type": "../x", "proposal": "p"}))
            .starts_with("error:"));
    }

    #[cfg(unix)]
    #[test]
    fn advisor_logs_through_advisor_learn_and_honors_audit_skip() {
        let tmp = TempDir::new("advisor-learn");
        let script = tmp.0.join("fake_learn.sh");
        let log = tmp.0.join("args.txt");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {log}\nfor a in \"$@\"; do case \"$a\" in @*) cat \"${{a#@}}\" >> {log};; esac; done\ncat >> {log}\necho '{{\"pair_id\":\"p1\",\"called\":false,\"answer\":\"yes\",\"source\":\"proposal\",\"policy\":{{\"mode\":\"audit\",\"agree\":28,\"n\":30,\"call\":false}}}}'\n",
                log = log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let (_t2, _dir, mut agent) =
            sail_test_agent("advisor-learn-agent", "http://127.0.0.1:9/v1", "x");
        agent.cfg["advisor"] = json!({"bridge": "http://127.0.0.1:9", "model": "claude-sonnet-5-5", "org": "secbot",
                                      "learn": [script.to_string_lossy()]});
        let out = agent.advisor_call(&json!({"question": "Is it critical?", "decision_type": "verdict", "proposal": "yes, RCE"}));
        assert!(
            out.contains("skipped by audit sampling")
                && out.contains("audit 28/30")
                && out.contains("yes, RCE"),
            "{out}"
        );
        let logged = fs::read_to_string(&log).unwrap();
        for want in [
            "ask",
            "--org\nsecbot",
            "--type\nverdict",
            "--advisor\nclaude-sonnet-5-5",
            "--situation\n-",
            "__advisor-relay",
            "yes, RCE",
            "Is it critical?",
        ] {
            assert!(logged.contains(want), "missing {want:?} in {logged}");
        }
        assert_eq!(agent.advisor_spent_usd(), 0.0);
    }

    // Linux-only: an open write fd on an executable makes execve fail with
    // ETXTBSY; macOS and the BSDs do not have that rule.
    #[cfg(target_os = "linux")]
    #[test]
    fn spawn_retry_succeeds_after_etxtbsy() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TempDir::new("etxtbsy");
        let script = tmp.0.join("busy.sh");
        fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        // An open write fd on the script makes exec fail with ETXTBSY.
        let hold = fs::OpenOptions::new().write(true).open(&script).unwrap();
        let mut plain = Command::new(&script);
        let err = plain.spawn().unwrap_err();
        assert!(is_text_file_busy(&err), "expected ETXTBSY, got {err}");
        let closer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            drop(hold);
        });
        let mut c = Command::new(&script);
        let mut child = spawn_retry_text_busy(&mut c).expect("retry should succeed");
        let _ = child.wait();
        closer.join().unwrap();
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn text_file_busy_only_matches_etxtbsy() {
        assert!(is_text_file_busy(&io::Error::from_raw_os_error(26)));
        assert!(!is_text_file_busy(&io::Error::from_raw_os_error(27)));
    }

    // ---- cross-box stray guard (#85) follow-ups ----

    fn guard_tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "nib-guard-unit-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn owners_map_owner_in_reads_flat_wrapped_and_object_entries() {
        let flat = r#"{"staff-ceo":"sb_ade54221","nib-ceo":" sb_e66752e6 ","empty":""}"#;
        assert_eq!(owners_map_owner_in(flat, "staff-ceo").as_deref(), Some("sb_ade54221"));
        assert_eq!(owners_map_owner_in(flat, "nib-ceo").as_deref(), Some("sb_e66752e6"));
        assert_eq!(owners_map_owner_in(flat, "empty"), None);
        assert_eq!(owners_map_owner_in(flat, "missing"), None);
        let wrapped = r#"{"owners":{"a":{"box":"sb_1"},"b":"sb_2","c":{"sailbox":"sb_3"},"_meta":1}}"#;
        assert_eq!(owners_map_owner_in(wrapped, "a").as_deref(), Some("sb_1"));
        assert_eq!(owners_map_owner_in(wrapped, "b").as_deref(), Some("sb_2"));
        assert_eq!(owners_map_owner_in(wrapped, "c").as_deref(), Some("sb_3"));
        assert_eq!(owners_map_owner_in("not json", "a"), None);
    }

    #[test]
    fn same_box_matches_full_and_short_ids_only() {
        assert!(same_box("sb_e66752e6", "sb_e66752e6-2e4e-4e0f-94b6-c1f93bd0bedb"));
        assert!(same_box("sb_e66752e6-2e4e-4e0f-94b6-c1f93bd0bedb", "sb_e66752e6"));
        assert!(!same_box("sb_e66752e6", "sb_ade54221-41ea"));
        assert!(!same_box("", ""));
        assert!(!same_box("", "sb_e66752e6"));
    }

    #[test]
    fn meta_box_owner_reads_box_fields() {
        let root = guard_tmp("meta");
        let dir = root.join("agents").join("x");
        fs::create_dir_all(&dir).unwrap();
        assert!(meta_box_owner(&dir).is_none());
        fs::write(dir.join("meta.json"), r#"{"model":"m"}"#).unwrap();
        assert!(meta_box_owner(&dir).is_none());
        fs::write(dir.join("meta.json"), r#"{"box":" sb_ade54221 "}"#).unwrap();
        assert_eq!(meta_box_owner(&dir).as_deref(), Some("sb_ade54221"));
        fs::write(dir.join("meta.json"), r#"{"sailbox_id":"sb_1"}"#).unwrap();
        assert_eq!(meta_box_owner(&dir).as_deref(), Some("sb_1"));
        fs::write(dir.join("meta.json"), "not json").unwrap();
        assert!(meta_box_owner(&dir).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cross_box_refusal_covers_owners_map_meta_stamp_and_off_cases() {
        let root = guard_tmp("refusal");
        let owners = root.join("owners.json");
        fs::write(&owners, r#"{"staff-ceo":"sb_ade54221","nib-ceo":"sb_e66752e6"}"#).unwrap();
        let me = "sb_e66752e6-2e4e-4e0f-94b6-c1f93bd0bedb";
        // owned elsewhere, no local dir
        let msg = cross_box_refusal("staff-ceo", None, me, &owners).unwrap();
        assert_eq!(msg, foreign_owner_message("staff-ceo", "sb_ade54221", me));
        // owned here (short vs full), not in map, unknown self box, missing map
        assert!(cross_box_refusal("nib-ceo", None, me, &owners).is_none());
        assert!(cross_box_refusal("hub-guard", None, me, &owners).is_none());
        assert!(cross_box_refusal("staff-ceo", None, "", &owners).is_none());
        assert!(cross_box_refusal("staff-ceo", None, me, &root.join("absent.json")).is_none());
        // local dir copied from another box: meta stamp refuses even for a name not in the map
        let stray = root.join("agents").join("hub-guard");
        fs::create_dir_all(&stray).unwrap();
        fs::write(stray.join("meta.json"), r#"{"box":"sb_ade54221"}"#).unwrap();
        let copied = cross_box_refusal("hub-guard", Some(&stray), me, &owners).unwrap();
        assert_eq!(copied, copied_dir_message("hub-guard", "sb_ade54221", me));
        // same-box stamp (short id) is fine
        fs::write(stray.join("meta.json"), r#"{"box":"sb_e66752e6"}"#).unwrap();
        assert!(cross_box_refusal("hub-guard", Some(&stray), me, &owners).is_none());
        let _ = fs::remove_dir_all(&root);
    }

}
