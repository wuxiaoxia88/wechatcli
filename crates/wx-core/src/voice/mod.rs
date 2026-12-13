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

const PART_COLUMNS: &[&str] = &[
    "data_index",
    "chunk_index",
    "part_index",
    "segment_index",
    "fragment_index",
    "data_seq",
    "chunk_seq",
    "part_seq",
    "slice_index",
    "shard_index",
];

fn read_rows(conn: &rusqlite::Connection, id: i64) -> Result<Option<Vec<u8>>> {
    let schema = conn.prepare("SELECT * FROM VoiceInfo LIMIT 0")?;
    let Some(index) = PART_COLUMNS
        .iter()
        .find(|name| schema.column_index(name).is_ok())
    else {
        return Ok(conn
            .query_row(
                "SELECT voice_data FROM VoiceInfo WHERE svr_id=?1 AND length(voice_data)>0 LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?);
    };
    // Only interpolate identifiers from the static allowlist.
    let mut stmt = conn.prepare(&format!(
        "SELECT voice_data FROM VoiceInfo WHERE svr_id=?1 AND length(voice_data)>0
         ORDER BY CAST({index} AS INTEGER)"
    ))?;
    let mut rows = stmt.query([id])?;
    let mut bytes = Vec::new();
    let mut total = 0usize;
    let mut heads = 0;
    let mut head = 0..0;
    while let Some(row) = rows.next()? {
        let part = row.get_ref(0)?.as_blob()?;
        total = total.saturating_add(part.len());
        if total > decode::MAX_BYTES {
            // Keep just the prefix for diagnostics even on an oversized first row.
            if bytes.len() < 16 {
                bytes.extend_from_slice(&part[..part.len().min(16)]);
            }
            continue;
        }
        if matches!(
            decode::header_type(part),
            "standard" | "tencent" | "opus_raw"
        ) {
            heads += 1;
            head = bytes.len()..bytes.len() + part.len();
        }
        bytes.extend_from_slice(part);
    }
    if total > decode::MAX_BYTES {
        return Err(decode::decode_failure(total, &bytes).into());
    }
    // A split packet also has a single header. Keep the ordered stream
    // only when its packet lengths validate, otherwise try the headed row.
    if heads == 1 && head.len() != bytes.len() && !decode::valid_framing(&bytes) {
        return Ok(Some(bytes[head].to_vec()));
    }
    Ok((!bytes.is_empty()).then_some(bytes))
}

pub async fn read_voice(db: &DbCache, server_id: i64) -> Result<Vec<u8>> {
    let shards = media_shards(db.db_dir())
        .map_err(|_| Error::new("media_read_failed", "无法枚举媒体分片"))?;
    let mut failed = Vec::new();
    for shard in &shards {
        let result = async {
            let (conn, _) = db
                .open_query_conn(shard)
                .await?
                .ok_or_else(|| Error::new("media_read_failed", "媒体分片不可读"))?;
            read_rows(&conn, server_id)
        }
        .await;
        match result {
            Ok(Some(bytes)) => return Ok(bytes),
            Ok(None) => {}
            Err(e)
                if e.downcast_ref::<Error>()
                    .is_some_and(|e| e.code == "voice_decode_failed") =>
            {
                return Err(e)
            }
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
    #[test]
    fn opus_rows_keep_split_packet_and_ignore_unrelated_prefix() -> Result<()> {
        let fixture = crate::testutil::Fixture::new();
        let c = &fixture.writer;
        c.execute_batch(
            "CREATE TABLE VoiceInfo(svr_id INTEGER, data_index INTEGER, voice_data BLOB)",
        )?;
        let audio = b"#!OPUS_RAW_V1\x02\x01\x00\x03\x00\xf8\xff\xfe";
        for (index, part) in [(1, &audio[..19]), (2, &audio[19..])] {
            c.execute("INSERT INTO VoiceInfo VALUES(1,?1,?2)", (index, part))?;
        }
        assert_eq!(read_rows(c, 1)?.unwrap(), audio);
        c.execute("INSERT INTO VoiceInfo VALUES(2,1,zeroblob(1))", [])?;
        c.execute("INSERT INTO VoiceInfo VALUES(2,2,?1)", [audio.as_slice()])?;
        assert_eq!(read_rows(c, 2)?.unwrap(), audio);
        Ok(())
    }

    #[test]
    fn indexed_and_legacy_rows() -> Result<()> {
        let fixture = crate::testutil::Fixture::new();
        let c = &fixture.writer;
        let audio = decode::fixture();
        c.execute_batch("CREATE TABLE VoiceInfo(svr_id INTEGER,voice_data BLOB)")?;
        for part in [&audio[19..], &audio[..19]] {
            c.execute("INSERT INTO VoiceInfo VALUES(1,?1)", [part])?;
        }
        assert!(read_rows(c, 1)?.unwrap() == audio[19..]);
        c.execute_batch("ALTER TABLE VoiceInfo ADD COLUMN data_index TEXT; UPDATE VoiceInfo SET data_index=11-rowid")?;
        let joined = read_rows(c, 1)?.unwrap();
        assert!(joined == audio);
        decode::decode(&joined)?;
        c.execute_batch("UPDATE VoiceInfo SET data_index=9 WHERE rowid=1")?;
        c.execute("UPDATE VoiceInfo SET voice_data=?1 WHERE rowid=2", [&audio])?;
        assert!(read_rows(c, 1)?.unwrap() == audio);
        c.execute_batch("UPDATE VoiceInfo SET data_index=10,voice_data=zeroblob(1) WHERE rowid=1")?;
        assert!(read_rows(c, 1)?.unwrap() == audio);
        assert!(read_rows(c, 2)?.is_none());
        Ok(())
    }

    #[test]
    fn synthetic_diagnostic_excludes_private_values() -> Result<()> {
        let f = crate::testutil::Fixture::new();
        f.writer.execute_batch(
            "CREATE TABLE VoiceInfo(svr_id INTEGER, data_index TEXT, extra TEXT, voice_data BLOB);
            INSERT INTO VoiceInfo VALUES(987654321, 2, 'redaction-marker', CAST('OggS' AS BLOB));
            INSERT INTO VoiceInfo VALUES(987654321, 1, NULL, NULL);",
        )?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "voice::tests::diagnose_voice_info",
                "--nocapture",
            ])
            .env("WX_DIAG_DB", f.root.join("message_0.db"))
            .env("WX_DIAG_KEY", crate::testutil::KEY)
            .env("WX_DIAG_SVR_ID", "987654321")
            .output()?;
        assert!(output.status.success());
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("rows=2") && text.contains("length=4 header=ogg"));
        assert!(text.contains(r#""data_index": 2"#));
        for marker in [
            "987654321",
            "redaction-marker",
            "OggS",
            crate::testutil::KEY,
        ] {
            assert!(!text.contains(marker));
        }
        Ok(())
    }

    #[test]
    #[ignore = "local read-only diagnostic, requires WX_DIAG_DB, WX_DIAG_KEY and WX_DIAG_SVR_ID"]
    fn diagnose_voice_info() {
        fn inspect() -> Result<()> {
            let path =
                std::env::var_os("WX_DIAG_DB").ok_or_else(|| anyhow::anyhow!("missing input"))?;
            let key = std::env::var("WX_DIAG_KEY")?;
            let id = std::env::var("WX_DIAG_SVR_ID")?.parse::<i64>()?;
            let c = crate::crypto::sqlcipher::open_encrypted_readonly(
                std::path::Path::new(&path),
                &key,
            )?;
            let mut schema = c.prepare("PRAGMA table_info(VoiceInfo)")?;
            for col in
                schema.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
            {
                let (name, ty) = col?;
                println!("{name:?} {ty:?}");
            }
            let mut stmt = c.prepare("SELECT * FROM VoiceInfo WHERE svr_id=?1")?;
            let names = stmt
                .column_names()
                .into_iter()
                .map(str::to_ascii_lowercase)
                .collect::<Vec<_>>();
            let mut rows = stmt.query([id])?;
            let mut count = 0;
            while let Some(row) = rows.next()? {
                count += 1;
                let mut meta = std::collections::BTreeMap::new();
                for name in &names {
                    if PART_COLUMNS.contains(&name.as_str())
                        || matches!(
                            name.as_str(),
                            "create_time"
                                | "data_size"
                                | "data_len"
                                | "duration"
                                | "data_type"
                                | "status"
                                | "seq"
                                | "local_id"
                                | "idx"
                                | "data_offset"
                                | "data_count"
                        )
                    {
                        use rusqlite::types::ValueRef;
                        let value = match row.get_ref(name.as_str())? {
                            ValueRef::Integer(n) => Some(n),
                            ValueRef::Text(raw) if PART_COLUMNS.contains(&name.as_str()) => {
                                std::str::from_utf8(raw)
                                    .ok()
                                    .and_then(|v| v.parse::<i64>().ok())
                            }
                            _ => None,
                        };
                        if let Some(n) = value {
                            meta.insert(name, n);
                        }
                    }
                }
                let bytes = row
                    .get_ref("voice_data")?
                    .as_blob_or_null()?
                    .unwrap_or_default();
                println!(
                    "{meta:?} length={} header={}",
                    bytes.len(),
                    decode::header_type(bytes)
                );
            }
            println!("rows={count}");
            Ok(())
        }
        assert!(inspect().is_ok(), "voice diagnostic failed");
    }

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
