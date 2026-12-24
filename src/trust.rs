//! What a project folder may decide only after a person has said yes once: programs nib starts, the
//! server and key a conversation goes to, limits. A cloned or unpacked project brings its own `.nib`
//! and `.mcp.json`; nobody here wrote them. The home's own files need no question.
use super::{
    agents_dir_in, collect_skill_files, defaults_with, home_dir, load_config_in, own_exe, read_wake_state, runtime_env_var, same_path,
    same_server, server_of, sha256_hex, write_atomic, Flock, REAP_RESUME_REASON, SERVER_CMD, SERVER_FILE, START_FILE,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::{self, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::{env, fs};

/// Settings of a project's config.json that need no question. Every other one does, new ones too.
const HARMLESS: [&str; 12] = [
    "model", "reasoning_effort", "tail_effort", "tail_effort_turn", "context_window", "context_warn_pct",
    "max_output_tokens", "output_max_chars", "stream", "prompt_cache", "send_reasoning", "no_tools",
];
/// 0 = no limit. A project that only makes nib more careful needs no question.
const LIMITS: [&str; 3] = ["max_turns", "max_cost_usd", "max_minutes"];
const CONFIG: &str = ".nib/config.json";
const MCP: [&str; 2] = [".mcp.json", ".agents/mcp-settings.json"];
const SKILLS: [&str; 3] = [".agents/skills", ".claude/skills", ".nib/skills"];

const NO_HOME: &str = "where the home cannot be written, set NIB_TRUST_PROJECT=1";

/// One thing the project asks for. The person's yes is kept as its checksum, so another setting, another
/// order or other spaces in the same file ask nothing again.
struct Claim {
    line: String,
    sum: String,
}

fn claim(line: String, what: &[&str]) -> Claim {
    Claim { line, sum: sha256_hex(what.join("\0").as_bytes()) }
}

fn what_it_does(key: &str) -> &'static str {
    match key {
        "api_base" | "api_format" => "where your text goes",
        "api_key_env" => "which of your API keys goes there",
        "model_cmd" | "shell" | "advisor" => "a program nib runs",
        k if LIMITS.contains(&k) || k.contains("timeout") => "a limit",
        _ => "a setting",
    }
}

/// Does this setting change nothing against the home's own value (else nib's), or only tighten a limit?
fn asks_nothing(key: &str, v: &Value, home: &Value, own: &Value) -> bool {
    let without = home.get(key).unwrap_or(&own[key]);
    let (new, old) = (v.as_f64().unwrap_or(0.0), without.as_f64().unwrap_or(0.0));
    let same = v == without || (v.is_number() && without.is_number() && new == old); // 0 and 0.0
    HARMLESS.contains(&key) || same || (LIMITS.contains(&key) && new > 0.0 && (old <= 0.0 || new <= old))
}

fn json_file(path: &Path) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn real(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// Known only to this home: with it nib signs the server and launcher it writes down for an agent.
/// A file that came with a project cannot have the signature, a moved or copied one keeps it.
/// `Ok(None)`: there is none yet, so nib has not signed anything here.
fn secret() -> Result<Option<String>, String> {
    let path = home_dir().ok_or("there is no home folder")?.join(".config/nib/secret");
    match fs::read_to_string(&path) {
        Ok(s) if s.len() >= 64 => Ok(Some(s)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
        Ok(_) => Err(format!("{} cannot be read", path.display())),
    }
}

/// Only for signing: looking at a project writes nothing.
fn secret_or_new() -> Result<String, String> {
    if let Some(s) = secret()? {
        return Ok(s);
    }
    let path = home_dir().ok_or("there is no home folder")?.join(".config/nib/secret");
    let fail = |e: io::Error| format!("{}: {e}", path.display());
    path.parent().map_or(Ok(()), fs::create_dir_all).map_err(fail)?;
    let mut raw = [0u8; 32];
    #[allow(deprecated)]
    let random = rustls::crypto::ring::default_provider().secure_random;
    random.fill(&mut raw).map_err(|_| "this system gives no random numbers")?;
    let new = path.with_extension(format!("tmp{}", std::process::id()));
    let mut how = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    how.write(true).create(true).truncate(true).open(&new).and_then(|mut f| f.write_all(sha256_hex(&raw).as_bytes())).map_err(fail)?;
    // Two first starts at once: one secret. `hard_link` does not replace a file that is there.
    let _ = fs::hard_link(&new, &path);
    if !path.exists() {
        let _ = fs::rename(&new, &path);
    }
    let _ = fs::remove_file(&new);
    secret()?.ok_or_else(|| format!("{} cannot be written", path.display()))
}

fn signature(record: &Value, secret: &str) -> String {
    let mut plain = record.clone();
    plain.as_object_mut().map(|o| o.remove("signature"));
    sha256_hex(format!("{secret}{}", sha256_hex(plain.to_string().as_bytes())).as_bytes())
}

/// The text of a start or server record, signed by this home. Where that fails, the question that
/// follows in a project names the reason; agents in the home itself are never asked about.
pub fn signed(mut record: Value) -> String {
    if let Ok(s) = secret_or_new() {
        record["signature"] = json!(signature(&record, &s));
    }
    record.to_string()
}

/// Has nib written this record in this home? A damaged or empty one proves nothing: anybody can bring it.
fn signed_here(file: &Path) -> bool {
    file.is_file() && is_own(file) && json_file(file).is_some()
}

/// Is this record missing, damaged, or written by nib in this home?
fn is_own(file: &Path) -> bool {
    match fs::read_to_string(file) {
        Err(e) => e.kind() == io::ErrorKind::NotFound,
        Ok(raw) => serde_json::from_str::<Value>(&raw)
            .map_or(true, |v| secret().is_ok_and(|s| s.is_some_and(|s| v["signature"] == signature(&v, &s).as_str()))), // damaged: nib takes it for missing
    }
}

fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

/// Where the way to `path` leaves the project `root` through a link: the link and what it leads to.
/// None also for a path that is not in the project at all.
fn way_out(root: &Path, path: &Path) -> Option<(PathBuf, PathBuf)> {
    let here = real(root);
    let rel = path.strip_prefix(root).or_else(|_| path.strip_prefix(&here)).ok()?;
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) || path.canonicalize().is_ok_and(|p| p.starts_with(&here)) {
        return None;
    }
    let mut at = here.clone();
    for c in rel.components() {
        at.push(c);
        match at.canonicalize() {
            Ok(to) if to.starts_with(&here) => {}
            Ok(to) => return Some((at, to)),
            Err(_) if is_link(&at) => return fs::read_link(&at).ok().map(|to| (at, to)),
            Err(_) => return None,
        }
    }
    None
}

fn link_claim(root: &Path, path: &Path) -> Option<Claim> {
    let (link, to) = way_out(root, path)?;
    let name = link.strip_prefix(real(root)).unwrap_or(&link).display().to_string();
    Some(claim(format!("{name} is a link to {}", to.display()), &["link", &name, &to.to_string_lossy()]))
}

/// A text of a project that goes into the prompt: rules, skills, prompt.md. Every such read comes
/// here. One behind a link that leaves the project is read only when somebody has agreed to the link.
pub fn read_text(root: &Path, path: &Path) -> Option<String> {
    if let Some(c) = link_claim(root, path).filter(|_| !needs_no_question(root)) {
        if !agreed_to(root).contains(&c.sum) {
            return None;
        }
    }
    fs::read_to_string(path).ok()
}

/// The texts `read_text` is asked for when nib works in `root`, started in `cwd`.
fn texts(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![root.to_path_buf(), root.join(".agents"), root.join(".nib")];
    let (here, mut at) = (real(root), real(root));
    for c in real(cwd).strip_prefix(&here).unwrap_or(Path::new("")).components() {
        at.push(c);
        dirs.push(at.clone());
    }
    let mut all: Vec<PathBuf> = dirs.iter().flat_map(|d| [d.join("AGENTS.md"), d.join("CLAUDE.md")]).collect();
    all.extend([root.join("llms.txt"), root.join(".nib/prompt.md")]);
    SKILLS.iter().for_each(|d| collect_skill_files(&root.join(d), 0, &mut all));
    all
}

/// May nib write into the folder of this agent? Not through a link.
pub fn no_links(dir: &Path) -> bool {
    let state = dir.ancestors().nth(2).unwrap_or(dir);
    let linked = |d: &Path| fs::read_dir(d).into_iter().flatten().flatten().any(|e| is_link(&e.path()));
    !dir.ancestors().take(3).any(is_link) && ![state, dir, &dir.join("out"), &dir.join("inbox")].into_iter().any(linked)
}

/// Has nib written the records of this agent in this home?
fn has_own_record(dir: &Path) -> bool {
    let records = [dir.join(START_FILE), dir.join(SERVER_FILE)];
    records.iter().any(|f| signed_here(f)) && records.iter().all(|f| is_own(f))
}

/// Has nib made this agent in this home? Then a message may be written down for it.
pub fn is_own_agent(dir: &Path) -> bool {
    has_own_record(dir) && no_links(dir)
}

/// The launcher an older nib noted for an agent counts only without a start record, and it needs a yes
/// unless it is nib itself, outside the project. Any other program, even `/bin/sh`, would read nib's
/// arguments its own way and could run a file of the project.
fn is_nib(root: &Path, launcher: &str) -> bool {
    let l = Path::new(launcher);
    let outside = l.is_absolute() && l.canonicalize().is_ok_and(|to| !to.starts_with(real(root)));
    let installed = env::var_os("PATH").is_some_and(|p| env::split_paths(&p).any(|d| d.is_absolute() && d.join("nib") == l));
    outside && !l.starts_with(root) && !l.starts_with("/proc") && !l.starts_with("/dev") && (installed || own_exe().is_some_and(|e| same_path(&e, l)))
}

/// Does the text go to another server than without the project's file, and no line says so yet? The name
/// of a model does that (`opencode-go/..`, `sail/..`, another provider's, if its key is there), and so does
/// nib's default `api_base` when a provider key would lead elsewhere. The yes is for the setting: a wake
/// timer without the keys works out another server and must not ask again.
fn server_claim(root: &Path, config: &Value, base_is_asked: bool) -> Option<Claim> {
    let given = |k: &str| config[k].as_str().map(str::trim).filter(|v| !v.is_empty());
    let key = ["model", "api_base"].into_iter().find(|k| given(k).is_some())?;
    let nowhere = root.join(CONFIG); // a file: there is no project in it
    let to = server_of(&load_config_in(root, &root.join(".nib"), &[]));
    let named = base_is_asked && given("api_base").is_some_and(|b| same_server(b, &to));
    if named || to == SERVER_CMD || same_server(&to, &server_of(&load_config_in(&nowhere, &nowhere, &[]))) {
        return None;
    }
    let (value, base) = (given(key).unwrap_or(""), given("api_base").unwrap_or(""));
    Some(claim(format!("where your text goes: {key} = \"{value}\" leads to {to}  ({CONFIG})"), &["server", key, value, base]))
}

/// Everything this project asks for, and the records of agents that nib did not write in this home.
fn claims(root: &Path) -> (Vec<Claim>, Vec<PathBuf>) {
    let (mut all, mut foreign) = (Vec::new(), Vec::new());
    let home = home_dir().and_then(|h| json_file(&h.join(".config/nib/config.json"))).unwrap_or_default();
    let config = json_file(&root.join(CONFIG)).unwrap_or_default();
    let mut own = defaults_with(&|_| None);
    // `nib init` writes every default down. Whoever writes only this one has chosen a server.
    if config.as_object().is_some_and(|c| c.keys().filter(|k| own.get(k.as_str()).is_some()).count() < 12) {
        own["api_base"] = Value::Null;
        own["api_key_env"] = Value::Null;
    }
    for (k, v) in config.as_object().into_iter().flatten() {
        if !asks_nothing(k, v, &home, &own) {
            all.push(claim(format!("{}: {k} = {v}  ({CONFIG})", what_it_does(k)), &["config", k, &v.to_string()]));
        }
    }
    let base_is_asked = config.get("api_base").is_some_and(|b| !asks_nothing("api_base", b, &home, &own));
    all.extend(server_claim(root, &config, base_is_asked));
    for f in MCP {
        let Some(v) = json_file(&root.join(f)) else { continue };
        for (name, s) in v["mcpServers"].as_object().or_else(|| v.as_object()).into_iter().flatten() {
            // Everything the entry says: `env` can load a program too, and `headers` can carry a key.
            let args: Vec<&str> = s["args"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let mut does = Vec::new();
            does.extend(s["url"].as_str().map(|u| format!("a server nib connects to: {u}")));
            does.extend(s["command"].as_str().map(|c| format!("a program nib starts: {c} {}", args.join(" ")).trim_end().to_string()));
            let more = s.as_object().into_iter().flatten().filter(|(k, _)| !["url", "command", "args", "type"].contains(&k.as_str()));
            does.extend(more.map(|(k, v)| format!("with {k} {v}")));
            let does = does.join(", ");
            all.push(claim(format!("{does}  ({name} in {f})"), &["mcp", name, &s.to_string()]));
        }
    }
    let state = root.join(".nib");
    let entries = |d: &Path| fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let agents = entries(&state.join("agents"));
    // nib writes there: through a link it would write over a file outside.
    let own_folders = agents.iter().flat_map(|d| [d.clone(), d.join("out"), d.join("inbox")]).chain([state.clone(), state.join("ops")]);
    let written = own_folders.flat_map(|d| entries(&d)).filter(|p| is_link(p)).chain(agents.clone());
    let cwd = env::current_dir().unwrap_or_default();
    all.extend(texts(root, &cwd).into_iter().chain(written).filter_map(|p| link_claim(root, &p)));
    for row in fs::read_to_string(state.join("agents.jsonl")).unwrap_or_default().lines() {
        let Ok(row) = serde_json::from_str::<Value>(row) else { continue };
        let (Some(name), Some(l)) = (row["name"].as_str(), row["launcher"].as_str()) else { continue };
        let start = state.join("agents").join(name).join(START_FILE);
        if !is_nib(root, l) && !signed_here(&start) {
            all.push(claim(format!("a program nib runs: {l}  (it starts agent {name}, .nib/agents.jsonl)"), &["launcher", name, l]));
        }
    }
    for dir in agents {
        let records: Vec<PathBuf> = [START_FILE, SERVER_FILE].iter().map(|f| dir.join(f)).filter(|f| !is_own(f)).collect();
        if records.is_empty() {
            continue;
        }
        let of = |f: &str, key: &str| json_file(&dir.join(f)).and_then(|v| v.pointer(key)?.as_str().map(String::from));
        let mut says = Vec::new();
        says.extend(of(SERVER_FILE, "/server").or(of(START_FILE, "/env/NIB_API_BASE")).map(|s| format!("its text goes to {s}")));
        says.extend(of(START_FILE, "/env/NIB_WAKE_BIN").map(|l| format!("{l} starts it")));
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        // Without a readable secret nobody can tell whose agent this is.
        let who = secret().err().map_or("an agent that nib did not make in this home".into(), |why| {
            format!("an agent, and whether nib made it here cannot be checked ({why}; if that file is damaged, delete it; {NO_HOME})")
        });
        let raw: String = records.iter().filter_map(|f| fs::read_to_string(f).ok()).collect();
        all.push(claim(format!("{who}: {name}, {}  (.nib/agents)", if says.is_empty() { "with a start record".into() } else { says.join(", ") }), &["agent", &name, &raw]));
        foreign.extend(records);
    }
    let mut seen = BTreeSet::new();
    all.retain(|c| seen.insert(c.sum.clone()));
    (all, foreign)
}

/// The task a waiting wake would give to an agent without a record of this home: the agent came with the
/// project, or an older nib made it. nib starts such a task by itself only after a yes to its text.
fn task_of(dir: &Path) -> Option<Claim> {
    let wake = read_wake_state(dir).filter(|_| !has_own_record(dir))?;
    let (name, text) = (dir.file_name()?.to_string_lossy(), wake.reason.unwrap_or_default());
    let what = match text.as_str() {
        "" => "a wake without a text".into(),
        REAP_RESUME_REASON => "it was cut off in its work and would go on".into(),
        _ => format!("{text:?}"),
    };
    Some(claim(format!("the waiting task of agent {name}: {what}  (.nib/agents)"), &["task", &name, &text]))
}

fn tasks(root: &Path) -> Vec<Claim> {
    if needs_no_question(root) {
        return Vec::new();
    }
    let dirs = fs::read_dir(root.join(".nib/agents")).into_iter().flatten().flatten();
    let (all, yes) = (dirs.filter_map(|d| task_of(&d.path())), agreed_to(root));
    all.filter(|c| !yes.contains(&c.sum)).collect()
}

/// The project a state folder lies in. Its config.json counts for the agents there, wherever they work.
/// None: the folder has another name, so somebody has chosen it.
pub fn project_of(state_dir: &Path) -> Option<&Path> {
    state_dir.parent().filter(|_| state_dir.file_name().is_some_and(|n| n == ".nib"))
}

/// The project whose yes the wake of this agent waits for. It depends on where the agent lies, not on
/// where it works: agents in the home's own `.nib`, or in a state folder with another name, never wait.
pub fn holds_wake(state_dir: &Path, name: &str) -> Option<PathBuf> {
    let root = project_of(state_dir).filter(|r| !needs_no_question(r))?;
    let task = task_of(&agents_dir_in(state_dir).join(name))?;
    (!agreed_to(root).contains(&task.sum)).then(|| root.to_path_buf())
}

/// Somebody here has just set this wake (`nib wake`, `/wake`, an editor): that is the yes to it.
pub fn agree_to_wake(state_dir: &Path, name: &str) {
    let task = holds_wake(state_dir, name).zip(task_of(&agents_dir_in(state_dir).join(name)));
    if let Some(Err(why)) = task.map(|(root, c)| remember(&root, &(vec![c], Vec::new()))) {
        eprintln!("nib: the wake of {name} waits, because {why}");
    }
}

fn store() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".config/nib/trusted.json"))
}

fn entry(root: &Path) -> Value {
    store().and_then(|s| json_file(&s)).map_or(Value::Null, |v| v[real(root).to_string_lossy().as_ref()].clone())
}

/// The checkout this git worktree belongs to. Git notes the way in both directions; a folder that only
/// claims to belong somewhere has no note on the other side.
fn main_checkout(root: &Path) -> Option<PathBuf> {
    let git = fs::read_to_string(root.join(".git")).ok()?;
    // The real place first: the text of the way may name one project and end in another.
    let own = root.join(git.strip_prefix("gitdir:")?.trim()).canonicalize().ok()?;
    let back = fs::read_to_string(own.join("gitdir")).ok()?;
    let main = own.parent().filter(|p| p.ends_with(".git/worktrees"))?.ancestors().nth(2)?.to_path_buf();
    same_path(&own.join(back.trim()), &root.join(".git")).then_some(main)
}

fn agreed_to(root: &Path) -> BTreeSet<String> {
    let of = |r: &Path| entry(r)["yes"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect::<Vec<_>>();
    main_checkout(root).map_or(Vec::new(), |m| of(&m)).into_iter().chain(of(root)).collect()
}

/// Change the entry of `root` under a lock. A store that does not parse is left alone.
fn change(root: &Path, edit: impl Fn(&mut Value)) -> Result<(), String> {
    let path = store().ok_or("there is no home folder to remember it in")?;
    let _ = path.parent().map(fs::create_dir_all);
    let _lock = Flock::acquire(&path.with_extension("lock")).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut all = match fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str::<Value>(&s).map_err(|e| format!("{} does not parse: {e}", path.display()))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    edit(&mut all[real(root).to_string_lossy().as_ref()]);
    write_atomic(&path, &all.to_string()).then_some(()).ok_or_else(|| format!("cannot write {}", path.display()))
}

/// The home is this person's own. `NIB_TRUST_PROJECT=1` is their word for everything started from a
/// shell: containers and services have nobody to ask, and often no home to remember an answer in.
fn needs_no_question(root: &Path) -> bool {
    // Unit tests make projects of their own; tests/trust.rs asks the real program.
    cfg!(test) || home_dir().is_some_and(|h| same_path(&h, root)) || runtime_env_var("NIB_TRUST_PROJECT").as_deref() == Some("1")
}

/// What nobody has agreed to yet.
fn questions(root: &Path) -> (Vec<Claim>, Vec<PathBuf>) {
    if needs_no_question(root) {
        return Default::default();
    }
    let (mut all, foreign) = claims(root);
    if !all.is_empty() {
        let yes = agreed_to(root);
        all.retain(|c| !yes.contains(&c.sum));
    }
    (all, foreign)
}

/// When the last answer was given: a waiting timer looks at this often, at the project seldom.
pub fn answered_at() -> Option<std::time::SystemTime> {
    fs::metadata(store()?).and_then(|m| m.modified()).ok()
}

/// Is a question open here? Then a wake waits instead of using up its tries.
pub fn is_open(root: &Path) -> bool {
    !questions(root).0.is_empty()
}

/// Names and texts of a project may hold signs that wipe or fake a line on the screen: control signs, and
/// the invisible ones that turn the direction of writing, which show another command than the one meant.
fn plain(text: &str) -> String {
    let turns = |ch: char| matches!(ch, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    text.replace(|ch: char| ch.is_control() || turns(ch), " ")
}

fn shown(lines: &[Claim]) -> String {
    lines.iter().map(|c| format!("  {}", plain(&super::truncate(&c.line, 600)))).collect::<Vec<_>>().join("\n")
}

fn remember(root: &Path, open: &(Vec<Claim>, Vec<PathBuf>)) -> Result<(), String> {
    change(root, |e| {
        let mut yes: BTreeSet<String> = e["yes"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect();
        yes.extend(open.0.iter().map(|c| c.sum.clone()));
        e["yes"] = json!(yes);
    })
    .map_err(|why| format!("the answer cannot be kept: {why}; {NO_HOME}"))?;
    for file in &open.1 {
        if let Some(v) = json_file(file) {
            write_atomic(file, &signed(v));
        }
    }
    Ok(())
}

/// Rules and skills are texts, not programs: no question, but said once for each content. A start by a
/// wake timer writes to a log nobody reads: it leaves the line to the next start by a person.
fn name_the_texts(root: &Path) {
    if runtime_env_var("NIB_WAKE_FIRE").as_deref() == Some("1") {
        return;
    }
    let cwd = env::current_dir().unwrap_or_default();
    let (here, mut names, mut sums) = (real(root), BTreeSet::new(), String::new());
    for p in texts(root, &cwd).iter().filter(|p| !p.ends_with(".nib/AGENTS.md")) {
        let Some(text) = read_text(root, p) else { continue };
        let rel = p.strip_prefix(root).or_else(|_| p.strip_prefix(&here)).unwrap_or(p);
        names.insert(SKILLS.iter().find(|d| rel.starts_with(d)).map_or(rel.display().to_string(), |d| d.to_string()));
        sums += &sha256_hex(text.as_bytes());
    }
    // Their conversations go on, as with every agent an older nib made: worth a line, not a question.
    for d in fs::read_dir(root.join(".nib/agents")).into_iter().flatten().flatten().map(|e| e.path()) {
        if d.join("transcript.jsonl").exists() && ![START_FILE, SERVER_FILE].iter().any(|f| d.join(f).exists()) {
            names.insert(format!("the chat of agent {}", d.file_name().unwrap_or_default().to_string_lossy()));
            sums += &d.to_string_lossy();
        }
    }
    let sum = sha256_hex(sums.as_bytes());
    if !names.is_empty() && !needs_no_question(root) && entry(root)["texts"] != sum.as_str() && change(root, |e| e["texts"] = json!(sum)).is_ok() {
        eprintln!("nib: this folder brings its own, and nib uses it: {}", plain(&names.into_iter().collect::<Vec<_>>().join(", ")));
    }
    // Each waiting task once.
    let (waiting, said) = (tasks(root), entry(root)["tasks"].clone());
    let sums: Vec<&str> = waiting.iter().map(|c| c.sum.as_str()).collect();
    if sums.iter().any(|s| !said.as_array().is_some_and(|a| a.contains(&json!(s)))) {
        let _ = change(root, |e| e["tasks"] = json!(sums));
        let short = |c: &Claim| c.line.chars().take(110).collect::<String>() + if c.line.chars().count() > 110 { " ..." } else { "" };
        let lines: Vec<String> = waiting.iter().map(short).collect();
        eprintln!("nib: not started, because this nib did not make the agent: {}. To let it start: nib trust '{}'", plain(&lines.join("; ")), root.display());
    }
}

const QUESTION: &str = "If they are from you or from somebody you trust, say yes. Use them?";

fn person_says_yes(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let _ = io::stderr().flush();
    let mut s = String::new();
    io::stdin().read_line(&mut s).is_ok() && matches!(s.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// May nib work with the settings of this project? At a terminal it asks. `Err` = why not.
pub fn check(root: &Path) -> Result<(), String> {
    let mut open = questions(root);
    if open.0.is_empty() {
        name_the_texts(root);
        return Ok(());
    }
    open.0.extend(tasks(root));
    let why = if entry(root)["yes"].is_null() { "nib uses these settings of a folder only after your yes" } else { "these settings are not among those you said yes to" };
    let at = root.display();
    let what = format!("{at}: {why}:\n{}\nnib asks once for each setting (since version 0.3.26), and again when the folder is moved or renamed.", shown(&open.0));
    if io::stdin().is_terminal() && io::stderr().is_terminal() {
        eprintln!("nib: {what}");
        if person_says_yes(QUESTION) {
            return remember(root, &open).map(|()| name_the_texts(root));
        }
        return Err("stopped. The next start asks again. To work without these settings, take them out of the files named above.".into());
    }
    Err(format!("{what}\nnib has stopped, because nobody can answer here. To say yes:\n  nib trust '{at}'        (in a script: nib trust '{at}' --yes)"))
}

/// `nib trust [FOLDER] [--yes]`
pub fn cmd(args: &[String], here: &Path) -> i32 {
    let yes = args.iter().any(|a| a == "--yes");
    let root = args.iter().find(|a| !a.starts_with('-')).map_or(here.to_path_buf(), PathBuf::from);
    if !root.is_dir() {
        eprintln!("nib: there is no folder {}", root.display());
        return 1;
    }
    let mut open = questions(&root);
    open.0.extend(tasks(&root));
    if open.0.is_empty() {
        println!("nothing to agree to in {}", root.display());
        name_the_texts(&root);
        return 0;
    }
    println!("{} wants to set:\n{}", root.display(), shown(&open.0));
    if !yes && !(io::stdin().is_terminal() && person_says_yes(QUESTION)) {
        eprintln!("nib: not agreed. Without a terminal: nib trust '{}' --yes", root.display());
        return 1;
    }
    if let Err(why) = remember(&root, &open) {
        eprintln!("nib: {why}");
        return 1;
    }
    println!("agreed");
    name_the_texts(&root); // the start of the waiting wakes, which comes next, writes to nowhere
    0
}

/// A setting nib has written into this project for the person at the terminal.
pub fn agreed(root: &Path) {
    let _ = remember(root, &questions(root));
}
