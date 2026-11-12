//! In-memory voice pipeline. Never creates audio files.
use crate::{cache::DbCache, Error};
use anyhow::Result;
use rusqlite::OptionalExtension;

pub fn media_shards(root: &std::path::Path) -> Result<Vec<String>> {
    let mut shards = Vec::new();
    for entry in std::fs::read_dir(root.join("message"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_file()
            && name
                .strip_prefix("media_")
                .and_then(|s| s.strip_suffix(".db"))
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            shards.push(format!("message/{name}"));
        }
    }
    shards.sort();
    Ok(shards)
}

pub async fn read_voice(db: &DbCache, server_id: i64) -> Result<Vec<u8>> {
    let shards = media_shards(db.db_dir())
        .map_err(|_| Error::new("media_read_failed", "无法枚举媒体分片"))?;
    let mut failed = Vec::new();
    for shard in &shards {
        let result = async {
            let (conn, _) = db.open_query_conn(shard).await?.ok_or_else(|| Error::new("media_read_failed", "媒体分片不可读"))?;
            Ok::<_, anyhow::Error>(conn.query_row("SELECT voice_data FROM VoiceInfo WHERE svr_id=?1 AND length(voice_data)>0 LIMIT 1", [server_id], |r| r.get::<_, Vec<u8>>(0)).optional()?)
        }.await;
        match result {
            Ok(Some(bytes)) => return Ok(bytes),
            Ok(None) => {}
            Err(_) => failed.push(shard.clone()),
        }
    }
    let mut err = Error::new(
        if failed.is_empty() {
            "voice_not_found"
        } else {
            "media_read_failed"
        },
        "未找到可读取的语音数据",
    );
    err.details = serde_json::json!({"shards":shards,"failed_shards":failed});
    Err(err.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn dynamic_enumeration_and_missing() {
        let fixture = crate::testutil::Fixture::new();
        let dir = fixture.root.join("message");
        std::fs::create_dir(&dir).unwrap();
        let mut keys = std::collections::HashMap::new();
        for n in [0, 17] {
            let name = format!("media_{n}.db");
            let c = rusqlite::Connection::open(dir.join(&name)).unwrap();
            c.execute_batch(&format!(
                "PRAGMA key=\"x'{}'\"; CREATE TABLE VoiceInfo(svr_id INTEGER, voice_data BLOB);",
                crate::testutil::KEY
            ))
            .unwrap();
            if n == 17 {
                c.execute(
                    "INSERT INTO VoiceInfo VALUES (42,?1)",
                    [b"synthetic".as_slice()],
                )
                .unwrap();
            }
            keys.insert(format!("message/{name}"), crate::testutil::KEY.into());
        }
        std::fs::write(dir.join("media_x.db"), []).unwrap();
        let db = DbCache::new(fixture.root.clone(), keys).await.unwrap();
        assert_eq!(media_shards(&fixture.root).unwrap().len(), 2);
        assert_eq!(read_voice(&db, 42).await.unwrap(), b"synthetic");
        let err = read_voice(&db, 43).await.unwrap_err();
        let err = Error::from_anyhow(&err);
        assert_eq!(err.code, "voice_not_found");
        assert_eq!(err.details["shards"].as_array().unwrap().len(), 2);
    }
}

pub mod decode;

pub mod asr;
pub mod models;

pub mod service;
