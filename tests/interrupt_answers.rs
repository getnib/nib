//! Ctrl-C during a model call says at once that it was heard, and the turn ends with the answer.
#![cfg(unix)]
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Child, Command, Stdio},
    time::Duration,
};

/// `nib "task"` against `base`, with a home of its own.
fn one_shot(tag: &str, base: &str) -> (Child, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("nib-interrupt-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".nib")).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_nib"));
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("NIB_") || k == "SAILBOX_ID") {
        c.env_remove(k);
    }
    c.args(["say hello"]).current_dir(&root).env("HOME", &root).env("NIB_ROOT", &root).env("NIB_OWNERS_FILE", "/nonexistent");
    c.env("NIB_MODEL", "m").env("NIB_API_BASE", base).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    (c.spawn().unwrap(), root)
}

fn answer(mut s: std::net::TcpStream) {
    let _ = s.set_read_timeout(Some(Duration::from_millis(300)));
    let mut buf = [0u8; 65536];
    while matches!(s.read(&mut buf), Ok(n) if n > 0) {}
    let body = r#"{"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"hello"}}],"usage":{}}"#;
    let _ = write!(s, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
}

#[test]
fn an_interrupt_is_answered_before_the_model_is() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", l.local_addr().unwrap());
    let (asked, wait) = std::sync::mpsc::channel();
    let (go, may) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let s = l.accept().unwrap().0;
        asked.send(()).unwrap();
        let _ = may.recv_timeout(Duration::from_secs(8)); // no word from nib: the test fails, it does not hang
        answer(s);
    });
    let (mut child, root) = one_shot("one", &base);
    wait.recv_timeout(Duration::from_secs(30)).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    Command::new("kill").args(["-INT", "--", &child.id().to_string()]).status().unwrap();
    // The model has not answered yet: these words can only come from the interrupt.
    let mut said = Vec::new();
    let mut err = child.stderr.take().unwrap();
    let mut b = [0u8; 1];
    while !said.ends_with(b"arrives]") && err.read(&mut b).unwrap() == 1 {
        said.push(b[0]);
    }
    assert!(String::from_utf8_lossy(&said).contains("[interrupt received: nib stops when the model's answer arrives]"));
    let _ = go.send(());
    let mut reply = String::new();
    child.stdout.take().unwrap().read_to_string(&mut reply).unwrap();
    child.wait().unwrap();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert!(reply.contains("hello"), "the answer that was under way is not lost: {reply}");
}
