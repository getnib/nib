//! `second_attempt` (off by default, one-shot runs only): do the task a second time from the same
//! start state, without knowing the first result, then let a third session settle where they differ.
//!
//! Everything happens in the agent's working folder. Copies lie in the agent's own folder under
//! `two/`: `start`, `A` (first result) and `B` (second result). The first result is put back
//! whenever a later step does not end normally, so the setting never leaves less than a plain run.
use super::*;

/// Bigger folders are not copied; the run is then a plain one.
const MAX_BYTES: u64 = 500 << 20;
const MAX_ENTRIES: usize = 50_000;

/// The task of the third session. Same text as in the test that led to this setting.
fn settle_message(task: &str, a: &Path, b: &Path) -> String {
    format!(
        "Two independent solutions of the task below are finished: A in {} and B in {}. Neither has been graded, and either may be wrong anywhere.\n\
1. Find where they differ in a way that changes the result. If they can be run, run both on the same inputs, many of them, and include the cases one of them treats specially. If they are files, compare them value by value.\n\
2. Settle every difference by evidence: what the given program, data or service really does, what the task text says, what is generally recognised in the field. Not by which of the two looks more careful. Both may be wrong.\n\
3. Deliver the finished result where the task asks for it: the better solution with the settled points put right. Test it once as a whole.\n\
The task:\n{task}",
        a.display(),
        b.display()
    )
}

/// All entries below `dir`, parents first, without nib's own state folder `skip`.
fn entries(dir: &Path, skip: &Path) -> Result<BTreeMap<PathBuf, fs::Metadata>, String> {
    let (mut found, mut bytes) = (BTreeMap::new(), 0u64);
    let mut open = vec![dir.to_path_buf()];
    while let Some(d) = open.pop() {
        for e in fs::read_dir(&d).map_err(|e| format!("cannot read {}: {e}", d.display()))? {
            let path = e.map_err(|e| format!("cannot read {}: {e}", d.display()))?.path();
            if path == skip {
                continue;
            }
            let meta = fs::symlink_metadata(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let kind = meta.file_type();
            if kind.is_dir() {
                open.push(path.clone());
            } else if kind.is_file() {
                bytes += meta.len();
            } else if !kind.is_symlink() {
                return Err(format!("{} is no file, folder or link", path.display()));
            }
            found.insert(path.strip_prefix(dir).unwrap_or(&path).to_path_buf(), meta);
            if bytes > MAX_BYTES || found.len() > MAX_ENTRIES {
                return Err(format!("{} is larger than {} MB or {MAX_ENTRIES} entries", dir.display(), MAX_BYTES >> 20));
            }
        }
    }
    Ok(found)
}

/// True when both entries exist and say the same: kind, content, link target and permissions.
fn same(a: &Path, b: &Path, ma: &fs::Metadata, mb: &fs::Metadata) -> bool {
    if ma.file_type() != mb.file_type() {
        return false;
    }
    if ma.is_symlink() {
        return fs::read_link(a).ok() == fs::read_link(b).ok();
    }
    ma.permissions() == mb.permissions()
        && (ma.is_dir() || (ma.len() == mb.len() && matches!((fs::read(a), fs::read(b)), (Ok(x), Ok(y)) if x == y)))
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(from)?, to)
}
#[cfg(not(unix))]
fn copy_link(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::other("links are not copied on this system"))
}

/// Make `to` say the same as `from`. Entries that already do are not touched. Returns how many were changed.
fn mirror(from: &Path, to: &Path, skip: &Path) -> Result<usize, String> {
    fs::create_dir_all(to).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    let (want, have) = (entries(from, skip)?, entries(to, skip)?);
    let mut changed = 0;
    let fail = |p: &Path, e: io::Error| format!("cannot copy to {}: {e}", p.display());
    // Children first, so a folder is empty when its turn comes. One that holds nib's state stays.
    for (rel, meta) in have.iter().rev() {
        let path = to.join(rel);
        if want.get(rel).is_some_and(|w| w.file_type() == meta.file_type()) || skip.starts_with(&path) {
            continue;
        }
        if meta.is_dir() { fs::remove_dir(&path) } else { fs::remove_file(&path) }.map_err(|e| fail(&path, e))?;
        changed += 1;
    }
    for (rel, meta) in &want {
        let (src, dst) = (from.join(rel), to.join(rel));
        let there = have.get(rel).filter(|h| h.file_type() == meta.file_type());
        if there.is_some_and(|h| same(&src, &dst, meta, h)) {
            continue;
        }
        changed += 1;
        if meta.is_dir() {
            if there.is_none() {
                fs::create_dir(&dst).map_err(|e| fail(&dst, e))?;
            }
        } else {
            if there.is_some() {
                // Removed first: a read-only file (git objects) cannot be written over.
                fs::remove_file(&dst).map_err(|e| fail(&dst, e))?;
            }
            if meta.is_symlink() {
                copy_link(&src, &dst).map_err(|e| fail(&dst, e))?;
                continue;
            }
            fs::copy(&src, &dst).map_err(|e| fail(&dst, e))?;
            // Build tools compare file times.
            if let (Ok(t), Ok(f)) = (meta.modified(), fs::OpenOptions::new().write(true).open(&dst)) {
                let _ = f.set_modified(t);
            }
        }
        fs::set_permissions(&dst, meta.permissions()).map_err(|e| fail(&dst, e))?;
    }
    Ok(changed)
}

/// A program the agent started and left running (Linux: known by the agent's name in its environment).
fn left_running(state_dir: &Path, name: &str) -> bool {
    let (name, state) = (format!("NIB_AGENT={name}"), format!("NIB_STATE_DIR={}", state_dir.display()));
    let Ok(procs) = fs::read_dir("/proc") else {
        return false;
    };
    procs.flatten().any(|p| {
        p.file_name().to_string_lossy().parse::<u32>().is_ok_and(|pid| pid != process::id())
            && fs::read(p.path().join("environ")).is_ok_and(|env| {
                let has = |want: &str| env.split(|b| *b == 0).any(|v| v == want.as_bytes());
                has(&name) && has(&state)
            })
    })
}

/// `cfg` for a session that may use `share` of what the run has left of its time and money.
fn rest_of_limits(cfg: &Value, elapsed_s: f64, spent: f64, share: f64) -> Value {
    let mut cfg = cfg.clone();
    cfg["second_attempt"] = json!(false);
    for (key, used) in [("deadline_s", elapsed_s), ("max_minutes", elapsed_s / 60.0), ("max_cost_usd", spent)] {
        let limit = cfg[key].as_f64().unwrap_or(0.0);
        if limit > 0.0 {
            // Never 0: that would mean no limit.
            cfg[key] = json!(((limit - used) * share).max(limit * 0.001));
        }
    }
    cfg
}

/// The first attempt must leave one and a half times what it used: as much again, and half for settling.
fn enough_left(cfg: &Value, elapsed_s: f64, spent: f64) -> bool {
    [("deadline_s", elapsed_s), ("max_minutes", elapsed_s / 60.0), ("max_cost_usd", spent)].iter().all(|(key, used)| {
        let limit = cfg[*key].as_f64().unwrap_or(0.0);
        limit <= 0.0 || limit - used >= 1.5 * used
    })
}

/// One new session in the same folder, with its own memory. Returns its cost.
fn session(first: &Agent, state_dir: &Path, name: &str, task: &str, cfg: Value) -> Result<f64, String> {
    let dir = agents_dir_in(state_dir).join(name);
    fs::create_dir_all(dir.join("inbox"))
        .and_then(|_| fs::create_dir_all(dir.join("out")))
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    clear_agent_state(&dir)?;
    setup_agent_env(&first.root, state_dir, name);
    let mut a = open_agent_with_state(&first.root, state_dir, dir, true, cfg, None, false, first.use_global_cancel)?;
    a.single_shot = true;
    a.cwd = first.cwd.clone();
    a.work_dir = first.work_dir.clone();
    a.task = truncate(task, 200).to_string();
    a.event("start", json!({"model": a.cfg["model"], "task": truncate(task, 2000)}));
    a.push_msg(json!({"role": "user", "content": task}));
    match a.run() {
        0 => Ok(a.api_cost),
        code => Err(format!("{name} ended with code {code}")),
    }
}

/// Runs `first`, whose transcript ends with `task`, and then the second attempt and the settling.
pub(crate) fn run(mut first: Agent, state_dir: &Path, task: &str) -> i32 {
    // Real paths: nib's own state may lie in the folder and must be recognised there, never copied or put back.
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let folder = real(first.work_dir.as_deref().unwrap_or(&first.root));
    let state = real(state_dir);
    let (state, home) = (state.as_path(), home_dir().map(|h| real(&h)));
    let store = first.dir.join("two");
    let (start, a, b) = (store.join("start"), store.join("A"), store.join("B"));
    let began = Instant::now();
    let plain = |first: &Agent, why: &str| {
        first.event("second_attempt", json!({"state": "skipped", "why": why}));
        eprintln!("nib: no second attempt: {why}");
    };
    let prepared = if first.turn > 0 {
        Err("this agent already has a conversation".to_string())
    } else if folder.parent().is_none() || home.as_ref() == Some(&folder) {
        Err(format!("{} is not a project folder", folder.display()))
    } else {
        let _ = fs::remove_dir_all(&store);
        mirror(&folder, &start, state).map(|_| ())
    };
    let code = first.run();
    if let Err(why) = prepared {
        plain(&first, &why);
        return code;
    }
    let (used, spent) = (began.elapsed().as_secs_f64(), first.api_cost);
    let stop = if code != 0 {
        Some(format!("the first attempt ended with code {code}"))
    } else if !enough_left(&first.cfg, used, spent) {
        Some("too little time or money is left".to_string())
    } else if left_running(state_dir, &first.name) {
        Some("the first attempt left a program running".to_string())
    } else {
        match mirror(&folder, &a, state).and_then(|_| differ(&start, &a, state)) {
            Err(why) => Some(why),
            Ok(false) => Some("the first attempt changed no file".to_string()),
            Ok(true) => None,
        }
    };
    if let Some(why) = stop {
        plain(&first, &why);
        let _ = fs::remove_dir_all(&store);
        return code;
    }
    eprintln!("nib: the first result is saved in {}; second attempt", a.display());
    let left = |spent: f64, share: f64| rest_of_limits(&first.cfg, began.elapsed().as_secs_f64(), spent, share);
    let mut costs = vec![spent];
    let mut later = || -> Result<&str, String> {
        mirror(&start, &folder, state)?;
        costs.push(session(&first, state_dir, &format!("{}-second", first.name), task, left(spent, 0.7))?);
        mirror(&folder, &b, state)?;
        if !differ(&a, &b, state)? {
            return Ok("same");
        }
        mirror(&start, &folder, state)?;
        let so_far = costs.iter().sum();
        costs.push(session(&first, state_dir, &format!("{}-settle", first.name), &settle_message(task, &a, &b), left(so_far, 1.0))?);
        Ok("settled")
    };
    let end = later();
    env::set_var("NIB_AGENT", &first.name);
    let done = json!({"seconds": began.elapsed().as_secs(), "first_seconds": used as u64, "cost_usd": costs});
    let with = |state: &str, why: &str| {
        let mut e = done.clone();
        e["state"] = json!(state);
        e["why"] = json!(why);
        first.event("second_attempt", e);
    };
    let _ = fs::remove_dir_all(&start);
    match end {
        Ok(state) => {
            with(state, "");
            0
        }
        Err(why) => match mirror(&a, &folder, state) {
            Ok(_) => {
                with("first kept", &why);
                eprintln!("nib: {why}; the first result is back in {}", folder.display());
                code
            }
            Err(lost) => {
                with("first not put back", &format!("{why}; {lost}"));
                eprintln!("nib: {why}; {lost}. The first result is in {}", a.display());
                1
            }
        },
    }
}

/// Do the two copies differ anywhere?
fn differ(x: &Path, y: &Path, skip: &Path) -> Result<bool, String> {
    let (ex, ey) = (entries(x, skip)?, entries(y, skip)?);
    Ok(ex.len() != ey.len() || ex.iter().any(|(rel, mx)| ey.get(rel).is_none_or(|my| !same(&x.join(rel), &y.join(rel), mx, my))))
}
