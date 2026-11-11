//! Opt-in acceptance helper: keeps the recent session identifier in memory.
#[path = "../src/crypto/sqlcipher.rs"]
mod sqlcipher;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::Instant,
};
fn run() -> Result<()> {
    let home = dirs::home_dir().context("home")?.join(".wechatcli");
    let cfg: Value = serde_json::from_slice(&std::fs::read(home.join("config.json"))?)?;
    let key_path = PathBuf::from(cfg["keys_file"].as_str().unwrap_or("all_keys.json"));
    let keys: Value = serde_json::from_slice(&std::fs::read(if key_path.is_absolute() {
        key_path
    } else {
        home.join(key_path)
    })?)?;
    let entry = &keys["session/session.db"];
    let key = entry
        .as_str()
        .or_else(|| entry["enc_key"].as_str())
        .context("key")?;
    let source = PathBuf::from(cfg["db_dir"].as_str().context("db_dir")?);
    let conn = sqlcipher::open_encrypted_readonly(&source.join("session/session.db"), key)?;
    let chat:String=conn.query_row("SELECT username FROM SessionTable WHERE last_timestamp>0 ORDER BY last_timestamp DESC LIMIT 1",[],|r|r.get(0))?;
    let start = Instant::now();
    let out = Command::new("target/release/wx")
        .args(["history", &chat, "--json", "-n", "5"])
        .stderr(Stdio::null())
        .output()?;
    let count = serde_json::from_slice::<Value>(&out.stdout)
        .ok()
        .and_then(|v| {
            v.get("messages")
                .and_then(|v| v.as_array())
                .map(|v| v.len())
        })
        .unwrap_or(0);
    println!(
        "{}",
        json!({"command":"history <recent> --json -n 5","exit_code":out.status.code().unwrap_or(1),"count":count,"seconds":start.elapsed().as_secs_f64()})
    );
    Ok(())
}
fn main() {
    if run().is_err() {
        println!("{{\"exit_code\":1,\"count\":0}}");
        std::process::exit(1);
    }
}
