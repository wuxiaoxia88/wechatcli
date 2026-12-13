//! No daemon, Keychain, or real data is needed for initialize/tools/list.
#[test]
fn stdout_contains_only_json_rpc() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let mut child = Command::new(env!("CARGO_BIN_EXE_wx"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if tx.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    writeln!(input,"{}",serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"synthetic","version":"1"}}})).unwrap();
    let initialized = rx.recv_timeout(std::time::Duration::from_secs(10));
    if initialized.is_err() {
        let _ = child.kill();
        panic!("initialize timeout");
    }
    let value: serde_json::Value = serde_json::from_str(&initialized.unwrap()).unwrap();
    assert_eq!(value["jsonrpc"], "2.0");
    assert_eq!(value["id"], 1);
    writeln!(
        input,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}})
    )
    .unwrap();
    let line = rx.recv_timeout(std::time::Duration::from_secs(10));
    let _ = child.kill();
    let _ = child.wait();
    let value: serde_json::Value = serde_json::from_str(&line.unwrap()).unwrap();
    assert_eq!(value["id"], 2);
    assert_eq!(value["result"]["tools"].as_array().unwrap().len(), 13);
    for line in rx.try_iter() {
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["jsonrpc"], "2.0");
    }
}

/// Write the whole pipeline once, close stdin, and require a clean, bounded exit.
fn pipeline(messages: &[serde_json::Value], trailing_newline: bool) -> Vec<serde_json::Value> {
    use std::{
        io::{Read, Write},
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_wx"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let output = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        std::io::BufReader::new(output)
            .read_to_string(&mut text)
            .unwrap();
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    });
    let mut bytes = messages
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    if trailing_newline {
        bytes.push('\n');
    }
    child
        .stdin
        .take()
        .unwrap()
        .write_all(bytes.as_bytes())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("MCP did not drain stdin and exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    reader.join().unwrap()
}
fn initialize() -> serde_json::Value {
    serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"synthetic","version":"1"}}})
}
#[test]
fn pipeline_tool_calls_drain_on_eof() {
    use serde_json::json;
    let mut messages = vec![
        initialize(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ];
    // Include enough calls to exercise queued spawn_blocking handlers and EOF races.
    for id in 2..=65 {
        messages.push(json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}));
    }
    for (count, newline) in [(3, true), (65, true), (65, false)] {
        let responses = pipeline(&messages[..count + 1], newline);
        assert_eq!(responses.len(), count);
        for id in 1..=count {
            let matching: Vec<_> = responses.iter().filter(|v| v["id"] == id as u64).collect();
            assert_eq!(matching.len(), 1, "missing or repeated id {id}");
            assert_eq!(matching[0]["jsonrpc"], "2.0");
            assert!(matching[0].get("result").is_some() || matching[0].get("error").is_some());
        }
    }
}
#[test]
fn early_requests_get_errors_and_connection_recovers() {
    use serde_json::json;
    let messages = vec![
        json!({"jsonrpc":"2.0","id":10,"method":"tools/list","params":{}}),
        initialize(),
        json!({"jsonrpc":"2.0","id":11,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":12,"method":"tools/list","params":{}}),
    ];
    let responses = pipeline(&messages, true);
    assert_eq!(responses.len(), 4);
    for id in [10, 11] {
        assert_eq!(
            responses.iter().find(|v| v["id"] == id).unwrap()["error"]["code"],
            -32000
        );
    }
    assert_eq!(
        responses.iter().find(|v| v["id"] == 12).unwrap()["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        13
    );
}
#[test]
fn initialize_alone_exits_on_eof() {
    let responses = pipeline(&[initialize()], true);
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[0]["id"], 1);
}

#[test]
fn oversized_input_does_not_break_initialization() {
    let replies = pipeline(
        &[serde_json::json!("x".repeat(8 * 1024 * 1024)), initialize()],
        true,
    );
    assert_eq!(replies.len(), 2);
    assert!(replies
        .iter()
        .any(|r| r["error"]["data"]["code"] == "invalid_argument" && r.to_string().len() < 512));
    assert!(replies
        .iter()
        .any(|r| r["result"]["protocolVersion"].is_string()));
}
