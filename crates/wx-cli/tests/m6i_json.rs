use serde_json::{json, Value};
use std::process::Command;

#[test]
fn offline_status_and_export_conflicts() {
    let root = std::env::temp_dir().join(format!("wx-m6i-json-{}", std::process::id()));
    let data = root.join(".wechatcli");
    std::fs::create_dir_all(&data).unwrap();
    // Poison migration: status and argument validation must never read keys.
    std::fs::write(data.join("pending_keys.json"), b"invalid").unwrap();
    let call = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_wx"))
            .args(args)
            .env("HOME", &root)
            .env_remove("WX_DAEMON_MODE")
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.success(), value)
    };
    for stale in [false, true] {
        if stale {
            std::fs::write(
                data.join("daemon.pid"),
                json!({"pid": 2147483647u32,"exe":"/synthetic/wx"}).to_string(),
            )
            .unwrap();
            std::fs::write(data.join("daemon.sock"), b"stale").unwrap();
        }
        let (ok, value) = call(&["daemon", "status", "--json"]);
        assert!(ok);
        assert_eq!(
            value["data"],
            json!([{"running":false,"pid":null,"socket_ok":false}])
        );
        assert_eq!(value["meta"]["complete"], true);
        assert!(value["next_cursor"].is_null());
    }
    for format in ["markdown", "txt", "yaml"] {
        let (ok, value) = call(&["export", "synthetic", "--json", "-f", format]);
        assert!(!ok);
        assert_eq!(value["error"]["code"], "invalid_argument");
        assert!(value["error"]["hint"].as_str().unwrap().contains("-f json"));
    }
    std::fs::remove_dir_all(root).unwrap();
}
