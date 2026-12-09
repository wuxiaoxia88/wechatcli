//! Stateful system OCR service with `state.db` v4 text caching and per-image singleflight.
use super::{
    engine::{OcrOutput, Queue},
    read_image_in_memory, resolve_image_md5, MODEL_ID,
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
use std::{collections::HashMap, path::PathBuf, sync::Mutex};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OcrRecognition {
    #[serde(flatten)]
    pub output: OcrOutput,
    pub image_md5: String,
    pub cached: bool,
}

type FlightResult = Option<Result<(), Error>>;

pub struct Service {
    pub queue: Queue,
    pub state_path: PathBuf,
    pub account: String,
    state: Mutex<Option<State>>,
    in_flight: Mutex<HashMap<String, tokio::sync::watch::Receiver<FlightResult>>>,
}

struct InFlightGuard<'a> {
    service: &'a Service,
    md5: String,
    sender: tokio::sync::watch::Sender<FlightResult>,
    result: FlightResult,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut map = self.service.in_flight.lock().unwrap();
        map.remove(&self.md5);
        if self.result.is_some() {
            self.sender.send_replace(self.result.take());
        }
    }
}

impl Service {
    pub fn new(queue: Queue, state_path: PathBuf, account: String) -> Self {
        Self {
            queue,
            state_path,
            account,
            state: Mutex::new(None),
            in_flight: Mutex::new(HashMap::new()),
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
                params![self.account, image_md5, MODEL_ID],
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
                            model_id: MODEL_ID.into(),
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
        self.recognize_image(md5, || async {
            let image = read_image_in_memory(db, id).await?;
            Ok((image.md5, image.decoded.data))
        })
        .await
    }

    async fn recognize_image(
        &self,
        md5: String,
        load: impl AsyncFnOnce() -> Result<(String, Vec<u8>)>,
    ) -> Result<OcrRecognition> {
        loop {
            if let Some(cached) = self.lookup_cached(&md5)? {
                return Ok(cached);
            }
            let flight = {
                let mut map = self.in_flight.lock().unwrap();
                if let Some(existing) = map.get(&md5) {
                    Ok(existing.clone())
                } else {
                    if let Some(cached) = self.lookup_cached(&md5)? {
                        return Ok(cached);
                    }
                    let (sender, receiver) = tokio::sync::watch::channel(None);
                    map.insert(md5.clone(), receiver);
                    Err(InFlightGuard {
                        service: self,
                        md5: md5.clone(),
                        sender,
                        result: None,
                    })
                }
            };
            match flight {
                Ok(mut receiver) => {
                    if receiver.changed().await.is_ok() {
                        receiver.borrow().clone().unwrap()?;
                    }
                    // Read the durable result on success, or retry if the leader was cancelled.
                }
                Err(mut guard) => {
                    let result: Result<_> = async {
                        let (md5, data) = load().await?;
                        let output = self.queue.recognize(data).await?;
                        self.store(&md5, &output)?;
                        Ok(OcrRecognition {
                            output,
                            image_md5: md5,
                            cached: false,
                        })
                    }
                    .await;
                    guard.result = Some(result.as_ref().map(|_| ()).map_err(Error::from_anyhow));
                    return result;
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::engine::{OcrBackend, Settings};
    use std::{
        future::{poll_fn, Future},
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
        task::Poll,
    };

    struct BadImage(Arc<AtomicUsize>);

    impl OcrBackend for BadImage {
        fn recognize(&mut self, _: &[u8]) -> Result<OcrOutput> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(Error::new("ocr_invalid_image", "合成坏图").into())
        }
    }

    #[tokio::test]
    async fn shares_failure_with_current_waiters_only() {
        let root = std::env::temp_dir().join(format!("wx-ocr-flight-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let queue = Queue::with_factory(
            Settings::default(),
            Arc::new(move || Ok(Box::new(BadImage(counter.clone())))),
        )
        .unwrap();
        let service = Service::new(queue, root.join("state.db"), "synthetic".into());
        let load = || async { Ok(("bad-image".into(), vec![0])) };
        let (release, wait) = tokio::sync::oneshot::channel();
        let mut leader = Box::pin(service.recognize_image("bad-image".into(), || async {
            wait.await.unwrap();
            load().await
        }));
        let mut followers: Vec<_> = (0..7)
            .map(|_| Box::pin(service.recognize_image("bad-image".into(), load)))
            .collect();
        poll_fn(|cx| {
            assert!(leader.as_mut().poll(cx).is_pending());
            for follower in &mut followers {
                assert!(follower.as_mut().poll(cx).is_pending());
            }
            Poll::Ready(())
        })
        .await;
        release.send(()).unwrap();
        let expected = Error::from_anyhow(&leader.await.unwrap_err());
        assert_eq!(expected.code, "ocr_invalid_image");
        for follower in followers {
            let error = Error::from_anyhow(&follower.await.unwrap_err());
            assert_eq!(error.code, expected.code);
            assert_eq!(error.message, expected.message);
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(service.lookup_cached("bad-image").unwrap().is_none());
        assert!(service
            .recognize_image("bad-image".into(), load)
            .await
            .is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        drop(service);
        std::fs::remove_dir_all(root).unwrap();
    }
}
