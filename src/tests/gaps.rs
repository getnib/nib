//! Tests for faults that the suite did not notice when they were put into the code on purpose.
//! Each one fails with exactly that fault. The letter and number is the entry in SURVIVORS.md.
use super::*;

/// Runs `work` while another holder has `lock`. True when `work` waited until it was free.
fn waits_for(lock: PathBuf, work: impl FnOnce()) -> bool {
    let held = Flock::acquire(&lock).unwrap();
    let free = Arc::new(AtomicBool::new(false));
    let freed = free.clone();
    let holder = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        freed.store(true, Ordering::SeqCst);
        drop(held);
    });
    work();
    let waited = free.load(Ordering::SeqCst);
    holder.join().unwrap();
    waited
}

fn events(dir: &Path, kind: &str) -> Vec<Value> {
    fs::read_to_string(dir.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["kind"] == kind)
        .collect()
}

fn api_cfg(base: &str) -> Value {
    let mut cfg = defaults();
    cfg["model"] = json!("test-model");
    cfg["api_base"] = json!(base);
    cfg["api_format"] = json!("openai");
    cfg
}

fn reply(text: &str) -> (u16, Value) {
    (200, json!({"choices": [{"finish_reason": "stop", "message": {"role": "assistant", "content": text}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1}}))
}

fn tool_call(cmd: &str, usage: Value) -> (u16, Value) {
    let args = json!({"command": cmd}).to_string();
    (200, json!({"choices": [{"finish_reason": "tool_calls", "message": {"role": "assistant", "content": "",
        "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "bash", "arguments": args}}]}}], "usage": usage}))
}

fn refused(code: u16, why: &str) -> (u16, Value) {
    (code, json!({"error": {"message": why}}))
}

/// A folder whose path is so long that `fits` can be created in it and a name 8 or more bytes
/// longer cannot. Works for every user, also root, and needs no full disk.
#[cfg(target_os = "linux")]
fn long_dir(tmp: &TempDir, fits: usize) -> PathBuf {
    let mut p = tmp.0.clone();
    let want = 4095 - 1 - fits - 4;
    while want - p.as_os_str().len() > 201 {
        let rest = want - p.as_os_str().len() - 1;
        p.push("d".repeat(if rest > 200 && rest < 202 { 100 } else { rest.min(200) }));
    }
    let rest = want - p.as_os_str().len();
    if rest > 1 {
        p.push("d".repeat(rest - 1));
    }
    fs::create_dir_all(&p).unwrap();
    p
}

// ---- transcript

/// T05: an editor in the middle of a write is not damage.
#[cfg(unix)]
#[test]
fn a_transcript_in_the_middle_of_a_write_is_read_again() {
    let tmp = TempDir::new("gap-midwrite");
    let path = tmp.0.join("t.jsonl");
    // A pipe gives the first reader half the text and the second one all of it.
    assert!(Command::new("mkfifo").arg(&path).status().unwrap().success());
    let p = path.clone();
    thread::spawn(move || {
        let whole = said(&["TASK", "on it"]);
        fs::write(&p, &whole[..whole.len() / 2 + 8]).unwrap();
        thread::sleep(Duration::from_millis(400));
        fs::write(&p, &whole).unwrap();
    });
    let (_, msgs) = read_transcript(&path, "").expect("whole at the second look").unwrap();
    assert_eq!(contents(&msgs), ["TASK", "on it"]);
}

/// T06: the report of a repair names what was lost.
#[test]
fn a_repair_says_how_many_lines_were_lost() {
    let raw = [&said(&["TASK"])[..], b"{bad\n{worse\n", &said(&["LAST"])[..]].concat();
    let (tmp, dir) = damaged_agent("gap-lost", &raw, b"");
    assert_eq!(start_damaged(&tmp, &dir).unwrap(), ["TASK", "LAST"]);
    assert_eq!(events(&dir, "transcript_autorecovered")[0]["lost_lines"], 2);
}

/// T08: the older copy is used only when it has more.
#[test]
fn a_repair_prefers_the_newer_lines_over_an_older_copy_of_the_same_length() {
    let newest = json!({"role": "assistant", "content": "the total is 42"}).to_string() + "\n";
    let raw = [&said(&["TASK"])[..], b"{bad\n", newest.as_bytes()].concat();
    let (tmp, dir) = damaged_agent("gap-same-len", &raw, &said(&["TASK", "on it"]));
    assert_eq!(start_damaged(&tmp, &dir).unwrap(), ["TASK", "the total is 42"]);
}

/// T11: no room to repair: the damaged file stays where it is.
#[test]
fn a_repair_that_cannot_be_written_puts_the_damaged_file_back() {
    let raw = [&said(&["TASK", "on it"])[..], b"{bad\n"].concat();
    let (tmp, dir) = damaged_agent("gap-noroom", &raw, b"");
    let block = dir.join(format!("transcript.tmp{}", process::id()));
    fs::create_dir_all(&block).unwrap(); // write_atomic cannot write its temporary file
    assert!(start_damaged(&tmp, &dir).is_err());
    assert_eq!(fs::read(dir.join(TRANSCRIPT)).unwrap(), raw, "not an empty memory at the next start");
    fs::remove_dir(&block).unwrap();
    assert_eq!(start_damaged(&tmp, &dir).unwrap(), ["TASK", "on it"], "repaired when there is room");
}

/// T12: only what came after the last reply is still to be answered.
#[test]
fn a_repair_does_not_bring_back_messages_that_were_answered() {
    let raw = [&said(&["OLD ORDER: pay 5", "paid", "NEW ORDER"])[..], b"{bad\n"].concat();
    let (tmp, dir) = damaged_agent("gap-answered", &raw, &said(&["TASK", "a", "b", "c"]));
    assert_eq!(start_damaged(&tmp, &dir).unwrap(), ["TASK", "a", "b", "c", "NEW ORDER"]);
}

/// T17, T18, T19: after an edit, a cut and a repair the last good copy is written anew.
#[test]
fn the_last_good_copy_is_never_a_mix_of_two_transcripts() {
    let good = |d: &Path| fs::read_to_string(d.join(LAST_GOOD_TRANSCRIPT)).unwrap();
    // An edit from outside.
    let (_tmp, dir, mut a) = agent_after("gap-mix-edit");
    fs::write(dir.join(TRANSCRIPT), said(&["another and longer question", "with an answer"])).unwrap();
    assert!(a.save("running", None));
    a.sync_last_good_transcript();
    assert_eq!(good(&dir), a.disk, "after an edit");
    // A repair while the agent runs.
    let (_tmp, dir, mut a) = agent_after("gap-mix-repair");
    let mut raw = said(&["question"]);
    let at = raw.windows(8).position(|w| w == b"question").unwrap();
    raw[at] = 0xff;
    fs::write(dir.join(TRANSCRIPT), &raw).unwrap();
    assert!(a.save("running", None));
    a.sync_last_good_transcript();
    assert_eq!(good(&dir), a.disk, "after a repair");
    // A cut, then the conversation grows past its old length.
    let (dir, mut a) = cold_agent("gap-mix-cut", json!({"context_window": 40_000}), 0);
    a.sync_last_good_transcript();
    let before = a.disk.len();
    a.ctx = 50_000;
    assert!(a.auto_handoff_if_over_cap());
    a.push_msg(json!({"role": "user", "content": "x".repeat(before)}));
    assert!(a.sync_transcript());
    a.sync_last_good_transcript();
    assert!(good(&dir) == a.disk, "after a cut");
    let _ = fs::remove_dir_all(&dir);
}

/// T20, T21, T22, T23, C05: whoever changes the transcript waits for the one who is changing it.
#[test]
fn every_writer_of_the_transcript_waits_for_its_lock() {
    let (_tmp, dir, mut a) = agent_after("gap-lock");
    let lock = dir.join("transcript.lock");
    a.push_msg(json!({"role": "user", "content": "more"}));
    assert!(waits_for(lock.clone(), || assert!(a.sync_transcript())), "save");
    assert!(waits_for(lock.clone(), || assert_eq!(a.take_arrived_messages(), 0)), "late messages");
    assert!(waits_for(lock.clone(), || assert_eq!(a.stop_unless_message(), 0)), "stop");
    assert!(waits_for(lock, || send_ping(&dir, None, "hi").unwrap()), "sender");
    let (dir, mut a) = cold_agent("gap-lock-cut", json!({"context_window": 40_000}), 0);
    a.ctx = 50_000;
    assert!(waits_for(dir.join("transcript.lock"), || assert!(a.auto_handoff_if_over_cap())), "cut");
    let _ = fs::remove_dir_all(&dir);
}

/// T31: an agent of an early nib keeps its memory.
#[test]
fn an_old_transcript_json_is_taken_over() {
    let (tmp, dir) = damaged_agent("gap-legacy", b"", b"");
    fs::remove_file(dir.join(TRANSCRIPT)).unwrap();
    fs::write(dir.join("transcript.json"), r#"[{"role":"user","content":"TASK"}]"#).unwrap();
    assert_eq!(start_damaged(&tmp, &dir).unwrap(), ["TASK"]);
}

// ---- inbox

/// M01: a wake text that could not be written is not named as a file.
#[cfg(target_os = "linux")]
#[test]
fn an_inbox_message_that_cannot_be_written_is_reported() {
    let tmp = TempDir::new("gap-inbox");
    let dir = long_dir(&tmp, "inbox/x".len());
    assert_eq!(write_inbox_msg(&dir, "[self-wake] look"), None, "the caller must use another way");
    assert!(write_inbox_msg(&tmp.0, "[self-wake] look").is_some_and(|p| p.is_file()));
}

/// M04: a reply that did not know the newest message arms no wake.
#[test]
fn a_wake_from_a_reply_that_missed_a_message_is_taken_back() {
    let tmp = TempDir::new("gap-late-wake");
    let dir = agents_dir(&tmp.0).join("t");
    let (base, rx, _handle) = spawn_mock_http(vec![reply("nothing to do\n\nnext wake: in 30m"), reply("stopped")]);
    let mut a = test_agent(dir.clone(), api_cfg(&base), vec![json!({"role": "user", "content": "watch it"})]);
    a.save("running", None);
    // The agent has looked for messages and waits for this lock to arm its wake; then one comes.
    let held = Flock::acquire(&dir.join(WAKE_LOCK)).unwrap();
    let d = dir.clone();
    let sender = thread::spawn(move || {
        rx.recv().unwrap();
        thread::sleep(Duration::from_millis(500));
        send_ping(&d, None, "STOP, wrong account").unwrap();
        drop(held);
        rx
    });
    assert_eq!(a.run(), 0);
    let second = sender.join().unwrap().recv_timeout(Duration::from_secs(20)).expect("the message is answered");
    assert!(second.1.to_string().contains("STOP, wrong account"));
    assert!(read_wake_state(&dir).is_none(), "the message cancels the wake of the older reply");
}

/// X6: an editor (ACP) gets the reply too when a message arrived while it was written.
#[test]
fn a_reply_beside_a_late_message_reaches_the_editor() {
    struct Screen(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Screen {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let (_tmp, _dir, mut a) = agent_after("gap-acp-late");
    let shown = Arc::new(std::sync::Mutex::new(Vec::new()));
    let writer: Box<dyn Write + Send> = Box::new(Screen(shown.clone()));
    a.acp_sink = Some(AcpSink { writer: Arc::new(std::sync::Mutex::new(writer)), session_id: "s".into() });
    a.deliver_and_go_on("the answer", "", false, 1);
    let shown = String::from_utf8(shown.lock().unwrap().clone()).unwrap();
    assert!(shown.contains("agent_message_chunk") && shown.contains("the answer"), "{shown:?}");
}

/// M15: a message the relay refused is not reported as delivered.
#[test]
fn a_refused_cross_box_message_is_a_failure() {
    for (ok, code) in [(true, 0), (false, 1)] {
        let tmp = TempDir::new("gap-relay");
        let state = tmp.0.clone();
        let relay = thread::spawn(move || loop {
            let name = fs::read_dir(ops_outbox_dir(&state)).into_iter().flatten().flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned()).find(|n| n.ends_with(".json"));
            if let Some(file) = name {
                let line = json!({"file": file, "ok": ok, "result": "relay says"}).to_string() + "\n";
                fs::write(state.join("ops/results.jsonl"), line).unwrap();
                break;
            }
            thread::sleep(Duration::from_millis(20));
        });
        assert_eq!(deliver_to_owner_box(&tmp.0, "far", "sb_far", "hello", None, "sb_here", None), code);
        relay.join().unwrap();
    }
}

// ---- run lock

/// L02: a message to a running agent does not wait for its run lock.
#[test]
fn a_running_agent_is_recognized_at_once() {
    let tmp = TempDir::new("gap-runlock");
    let _held = Flock::acquire(&tmp.0.join("run.lock")).unwrap();
    let t = Instant::now();
    assert!(matches!(acquire_run_lock(&tmp.0, &|| true), RunLock::Running));
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

/// L03: a process that is slow to start keeps its place.
#[test]
fn a_slow_start_is_waited_for() {
    let tmp = TempDir::new("gap-slowstart");
    let held = Flock::acquire(&tmp.0.join("run.lock")).unwrap();
    let starter = thread::spawn(move || {
        thread::sleep(Duration::from_millis(1500));
        drop(held);
    });
    assert!(matches!(acquire_run_lock(&tmp.0, &|| false), RunLock::Held(_)), "no second start beside it");
    starter.join().unwrap();
}

// ---- reaper and wake timers

/// W02, W03: a timer whose wake was replaced neither fires the new one nor stays.
#[test]
fn a_replaced_timer_leaves_the_new_wake_alone() {
    let now = now_ms() as u64;
    let (_tmp, root, _reg, dir) =
        reaper_fixture("gap-stale", "t", 0, "stopped", Some(now as i64 + 3_600_000), Some("new"));
    let state = root.join(".nib");
    // Its time has come: the last look is under the lock.
    assert_eq!(run_wake_wait(&root, &state, "t", now - 1, "tok-replaced"), 0);
    assert_eq!(read_wake_state(&dir).map(|w| w.token).as_deref(), Some("tok-old"), "still to come");
    // Its time is far away: it ends now.
    let (tx, rx) = std::sync::mpsc::channel();
    let (r, s) = (root.clone(), state.clone());
    thread::spawn(move || tx.send(run_wake_wait(&r, &s, "t", now + 600_000, "tok-replaced")));
    assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(0), "no timer process is left behind");
}

/// X1, X2, X3: arming, cancelling and firing a wake wait for each other.
#[test]
fn every_writer_of_a_wake_waits_for_its_lock() {
    let now = now_ms() as u64;
    let (_tmp, root, _reg, dir) = reaper_fixture("gap-wakelock", "t", 0, "stopped", None, None);
    let (state, lock) = (root.join(".nib"), dir.join(WAKE_LOCK));
    let arm = || set_wake_state_in(&root, &state, "t", now + 3_600_000, None, false, "cli").unwrap();
    assert!(waits_for(lock.clone(), || drop(arm())), "arm");
    // The token is another one, so nothing is started: the timer only looks.
    assert!(waits_for(lock.clone(), || assert_eq!(run_wake_wait(&root, &state, "t", now - 1, "other"), 0)), "fire");
    assert!(waits_for(lock, || assert!(clear_wake_state_in(&root, &state, "t", "cli").unwrap())), "cancel");
}

/// W10: a dead process that nobody has collected yet is dead.
#[cfg(target_os = "linux")]
#[test]
fn a_zombie_is_not_alive() {
    let mut child = Command::new("true").spawn().unwrap();
    let pid = child.id() as i64;
    let t = Instant::now();
    while !fs::read_to_string(format!("/proc/{pid}/stat")).unwrap().contains(") Z ") {
        assert!(t.elapsed() < Duration::from_secs(20));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!alive(pid), "or every message to this agent goes to nobody");
    child.wait().unwrap();
}

/// W14: the reaper corrects a dead registry line, not the meter of the process that took over.
#[test]
fn the_reaper_leaves_the_meter_of_a_living_process_alone() {
    let (_tmp, root, _reg, dir) = reaper_fixture("gap-meter", "t", 99999971, "running", None, None);
    let me = process::id() as i64;
    let meta = json!({"status": "running", "pid": me, "pid_start": pid_start(me), "turn": 7});
    write_atomic(&dir.join("meta.json"), &meta.to_string());
    reap_stale_agents_with(&root, &root.join(".nib"), now_ms() as u64, Some("t"), &|_, _| true, &mut |_, _| {});
    assert_eq!(read_meta(&dir)["status"], "running");
    assert_eq!(read_meta(&dir)["pid"], me);
}

/// W16: an overdue wake of the agent that is being started now is left to its caller.
#[test]
fn the_reaper_does_not_start_the_agent_its_caller_is_starting() {
    let now = now_ms() as u64;
    let (_tmp, root, _reg, dir) =
        reaper_fixture("gap-twice", "t", 0, "stopped", Some(now as i64 - 60_000), Some("due"));
    let mut started: Vec<String> = Vec::new();
    let state = root.join(".nib");
    let rep = reap_stale_agents_with(&root, &state, now, Some("t"), &|_, _| false, &mut |n, _| started.push(n.into()));
    assert!(started.is_empty() && rep.delivered.is_empty(), "{rep:?}");
    assert!(dir.join(WAKE_FILE).is_file());
}

/// W20: a wake file that cannot be read is still a wake.
#[cfg(unix)]
#[test]
fn a_wake_that_cannot_be_read_is_still_a_wake() {
    let tmp = TempDir::new("gap-wake-loop");
    std::os::unix::fs::symlink(WAKE_FILE, tmp.0.join(WAKE_FILE)).unwrap(); // every read fails
    assert!(read_wake_state(&tmp.0).is_some(), "woken early is better than never");
}

/// W22, W24: when the provider fails, a wake that is still to come is armed afterwards.
#[test]
fn a_failed_model_call_always_leaves_a_wake() {
    let now = now_ms() as u64;
    for case in ["provider", "overdue"] {
        let tmp = TempDir::new("gap-rearm");
        let dir = agents_dir(&tmp.0).join("t");
        // A refused request needs no server that stays: 403 is final.
        let (base, _rx, _handle) = spawn_mock_http(vec![refused(403, "no")]);
        let mut a = test_agent(dir.clone(), api_cfg(&base), vec![json!({"role": "user", "content": "go"})]);
        if case == "overdue" {
            let old = json!({"wake_at": "2026-01-01T00:00:00Z", "wake_at_ms": now - 60_000, "token": "old"});
            fs::write(dir.join(WAKE_FILE), old.to_string()).unwrap();
        }
        assert_eq!(a.run(), 1, "{case}");
        assert!(read_wake_state(&dir).is_some_and(|w| w.wake_at_ms > now), "{case}: never woken again");
    }
}

// ---- cut before a late wake

/// C03: no full copy, no cut.
#[cfg(target_os = "linux")]
#[test]
fn a_memory_that_could_not_be_saved_in_full_is_not_cut() {
    let (old, a) = cold_agent("gap-nobackup", json!({}), 61 * 60_000);
    let tmp = TempDir::new("gap-nobackup");
    // Every file of the agent fits into this folder, except the long name of the full copy.
    let dir = long_dir(&tmp, "system_prompt.tmp1234567".len());
    let mut a = test_agent(dir.clone(), a.cfg.clone(), a.msgs.clone());
    let before = a.msgs.clone();
    assert!(!a.compact_before_cold_read(now_ms() as u64 - 61 * 60_000));
    assert_eq!(a.msgs, before);
    assert_eq!(fs::read_to_string(dir.join(TRANSCRIPT)).unwrap(), transcript_to_jsonl(&before));
    let _ = fs::remove_dir_all(&old);
}

/// C06: after a cut the agent goes on from its newest notes.
#[test]
fn the_newest_notes_are_used() {
    let tmp = TempDir::new("gap-notes");
    for (name, text, age_s) in [("notes-old.md", "OLD", 5000), ("NOTES.md", "NEW", 10), ("notes-mid.md", "MID", 900)] {
        fs::write(tmp.0.join(name), text).unwrap();
        let f = fs::OpenOptions::new().write(true).open(tmp.0.join(name)).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(age_s)).unwrap();
    }
    assert_eq!(newest_notes(&tmp.0).1, "NEW");
}

/// C09: the pause is counted from the last reply, not the first.
#[test]
fn an_agent_that_just_replied_is_not_cut() {
    let (dir, mut a) = cold_agent("gap-lastturn", json!({}), 5 * 60 * 60_000);
    a.event("assistant", json!({"content": "just now"}));
    let last = a.last_turn_ms();
    assert!(!a.compact_before_cold_read(last), "its memory is still cached");
    let _ = fs::remove_dir_all(&dir);
}

/// C10: a cut leaves no tool result without its call.
#[test]
fn a_cut_leaves_whole_tool_pairs() {
    let tmp = TempDir::new("gap-pairs");
    // The calls are long and the results short, so the kept part begins with a result.
    let call = |i: usize| {
        let args = json!({"command": "x".repeat(3300)}).to_string();
        json!({"role": "assistant", "content": "", "tool_calls": [{"id": format!("c{i}"), "type": "function", "function": {"name": "bash", "arguments": args}}]})
    };
    let result = |i: usize| json!({"role": "tool", "tool_call_id": format!("c{i}"), "content": "ok"});
    let mut msgs = vec![json!({"role": "user", "content": "TASK"})];
    for i in 0..40 {
        msgs.extend([call(i), result(i)]);
    }
    let room = 8000 / 2 * 4 - msgs[0].to_string().len();
    let (c, r) = (call(39).to_string().len(), result(39).to_string().len());
    assert!(room % (c + r) > 2 * r, "the cut must fall inside a pair, or this test sees nothing");
    let mut a = test_agent(tmp.0.join("agent"), json!({"context_window": 8000}), msgs);
    a.ctx = 9000;
    assert!(a.auto_handoff_if_over_cap());
    let disk = parse_transcript(&fs::read_to_string(a.dir.join(TRANSCRIPT)).unwrap()).unwrap();
    let mut asked: Vec<String> = Vec::new();
    for m in &disk {
        for c in m["tool_calls"].as_array().into_iter().flatten() {
            asked.push(c["id"].as_str().unwrap().to_string());
        }
        if m["role"] == "tool" {
            assert!(asked.iter().any(|id| m["tool_call_id"] == **id), "a result without its call: {m}");
        }
    }
    assert!(!asked.is_empty(), "the kept part has tool calls");
}

// ---- the step after an HTTP 400

/// R01: going back is tried once, not without end.
#[test]
fn a_request_refused_again_after_the_revert_ends_the_run() {
    let (base, rx, _handle) = spawn_mock_http((0..6).map(|_| refused(400, "still bad")).collect());
    let (_tmp, _dir, mut a) = agent_after("gap-400-twice");
    a.cfg = api_cfg(&base);
    a.push_msg(json!({"role": "user", "content": "second"}));
    assert_eq!(a.run(), 1);
    assert_eq!(rx.try_iter().count(), 2, "one try, one after going back");
}

/// R02: a memory that is too long is not a bad edit.
#[test]
fn an_overflow_does_not_go_back_to_an_older_transcript() {
    let (base, rx, _handle) = spawn_mock_http(vec![refused(400, "maximum context length exceeded"), reply("ok")]);
    let (_tmp, dir, mut a) = agent_after("gap-overflow");
    a.cfg = api_cfg(&base);
    a.push_msg(json!({"role": "user", "content": "second"}));
    assert_eq!(a.run(), 1);
    assert_eq!(rx.try_iter().count(), 1);
    assert!(events(&dir, "transcript_edit_reverted").is_empty());
    assert_eq!(events(&dir, "stop")[0]["reason"], "context_overflow");
}

/// R03, R05: 422 is a refusal like 400, and what may be its cause (an image) is not sent again.
#[test]
fn a_refused_image_is_left_out_after_the_revert() {
    for code in [400, 422] {
        let (base, rx, _handle) = spawn_mock_http(vec![refused(code, "bad image"), reply("ok")]);
        let (_tmp, _dir, mut a) = agent_after("gap-image");
        a.cfg = api_cfg(&base);
        a.push_msg(json!({"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}}]}));
        a.push_msg(json!({"role": "user", "content": "what do you see?"}));
        assert_eq!(a.run(), 0, "HTTP {code}");
        let second = rx.try_iter().nth(1).unwrap().1.to_string();
        assert!(second.contains("what do you see?") && !second.contains("QUJD"), "HTTP {code}: {second}");
    }
}

/// R07: a message not saved yet is in the file once after the revert.
#[test]
fn a_revert_does_not_double_unsaved_messages() {
    let (_tmp, dir, mut a) = agent_after("gap-revert-pending");
    a.push_msg(json!({"role": "user", "content": "not saved yet"}));
    assert!(a.revert_to_last_good("HTTP 400: bad"));
    assert!(a.save("running", None));
    let disk = fs::read_to_string(dir.join(TRANSCRIPT)).unwrap();
    assert_eq!(disk.matches("not saved yet").count(), 1, "{disk}");
    assert_eq!(disk, transcript_to_jsonl(&a.msgs), "file and memory agree");
}

/// R12: each refusal in a long run gets its one revert.
#[test]
fn a_second_refusal_later_in_the_run_is_survived_too() {
    let usage = json!({"prompt_tokens": 1, "completion_tokens": 1});
    let (base, _rx, _handle) = spawn_mock_http(vec![
        refused(400, "bad"),
        tool_call("true", usage),
        refused(400, "bad again"),
        reply("still here"),
    ]);
    let (_tmp, _dir, mut a) = agent_after("gap-400-later");
    a.cfg = api_cfg(&base);
    a.push_msg(json!({"role": "user", "content": "second"}));
    assert_eq!(a.run(), 0);
    assert_eq!(a.msgs.last().unwrap()["content"], "still here");
}

// ---- cost counting and spending limits

/// K01: the cost shown for a model is the sum over all its calls.
#[test]
fn costs_per_model_add_up_over_calls() {
    let tmp = TempDir::new("gap-sum");
    let mut a = test_agent(tmp.0.join("agent"), defaults(), vec![]);
    let u = json!({"prompt_tokens": 1_000_000, "completion_tokens": 0});
    a.record_usage("claude-haiku-5-5", &u);
    a.record_usage("claude-haiku-5-5", &u);
    let usd = a.by_model["claude-haiku-5-5"].cost_usd;
    assert!((usd - 2.0).abs() < 1e-9, "{usd}");
}

/// K07: Anthropic counts cache writes beside the input; nib's prompt size has all of it.
#[test]
fn cache_writes_are_part_of_the_prompt() {
    let u = json!({"input_tokens": 10, "cache_creation_input_tokens": 500, "cache_read_input_tokens": 3000, "output_tokens": 7});
    let r = anthropic_to_openai_resp(&json!({"content": [{"type": "text", "text": "x"}], "usage": u}));
    assert_eq!(r["usage"]["prompt_tokens"], 3510);
}

/// K09, K14: a price list without a price for cached tokens does not make them free.
#[test]
fn cached_tokens_without_a_price_cost_the_full_input() {
    let cfg = json!({"model_prices": {"mine": {"in": 2.0, "out": 4.0}}});
    assert_eq!(model_price_triple(&cfg, "mine"), Some((2.0, 2.0, 4.0)));
    let sail = json!({"data": [{"id": "m", "pricing_usd_per_million_tokens": {"flex": {"input": 3.0, "output": 9.0}}}]});
    assert_eq!(sail_prices_from_models(&sail, "m", "flex"), Some((3.0, 3.0, 9.0)));
}

/// K12: max_minutes ends the run before the next call, not by a failed one.
#[test]
fn the_time_limit_stops_the_run() {
    let tmp = TempDir::new("gap-maxmin");
    let mut a = test_agent(agents_dir(&tmp.0).join("t"), api_cfg("http://127.0.0.1:1"), vec![json!({"role": "user", "content": "go"})]);
    a.cfg["max_minutes"] = json!(1);
    a.start = Instant::now().checked_sub(Duration::from_secs(120)).unwrap();
    assert_eq!(a.run(), 2);
    assert_eq!(events(&a.dir, "stop")[0]["reason"], "max_minutes");
}

/// K23: empty replies are paid too; after six the run ends.
#[test]
fn empty_replies_are_not_paid_without_end() {
    let (base, rx, _handle) = spawn_mock_http((0..12).map(|_| reply("")).collect());
    let tmp = TempDir::new("gap-empty");
    let mut a = test_agent(agents_dir(&tmp.0).join("t"), api_cfg(&base), vec![json!({"role": "user", "content": "go"})]);
    a.cfg["max_turns"] = json!(12);
    assert_eq!(a.run(), 0);
    assert_eq!(rx.try_iter().count(), 7);
}

// ---- registry, fresh start

/// G03, X4, X5: whoever changes the registry waits for the one who is changing it, or agents that
/// save at the same moment disappear from it.
#[test]
fn every_writer_of_the_registry_waits_for_its_lock() {
    let tmp = TempDir::new("gap-reglock");
    let (reg, lock) = (tmp.0.join("agents.jsonl"), tmp.0.join("agents.lock"));
    let entry = json!({"name": "a", "status": "running", "pid": 99999961});
    assert!(waits_for(lock.clone(), || registry_set(&reg, &entry)), "save");
    assert!(waits_for(lock.clone(), || assert!(registry_repair(&reg))), "a reader that meets a dead agent");
    fs::write(&reg, format!("{entry}\n")).unwrap();
    let update = [("a".to_string(), entry.clone(), json!({"name": "a", "status": "crashed"}))];
    assert!(waits_for(lock, || assert_eq!(registry_apply_updates(&reg, &update), ["a"])), "reaper");
}

/// G04: `--fresh` leaves nothing that could bring the old conversation back.
#[test]
fn a_fresh_start_forgets_the_last_good_copy() {
    let (_tmp, dir, _a) = agent_after("gap-fresh");
    assert!(dir.join(LAST_GOOD_TRANSCRIPT).is_file());
    clear_agent_state(&dir).unwrap();
    assert!(!dir.join(LAST_GOOD_TRANSCRIPT).exists() && !dir.join(TRANSCRIPT).exists());
}
