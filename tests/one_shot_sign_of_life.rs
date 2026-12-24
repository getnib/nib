//! A one-shot run says that it is trying again; it used to be silent until the last try.
#![cfg(unix)]
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Child, Command, Stdio},
    time::Duration,
};

/// `nib "task"` against `base`, with a home of its own.
fn one_shot(tag: &str, base: &str) -> (Child, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("nib-retry-{tag}-{}", std::process::id()));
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
fn a_one_shot_run_says_that_it_tries_again() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", l.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        drop(l.accept().unwrap()); // the first connection breaks
        answer(l.accept().unwrap().0);
    });
    let (child, root) = one_shot("one", &base);
    let out = child.wait_with_output().unwrap();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let (said, reply) = (String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout));
    assert!(said.contains("nib: no answer from the model yet, try 2 of "), "{said}");
    assert!(reply.contains("hello") && !reply.contains("thinking"), "the output stays clean in a pipe: {reply}");
}
