//! Compatibility adapters for ancillary queries; serialization uses typed list DTOs.
use crate::model::*;
use anyhow::{Context, Result};
use serde_json::{json, Value};
fn string(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").into()
}
fn kind(v: &str) -> ChatKind {
    match v {
        "group" => ChatKind::Group,
        "official_account" | "official" => ChatKind::Official,
        "folded" => ChatKind::Folded,
        "private" => ChatKind::Private,
        _ => ChatKind::Other,
    }
}
fn chat(v: &Value) -> ChatRef {
    ChatRef {
        username: string(v, "username"),
        display_name: string(v, "chat"),
        kind: kind(&string(v, "chat_type")),
    }
}
pub fn envelope(mut value: Value) -> Result<Value> {
    if value.get("data").is_some() {
        return Ok(value);
    }
    super::observe::attach(&mut value, vec![]);
    let mut meta = value["meta"].clone();
    if meta.get("status").is_some() {
        meta["freshness"] =
            serde_json::to_value(serde_json::from_value::<crate::meta::Meta>(meta.clone())?)?;
    }
    let obj = value.as_object_mut().context("invalid response")?;
    obj.remove("meta");
    let field = [
        "sessions",
        "contacts",
        "members",
        "messages",
        "results",
        "items",
        "posts",
        "articles",
        "attachments",
        "notifications",
        "checks",
    ]
    .into_iter()
    .find(|key| obj.get(*key).is_some_and(|v| v.is_array()));
    let data = if let Some(field) = field {
        let rows = obj.remove(field).unwrap().as_array().unwrap().clone();
        match field {
            "sessions" => rows
                .into_iter()
                .map(|v| {
                    serde_json::to_value(Session {
                        is_placeholder: super::is_placeholder(&string(&v, "username")),
                        chat: chat(&v),
                        unread: v["unread"].as_i64().unwrap_or(0),
                        create_time: v["timestamp"].as_i64().unwrap_or(0),
                        summary: string(&v, "summary"),
                        sender: SenderRef {
                            username: string(&v, "last_sender_username"),
                            display_name: string(&v, "last_sender"),
                        },
                    })
                })
                .collect::<serde_json::Result<Vec<_>>>()?,
            "contacts" => rows
                .into_iter()
                .map(|v| {
                    serde_json::to_value(Contact {
                        username: string(&v, "username"),
                        display_name: string(&v, "display"),
                        kind: ChatKind::Private,
                    })
                })
                .collect::<serde_json::Result<Vec<_>>>()?,
            "members" => typed::<ChatMember>(rows)?,
            "messages" => typed::<Message>(rows)?,
            "results" => typed::<SearchHit>(rows)?,
            "items" => typed::<Favorite>(rows)?,
            "posts" => typed::<Post>(rows)?,
            "articles" => typed::<Article>(rows)?,
            "attachments" => typed::<Attachment>(rows)?,
            "notifications" => typed::<Notification>(rows)?,
            "checks" => typed::<DoctorCheck>(rows)?,
            _ => unreachable!(),
        }
    } else {
        let row = Value::Object(std::mem::take(obj));
        if row.get("by_type").is_some() {
            typed::<Statistics>(vec![row])?
        } else if row.get("dat_path").is_some() {
            typed::<Extraction>(vec![row])?
        } else {
            vec![row]
        }
    };
    let next_cursor = obj.remove("next_cursor").unwrap_or(Value::Null);
    if !obj.is_empty() {
        meta["context"] = Value::Object(std::mem::take(obj));
    }
    let meta: Meta = serde_json::from_value(meta)?;
    Ok(json!({"data":data,"meta":meta,"next_cursor":next_cursor}))
}

fn typed<T: serde::de::DeserializeOwned + serde::Serialize>(
    rows: Vec<Value>,
) -> Result<Vec<Value>> {
    rows.into_iter()
        .map(|row| Ok(serde_json::to_value(serde_json::from_value::<T>(row)?)?))
        .collect()
}

pub fn typed_list<T: serde::Serialize>(
    data: Vec<T>,
    freshness: crate::meta::Meta,
) -> Result<Value> {
    let mut meta = Meta {
        freshness: Some(freshness.clone()),
        ..Default::default()
    };
    for source in freshness.unknown_shards {
        meta.warn("missing_key", Some(source), "分片缺少密钥，请重新提取密钥");
    }
    Ok(serde_json::to_value(ListResponse {
        data,
        meta,
        next_cursor: None,
    })?)
}
