//! A tool must finish while stdin remains open and completely idle.
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

fn probe(tool: &str) -> bool {
    let home = std::env::temp_dir().join(format!(
        "wx-m6d-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&home).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wx"))
        .arg("mcp")
        .env("HOME", &home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        // Read the pipe directly, with no buffering or select/read mismatch.
        let mut line = Vec::new();
        let mut byte = [0];
        while output.read(&mut byte).unwrap_or(0) == 1 {
            if byte[0] == b'\n' {
                let value: Value = serde_json::from_slice(&line).unwrap();
                if tx.send(value).is_err() {
                    break;
                }
                line.clear();
            } else {
                line.push(byte[0]);
            }
        }
    });
    writeln!(input, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"synthetic","version":"1"}}})).unwrap();
    let initialized = rx.recv_timeout(Duration::from_secs(5));
    let success = if matches!(&initialized, Ok(v) if v["id"] == 1 && v.get("result").is_some()) {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        writeln!(input, "{}", json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":{}}})).unwrap();
        // Keep input alive: no ping, EOF, or subsequent request can release a stuck read.
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(v)
                if v["id"] == 2 && (v.get("error").is_some() || v["result"]["isError"] == true) =>
            {
                true
            }
            result => {
                eprintln!("{tool}: tools/call failed ({:?})", result.err());
                false
            }
        }
    } else {
        eprintln!("{tool}: initialize failed ({:?})", initialized.err());
        false
    };
    let _ = child.kill();
    child.wait().unwrap();
    drop(input);
    reader.join().unwrap();
    // The detached daemon inherits the startup lock. Hold it while deleting so
    // startup failure reporting cannot race directory removal after MCP exits.
    use std::os::fd::AsRawFd;
    std::fs::create_dir_all(home.join(".wechatcli")).unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join(".wechatcli/daemon.lock"))
        .unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    std::fs::remove_dir_all(home).unwrap();
    success
}

fn repeat(tool: &'static str, count: usize) {
    let workers: Vec<_> = (0..10)
        .map(|_| std::thread::spawn(move || (0..count / 10).filter(|_| !probe(tool)).count()))
        .collect();
    let failures: usize = workers.into_iter().map(|w| w.join().unwrap()).sum();
    eprintln!("{tool}: {failures}/{count} failures");
    assert_eq!(failures, 0, "tools/call stalled with idle stdin");
}

#[test]
fn unknown_tool_without_followup_input() {
    repeat("no_such_tool", 200);
}

#[test]
fn status_without_followup_input() {
    repeat("wx_status", 100);
}
