//! Opt-in acceptance helper: keeps the recent session identifier in memory.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::Instant,
};
use wx_core::crypto::sqlcipher;
fn run() -> Result<()> {
    let home = dirs::home_dir().context("home")?.join(".wechatcli");
    let cfg: Value = serde_json::from_slice(&std::fs::read(home.join("config.json"))?)?;
    wx_core::keystore::startup()?;
    let source = PathBuf::from(cfg["db_dir"].as_str().context("db_dir")?);
    let keys = serde_json::to_value(wx_core::keystore::load_keys(&source)?)?;
    let entry = &keys["session/session.db"];
    let key = entry
        .as_str()
        .or_else(|| entry["enc_key"].as_str())
        .context("key")?;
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
