//! Stateful PaddleOCR service with `state.db` v4 text caching and per-image singleflight.
use super::{
    engine::{OcrOutput, Queue},
    models, read_image_in_memory, resolve_image_md5,
};
use crate::{
    attachment::{AttachmentId, AttachmentKind},
    cache::DbCache,
    model::{Message, MessageContent, Meta as ResponseMeta},
    state::State,
    Error,
};
use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OcrRecognition {
    #[serde(flatten)]
    pub output: OcrOutput,
    pub image_md5: String,
    pub cached: bool,
}

pub struct Service {
    pub queue: Queue,
    pub state_path: PathBuf,
    pub account: String,
    state: Mutex<Option<State>>,
    in_flight: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
}

struct InFlightGuard<'a> {
    service: &'a Service,
    md5: String,
    notify: Arc<tokio::sync::Notify>,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.service.in_flight.try_lock() {
            map.remove(&self.md5);
        }
        self.notify.notify_waiters();
    }
}

impl Service {
    pub fn new(queue: Queue, state_path: PathBuf, account: String) -> Self {
        Self {
            queue,
            state_path,
            account,
            state: Mutex::new(None),
            in_flight: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    fn lookup_cached(&self, image_md5: &str) -> Result<Option<OcrRecognition>> {
        let mut guard = self.state.lock().unwrap();
        if guard.is_none() {
            *guard = Some(State::open(&self.state_path, &self.account)?);
        }
        let state = guard.as_ref().unwrap();
        Ok(state
            .conn
            .query_row(
                "SELECT text,boxes_json,avg_confidence FROM ocr_result WHERE account_id=?1 AND image_md5=?2 AND model_id=?3",
                params![self.account, image_md5, models::MODEL_ID],
                |r| {
                    let text: String = r.get(0)?;
                    let boxes_json: String = r.get(1)?;
                    let avg_confidence: f64 = r.get(2)?;
                    let boxes = serde_json::from_str(&boxes_json).unwrap_or_default();
                    Ok(OcrRecognition {
                        output: OcrOutput {
                            text,
                            boxes,
                            avg_confidence: avg_confidence as f32,
                            model_id: models::MODEL_ID.into(),
                            elapsed_ms: 0,
                        },
                        image_md5: image_md5.to_owned(),
                        cached: true,
                    })
                },
            )
            .optional()?)
    }

    fn store(&self, image_md5: &str, output: &OcrOutput) -> Result<()> {
        let root = self
            .state_path
            .parent()
            .ok_or_else(|| Error::new("ocr_invalid_config", "state.db 路径无效"))?;
        let boxes_json = serde_json::to_string(&output.boxes)?;
        crate::disk::ensure_capacity(root, (output.text.len() + boxes_json.len()) as u64 + 65536)?;
        let mut guard = self.state.lock().unwrap();
        if guard.is_none() {
            *guard = Some(State::open(&self.state_path, &self.account)?);
        }
        let state = guard.as_ref().unwrap();
        state.conn.execute(
            "INSERT INTO ocr_result VALUES (?1,?2,?3,?4,?5,?6,?7) ON CONFLICT(account_id,image_md5,model_id) DO NOTHING",
            params![
                self.account,
                image_md5,
                output.model_id,
                output.text,
                boxes_json,
                f64::from(output.avg_confidence),
                chrono::Utc::now().timestamp()
            ],
        )?;
        Ok(())
    }

    pub async fn recognize_attachment(
        &self,
        db: &DbCache,
        id: &AttachmentId,
    ) -> Result<OcrRecognition> {
        let md5 = resolve_image_md5(db, id)
            .await?
            .ok_or_else(|| Error::new("image_not_found", "未找到该图片的资源索引"))?;
        loop {
            if let Some(cached) = self.lookup_cached(&md5)? {
                return Ok(cached);
            }
            let waiter = {
                let mut map = self.in_flight.lock().await;
                if let Some(cached) = self.lookup_cached(&md5)? {
                    return Ok(cached);
                }
                if let Some(existing) = map.get(&md5) {
                    Some(Arc::clone(existing))
                } else {
                    let notify = Arc::new(tokio::sync::Notify::new());
                    map.insert(md5.clone(), Arc::clone(&notify));
                    drop(map);
                    let _guard = InFlightGuard {
                        service: self,
                        md5: md5.clone(),
                        notify,
                    };
                    let image = read_image_in_memory(db, id).await?;
                    let output = self.queue.recognize(image.decoded.data).await?;
                    self.store(&image.md5, &output)?;
                    let mut map = self.in_flight.lock().await;
                    map.remove(&md5);
                    drop(map);
                    return Ok(OcrRecognition {
                        output,
                        image_md5: image.md5,
                        cached: false,
                    });
                }
            };
            if let Some(notify) = waiter {
                notify.notified().await;
            }
        }
    }

    pub async fn enrich(&self, db: &DbCache, message: &mut Message, meta: &mut ResponseMeta) {
        if !matches!(message.content, MessageContent::Image { .. }) {
            return;
        }
        let attachment_id = match message.attachment_id.as_deref() {
            Some(s) => match AttachmentId::decode(s) {
                Ok(id) => id,
                Err(_) => AttachmentId {
                    v: 1,
                    chat: message.chat.username.clone(),
                    local_id: message.key.local_id,
                    create_time: message.create_time,
                    kind: AttachmentKind::Image,
                    db: None,
                },
            },
            None => AttachmentId {
                v: 1,
                chat: message.chat.username.clone(),
                local_id: message.key.local_id,
                create_time: message.create_time,
                kind: AttachmentKind::Image,
                db: None,
            },
        };
        match self.recognize_attachment(db, &attachment_id).await {
            Ok(result) => {
                if !result.output.text.is_empty() {
                    message.text = Some(result.output.text.clone());
                }
                if let MessageContent::Image {
                    ocr_text,
                    ocr_cached,
                    ..
                } = &mut message.content
                {
                    *ocr_text = Some(result.output.text);
                    *ocr_cached = Some(result.cached);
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

    pub async fn enrich_response(&self, db: &DbCache, value: &mut serde_json::Value) -> Result<()> {
        let mut meta: ResponseMeta = serde_json::from_value(value["meta"].clone())?;
        if let Some(rows) = value["data"].as_array_mut() {
            for row in rows {
                let item = if row.get("message").is_some() {
                    &mut row["message"]
                } else {
                    row
                };
                if item.is_null() {
                    continue;
                }
                let mut message: Message = serde_json::from_value(item.clone())?;
                self.enrich(db, &mut message, &mut meta).await;
                *item = serde_json::to_value(message)?;
            }
        }
        value["meta"] = serde_json::to_value(meta)?;
        Ok(())
    }
}

/// Resolve an image reference (`attachment_id` OR `msg_key`) in the requested chat.
pub async fn resolve(
    db: &DbCache,
    names: &crate::query::Names,
    chat: &str,
    id: &str,
) -> Result<AttachmentId> {
    let username = crate::query::resolve_username(db, chat, names)
        .await?
        .ok_or_else(|| Error::new("chat_not_found", "未找到会话"))?;
    if id.contains(':') {
        let table = format!("Msg_{:x}", md5::compute(username.as_bytes()));
        let key: crate::model::MsgKey = id.parse()?;
        if key.table != table {
            return Err(Error::new("image_not_found", "消息键不属于指定会话").into());
        }
        let mut meta = ResponseMeta::default();
        let m = crate::query::page::message_by_key(db, names, &key, &mut meta)
            .await?
            .ok_or_else(|| Error::new("image_not_found", "消息不存在"))?;
        if !matches!(m.content, MessageContent::Image { .. }) {
            return Err(Error::new("not_image", "指定消息不是图片").into());
        }
        return Ok(AttachmentId {
            v: 1,
            chat: username,
            local_id: m.key.local_id,
            create_time: m.create_time,
            kind: AttachmentKind::Image,
            db: None,
        });
    }
    let att = AttachmentId::decode(id)
        .map_err(|_| Error::new("invalid_argument", "请输入合法的 msg_key 或 attachment_id"))?;
    if att.chat != username {
        return Err(Error::new("image_not_found", "附件不属于指定会话").into());
    }
    Ok(att)
}
