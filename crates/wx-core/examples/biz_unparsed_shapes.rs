//! Run locally: cargo run -p wx-core --example biz_unparsed_shapes.
//! Prints grouped XML structure from official-account pushes flagged as unparsed.
use anyhow::Result;
use wx_core::{cache::DbCache, config, keystore, query};

async fn run() -> Result<()> {
    let cfg = config::load_config()?;
    let keys = keystore::load_keys(&cfg.db_dir)?;
    let db = DbCache::new(cfg.db_dir, keys.into_iter().collect()).await?;
    let groups = query::biz_unparsed_shapes(&db).await?;
    println!("{}", serde_json::to_string_pretty(&groups)?);
    Ok(())
}

#[tokio::main]
async fn main() {
    if run().await.is_err() {
        eprintln!("biz_unparsed_shapes failed");
        std::process::exit(1);
    }
}
