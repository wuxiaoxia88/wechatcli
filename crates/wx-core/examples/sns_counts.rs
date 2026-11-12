//! Run locally: cargo run -p wx-core --example sns_counts.
//! Emits table/column names, typeof() distributions and counts only; never rows, keys or source paths.
use anyhow::{Context, Result};
use wx_core::{config, crypto::sqlcipher, keystore};
async fn run() -> Result<()> {
    let cfg = config::load_config()?;
    keystore::startup()?;
    let keys = keystore::load_keys(&cfg.db_dir)?;
    let key = keys.get("sns/sns.db").context("missing key")?;
    let conn = sqlcipher::open_encrypted_readonly(&cfg.db_dir.join("sns/sns.db"), key)?;
    let mut stmt =
        conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?;
    let tables = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut counts = Vec::new();
    for table in tables {
        let quoted = table.replace('"', "\"\"");
        let count: i64 =
            conn.query_row(&format!("SELECT COUNT(*) FROM \"{quoted}\""), [], |r| {
                r.get(0)
            })?;
        counts.push(serde_json::json!({"table": table, "count": count}));
    }
    println!("{}", serde_json::to_string(&counts)?);
    println!("{}", wx_core::query::sns_diagnostics(&conn).await?);
    Ok(())
}
#[tokio::main]
async fn main() {
    if run().await.is_err() {
        eprintln!("sns_counts failed");
        std::process::exit(1);
    }
}
