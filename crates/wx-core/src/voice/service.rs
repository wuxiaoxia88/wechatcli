use super::{
    asr::{Queue, Transcript},
    decode, models, read_voice,
};
use crate::{
    cache::DbCache,
    model::{Message, MessageContent, Meta as ResponseMeta},
    state::State,
    worker::{enrich_json_messages, SingleFlight},
    Error,
};
use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use std::{path::PathBuf, sync::Mutex};
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Transcription {
    #[serde(flatten)]
    pub transcript: Transcript,
    pub duration_ms: i64,
    pub cached: bool,
}
pub struct Service {
    pub queue: Queue,
    pub state_path: PathBuf,
    pub account: String,
    state: Mutex<Option<State>>,
    in_flight: SingleFlight<i64>,
}
impl Service {
    pub fn new(queue: Queue, state_path: PathBuf, account: String) -> Self {
        Self {
            queue,
            state_path,
            account,
            state: Mutex::new(None),
            in_flight: SingleFlight::default(),
        }
    }
    fn lookup_cached(&self, server_id: i64) -> Result<Option<Transcription>> {
        let mut guard = self.state.lock().unwrap();
        if guard.is_none() {
            *guard = Some(State::open(&self.state_path, &self.account)?);
        }
        let state = guard.as_ref().unwrap();
        Ok(state
            .conn
            .query_row(
                "SELECT text,lang,duration_ms FROM transcript WHERE account_id=?1 AND server_id=?2 AND model_id=?3",
                params![self.account, server_id, models::MODEL_ID],
                |r| {
                    Ok(Transcription {
                        transcript: Transcript {
                            text: r.get(0)?,
                            lang: r.get(1)?,
                            model_id: models::MODEL_ID.into(),
                            elapsed_ms: 0,
                        },
                        duration_ms: r.get(2)?,
                        cached: true,
                    })
                },
            )
            .optional()?)
    }
    pub async fn transcribe(&self, db: &DbCache, server_id: i64) -> Result<Transcription> {
        self.in_flight
            .run(
                server_id,
                || self.lookup_cached(server_id),
                || async move {
                    let bytes = read_voice(db, server_id).await?;
                    let audio = decode::decode(&bytes)?;
                    let duration_ms = audio.duration_ms;
                    let transcript = self.queue.transcribe(audio).await?;
                    self.store(server_id, &transcript, duration_ms)?;
                    Ok(Transcription {
                        transcript,
                        duration_ms,
                        cached: false,
                    })
                },
            )
            .await
    }
    fn store(&self, server_id: i64, transcript: &Transcript, duration_ms: i64) -> Result<()> {
        let root = self
            .state_path
            .parent()
            .ok_or_else(|| Error::new("asr_invalid_config", "state.db 路径无效"))?;
        crate::disk::ensure_capacity(root, transcript.text.len() as u64 + 65536)?;
        let mut guard = self.state.lock().unwrap();
        if guard.is_none() {
            *guard = Some(State::open(&self.state_path, &self.account)?);
        }
        let state = guard.as_ref().unwrap();
        state.conn.execute("INSERT INTO transcript VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(account_id,server_id,model_id) DO NOTHING",params![self.account,server_id,transcript.model_id,transcript.text,transcript.lang,duration_ms,chrono::Utc::now().timestamp()])?;
        Ok(())
    }
    pub async fn enrich(&self, db: &DbCache, message: &mut Message, meta: &mut ResponseMeta) {
        if message.voice.is_none() {
            return;
        }
        match self.transcribe(db, message.server_id).await {
            Ok(result) => {
                message.text = Some(result.transcript.text.clone());
                if let MessageContent::Voice {
                    transcript,
                    cached,
                    duration_ms,
                    ..
                } = &mut message.content
                {
                    *transcript = Some(result.transcript.text);
                    *cached = Some(result.cached);
                    *duration_ms = Some(result.duration_ms);
                }
                if let Some(voice) = &mut message.voice {
                    voice.duration_ms = Some(result.duration_ms);
                    voice.available = true;
                }
            }
            Err(e) => {
                let e = Error::from_anyhow(&e);
                meta.warn(
                    &e.code,
                    Some(message.key.to_string()),
                    e.hint.as_deref().unwrap_or(&e.message),
                );
            }
        }
    }
    /// Common history/sync adapter; business logic stays in core for M5.
    pub async fn enrich_response(&self, db: &DbCache, value: &mut serde_json::Value) -> Result<()> {
        enrich_json_messages(value, |mut message, mut meta| async move {
            self.enrich(db, &mut message, &mut meta).await;
            (message, meta)
        })
        .await
    }
}

/// Resolve server ID in the requested chat; stable keys are checked against that chat.
pub async fn resolve(
    db: &DbCache,
    names: &crate::query::Names,
    chat: &str,
    id: &str,
) -> Result<i64> {
    let username = crate::query::resolve_username(db, chat, names)
        .await?
        .ok_or_else(|| Error::new("chat_not_found", "未找到会话"))?;
    let table = format!("Msg_{:x}", md5::compute(username.as_bytes()));
    if id.contains(':') {
        let key: crate::model::MsgKey = id.parse()?;
        if key.table != table {
            return Err(Error::new("voice_not_found", "消息键不属于指定会话").into());
        }
        let mut meta = ResponseMeta::default();
        let m = crate::query::page::message_by_key(db, names, &key, &mut meta)
            .await?
            .ok_or_else(|| Error::new("voice_not_found", "消息不存在"))?;
        if m.voice.is_none() {
            return Err(Error::new("not_voice", "指定消息不是语音").into());
        }
        return Ok(m.server_id);
    }
    let server_id: i64 = id
        .parse()
        .map_err(|_| Error::new("invalid_voice_id", "请输入消息键或 server_id"))?;
    let mut failed = false;
    // Dynamic message shards, using the same registry as normal queries.
    for rel in crate::query::message_shards(db, names).await {
        let result = async {
            let (c, _) = db
                .open_query_conn(&rel)
                .await?
                .ok_or_else(|| Error::new("db_open_failed", "消息分片不可用"))?;
            let exists: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [&table],
                |r| r.get(0),
            )?;
            if !exists {
                return Ok::<_, anyhow::Error>(None);
            }
            Ok(c.query_row(
                &format!("SELECT local_type FROM [{table}] WHERE server_id=?1 LIMIT 1"),
                [server_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?)
        }
        .await;
        match result {
            Ok(Some(kind)) => {
                if kind & 0xffffffff != 34 {
                    return Err(Error::new("not_voice", "指定消息不是语音").into());
                }
                return Ok(server_id);
            }
            Ok(None) => {}
            Err(_) => failed = true,
        }
    }
    Err(Error::new(
        if failed {
            "db_open_failed"
        } else {
            "voice_not_found"
        },
        "指定会话中没有可读取的语音消息",
    )
    .into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn cache_is_account_and_model_scoped() {
        let f = crate::testutil::Fixture::new();
        let service = Service::new(
            Queue::new(f.root.join("models"), Default::default()).unwrap(),
            f.root.join("state.db"),
            "synthetic-account".into(),
        );
        service
            .store(
                42,
                &Transcript {
                    text: "synthetic transcript".into(),
                    lang: Some("en".into()),
                    model_id: models::MODEL_ID.into(),
                    elapsed_ms: 1,
                },
                1000,
            )
            .unwrap();
        let db = DbCache::new(f.root.clone(), Default::default())
            .await
            .unwrap();
        let result = service.transcribe(&db, 42).await.unwrap();
        assert!(result.cached);
        assert_eq!(result.duration_ms, 1000);
        let state = State::open(&service.state_path, "other").unwrap();
        assert_eq!(
            state
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM transcript WHERE account_id=?1",
                    ["other"],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }
}
