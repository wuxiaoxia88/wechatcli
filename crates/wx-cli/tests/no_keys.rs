//! Key-independent commands must work with a poisoned migration source.
#[test]
fn independent_commands_skip_keychain_and_migration() {
    let root = std::env::temp_dir().join(format!("wx-no-keys-{}", std::process::id()));
    let data = root.join(".wechatcli");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("config.json"), serde_json::to_vec(&serde_json::json!({"db_dir":root.join("synthetic-db"), "keys_file":"pending_keys.json"})).unwrap()).unwrap();
    let poison = data.join("pending_keys.json");
    std::fs::write(&poison, b"invalid synthetic migration input").unwrap();
    for args in [
        vec!["--version"],
        vec!["--help"],
        vec!["asr", "status"],
        vec!["asr", "install", "--help"],
        vec!["daemon", "stop"],
    ] {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_wx"))
            .args(&args)
            .env("HOME", &root)
            .env_remove("WX_DAEMON_MODE")
            .output()
            .unwrap();
        assert!(result.status.success(), "command {:?} failed", args);
        assert_eq!(
            std::fs::read(&poison).unwrap(),
            b"invalid synthetic migration input"
        );
    }
    // Offline install reaches model validation even with migration poisoned.
    let install = std::process::Command::new(env!("CARGO_BIN_EXE_wx"))
        .args(["asr", "install", "--from"])
        .arg(root.join("absent-model"))
        .arg("--json")
        .env("HOME", &root)
        .env_remove("WX_DAEMON_MODE")
        .output()
        .unwrap();
    assert!(!install.status.success());
    let value: serde_json::Value = serde_json::from_slice(&install.stdout).unwrap();
    assert_eq!(value["error"]["code"], "asr_install_failed");
    std::fs::remove_file(&poison).unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_wx"))
        .args(["doctor", "--disk", "--json"])
        .env("HOME", &root)
        .env_remove("WX_DAEMON_MODE")
        .output()
        .unwrap();
    assert!(result.status.success());
    std::fs::remove_dir_all(root).unwrap();
}
