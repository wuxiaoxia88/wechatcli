//! Opt-in real-data structural probe. Never prints source paths, identifiers or content.
#[path = "../src/crypto/sqlcipher.rs"]
mod sqlcipher;
use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
fn files(p: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in fs::read_dir(p)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            files(&e.path(), out)?;
        } else {
            out.push(e.path());
        }
    }
    Ok(())
}
fn snapshot(p: &Path) -> Result<BTreeMap<PathBuf, u64>> {
    let mut v = vec![];
    files(p, &mut v)?;
    v.into_iter()
        .map(|p| Ok((p.clone(), fs::metadata(p)?.len())))
        .collect()
}
fn scalar(c: &Connection, s: &str) -> Result<i64> {
    Ok(c.query_row(s, [], |r| r.get(0))?)
}
fn ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
fn run() -> Result<()> {
    let home = dirs::home_dir().unwrap().join(".wechatcli");
    let cfg: Value = serde_json::from_str(&fs::read_to_string(home.join("config.json"))?)?;
    let root = PathBuf::from(cfg["db_dir"].as_str().unwrap());
    let keys: Value = serde_json::from_str(&fs::read_to_string(home.join("all_keys.json"))?)?;
    let before = snapshot(&root)?;
    let redact = regex::Regex::new(r"(?i)[0-9a-f]{32}")?;
    let mut schemas = BTreeSet::new();
    let mut stats = vec![];
    let mut voice_ids = BTreeSet::new();
    let mut voice_msgs = vec![];
    let mut ids: BTreeMap<String, Vec<BTreeSet<i64>>> = BTreeMap::new();
    let mut headers = BTreeMap::new();
    let mut dbs = vec![];
    for p in before
        .keys()
        .filter(|p| p.extension().is_some_and(|e| e == "db"))
    {
        let rel = p.strip_prefix(&root)?.to_string_lossy().replace('\\', "/");
        let name = p.file_name().unwrap().to_string_lossy();
        let key = keys.get(&rel).and_then(|v| v["enc_key"].as_str());
        let Some(key) = key else {
            dbs.push(json!({"file":redact.replace_all(&name,"<hash>"),"status":"missing_key"}));
            continue;
        };
        // Suppress upstream errors: their context contains private source paths.
        let Ok(c) = sqlcipher::open_encrypted_readonly(p, key) else {
            dbs.push(json!({"file":redact.replace_all(&name,"<hash>"),"status":"open_failed"}));
            continue;
        };
        c.execute_batch("PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;")?;
        dbs.push(json!({"file":redact.replace_all(&name,"<hash>"),"status":"opened","query_only":scalar(&c,"PRAGMA query_only")?,"temp_store":scalar(&c,"PRAGMA temp_store")?,"journal_mode":c.query_row("PRAGMA journal_mode",[],|r|r.get::<_,String>(0))?}));
        let tables:Vec<(String,String)>=c.prepare("SELECT name,sql FROM sqlite_master WHERE type='table' AND (name GLOB 'Msg_*' OR name='VoiceInfo')")?.query_map([],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        for (t, ddl) in tables {
            schemas.insert(redact.replace_all(&ddl, "<hash>").to_string());
            let q = ident(&t);
            if t == "VoiceInfo" {
                let mut st =
                    c.prepare("SELECT svr_id, hex(substr(voice_data,1,10)) FROM VoiceInfo")?;
                for row in
                    st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
                {
                    let (id, h) = row?;
                    voice_ids.insert(id);
                    *headers.entry(h).or_insert(0u64) += 1;
                }
                continue;
            }
            let n = scalar(&c, &format!("SELECT count(*) FROM {q}"))?;
            let mut columns = vec![];
            for col in ["local_id", "server_id", "sort_seq", "create_time"] {
                let values: Vec<(String, i64)> = c
                    .prepare(&format!(
                        "SELECT typeof({col}), count(*) FROM {q} GROUP BY typeof({col})"
                    ))?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                columns.push(json!({"column":col,"types":values,"distinct":scalar(&c,&format!("SELECT count(DISTINCT {col}) FROM {q}"))?,"null":scalar(&c,&format!("SELECT count(*) FROM {q} WHERE {col} IS NULL"))?,"zero":scalar(&c,&format!("SELECT count(*) FROM {q} WHERE {col}=0"))?}));
            }
            let max = scalar(&c, &format!("SELECT coalesce(max(local_id),0) FROM {q}"))?;
            let seq = c
                .query_row("SELECT seq FROM sqlite_sequence WHERE name=?1", [&t], |r| {
                    r.get::<_, i64>(0)
                })
                .ok();
            let now = chrono::Utc::now().timestamp();
            let latest = scalar(&c, &format!("SELECT coalesce(max(create_time),0) FROM {q}"))?;
            stats.push(json!({"shard":name,"table":"Msg_<hash>","rows":n,"columns":columns,"revoke_type_rows":scalar(&c,&format!("SELECT count(*) FROM {q} WHERE (local_type & 65535)=10002"))?,"max_local_id":max,"sequence":seq,"latest_age_seconds":if latest>0 {Some(now-latest)}else{None}}));
            let set = c
                .prepare(&format!("SELECT local_id FROM {q}"))?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<BTreeSet<i64>>>()?;
            ids.entry(t).or_default().push(set);
            let v = c
                .prepare(&format!(
                    "SELECT server_id FROM {q} WHERE (local_type & 65535)=34"
                ))?
                .query_map([], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            voice_msgs.extend(v);
        }
    }
    let mut shared = 0;
    let mut reused = 0;
    for sets in ids.values() {
        for (i, a) in sets.iter().enumerate() {
            for b in sets.iter().skip(i + 1) {
                shared += 1;
                reused += a.intersection(b).count();
            }
        }
    }
    let after = snapshot(&root)?;
    let mut changes = vec![];
    for p in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
        if before.get(p) != after.get(p) {
            changes.push(json!({"pattern":redact.replace_all(&p.file_name().unwrap().to_string_lossy(),"<hash>"),"before":before.get(p),"after":after.get(p)}));
        }
    }
    let cache = home.join("cache");
    let cache_empty = !cache.exists() || fs::read_dir(cache)?.next().is_none();
    println!(
        "{}",
        serde_json::to_string_pretty(
            &json!({"databases":dbs,"schemas":schemas,"message_tables":stats,"same_table_shard_pairs":shared,"reused_local_ids":reused,"voice_headers":headers,"voice_rows":voice_ids.len(),"voice_messages":voice_msgs.len(),"voice_matches":voice_msgs.iter().filter(|id|voice_ids.contains(id)).count(),"wal_files_before":before.keys().filter(|p|p.to_string_lossy().ends_with("-wal")).count(),"shm_files_before":before.keys().filter(|p|p.to_string_lossy().ends_with("-shm")).count(),"file_size_or_presence_changes":changes,"cache_absent_or_empty":cache_empty})
        )?
    );
    Ok(())
}
fn main() {
    if run().is_err() {
        eprintln!("probe failed (private error details suppressed)");
        std::process::exit(1)
    }
}
